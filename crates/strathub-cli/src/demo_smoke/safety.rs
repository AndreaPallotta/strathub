use crate::demo_checkpoint::{sync_parent, write_new_json};
use chrono::{DateTime, Utc};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

use super::Intent;

pub(super) struct Safety {
    root: PathBuf,
}

impl Safety {
    pub(super) fn local() -> io::Result<Self> {
        #[cfg(windows)]
        let root = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        #[cfg(not(windows))]
        let root = std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state"));
        let root = root
            .filter(|root| root.is_absolute())
            .ok_or_else(|| io::Error::other("cannot determine the local demo safety directory"))?;
        Self::open(root.join("strathub/kalshi-demo"))
    }

    pub(super) fn open(root: PathBuf) -> io::Result<Self> {
        let mut builder = DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&root)?;
        sync_parent(&root)?;
        Ok(Self { root })
    }

    pub(super) fn routing_dir(&self) -> PathBuf {
        self.root.join("routes")
    }

    pub(super) fn ensure_route_available(&self) -> io::Result<()> {
        if self.halted()?.is_some() {
            return Err(io::Error::other(
                "demo submissions are halted; reconcile and resume first",
            ));
        }
        if self.active_path().try_exists()? {
            return Err(io::Error::other(
                "a prior demo intent is unresolved; halt and reconcile before resuming",
            ));
        }
        Ok(())
    }

    pub(super) fn record_active(&self, intent: &Intent) -> Result<(), Box<dyn std::error::Error>> {
        write_new_json(&self.active_path(), intent)
    }

    fn open_lock(&self, name: &str) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.root.join(name))
    }

    pub(super) fn try_execution_lock(&self) -> Result<File, std::fs::TryLockError> {
        let lock = self
            .open_lock("execution.lock")
            .map_err(std::fs::TryLockError::Error)?;
        lock.try_lock()?;
        Ok(lock)
    }

    pub(super) fn halted(&self) -> io::Result<Option<Vec<u8>>> {
        read_optional(&self.root.join("halted"))
    }

    pub(super) fn check_submission(&self, now: DateTime<Utc>) -> io::Result<()> {
        self.ensure_route_available()?;
        if self.routing_dir().try_exists()? {
            return Err(io::Error::other(
                "this account has a strategy route journal; use the guarded route command",
            ));
        }
        if self.reservation_path(now).try_exists()? {
            return Err(io::Error::other(
                "the one-attempt UTC daily demo budget is spent",
            ));
        }
        if now.date_naive() != (now + chrono::TimeDelta::seconds(60)).date_naive() {
            return Err(io::Error::other(
                "wait until the next UTC day so the order expires within its daily budget",
            ));
        }
        Ok(())
    }

    pub(super) fn smoke_reserved(&self, now: DateTime<Utc>) -> io::Result<bool> {
        self.reservation_path(now).try_exists()
    }

    fn reservation_path(&self, now: DateTime<Utc>) -> PathBuf {
        self.root.join(format!("attempt-{}.json", now.date_naive()))
    }

    fn active_path(&self) -> PathBuf {
        self.root.join("active.json")
    }

    pub(super) fn reserve(
        &self,
        now: DateTime<Utc>,
        intent: &Intent,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.check_submission(now)?;
        write_new_json(&self.reservation_path(now), intent)?;
        self.record_active(intent)
    }

    pub(super) fn active(&self) -> io::Result<Option<Intent>> {
        read_optional(&self.active_path())?
            .map(|bytes| serde_json::from_slice(&bytes).map_err(io::Error::other))
            .transpose()
    }

    pub(super) fn clear_active(&self) -> io::Result<()> {
        let path = self.active_path();
        fs::remove_file(&path)?;
        sync_parent(&path)
    }

    pub(super) fn halt(&self) -> io::Result<()> {
        let lock = self.open_lock("halt.lock")?;
        lock.lock()?;
        let path = self.root.join("halted");
        let mut file = File::create(&path)?;
        // Every halt changes the token so a concurrent resume cannot clear a newer halt.
        writeln!(
            file,
            "{}-{}",
            Utc::now()
                .timestamp_nanos_opt()
                .ok_or_else(|| io::Error::other("invalid system clock"))?,
            std::process::id()
        )?;
        file.sync_all()?;
        sync_parent(&path)
    }

    pub(super) fn resume(&self, observed_halt: &[u8]) -> io::Result<()> {
        let lock = self.open_lock("halt.lock")?;
        lock.lock()?;
        let path = self.root.join("halted");
        if self.halted()?.as_deref() != Some(observed_halt) {
            return Err(io::Error::other(
                "halt changed during reconciliation; demo stays paused",
            ));
        }
        fs::remove_file(&path)?;
        sync_parent(&path)
    }
}

fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halt_persists_and_preserves_the_daily_reservation() {
        let root = std::env::temp_dir().join(format!(
            "strathub-demo-safety-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let now = "2026-12-22T12:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let state = Safety::open(root.clone()).unwrap();
        let lock = state.try_execution_lock().unwrap();
        assert!(state.try_execution_lock().is_err());
        assert!(state.check_submission(now).is_ok());
        let baseline = serde_json::from_value(serde_json::json!({
            "schema_version": 1, "key_fingerprint": vec![0; 32], "balance_cents": 10_000,
            "resting_orders": {}, "positions": []
        }))
        .unwrap();
        let intent = Intent {
            version: 1,
            route: None,
            ticker: "DEMO-GAME".into(),
            client_order_id: "smoke-test".into(),
            bid_cents: 5,
            reduce_quantity_hundredths: None,
            submitted_after: now.timestamp() - 30,
            expires_at: now.timestamp() + 60,
            baseline,
        };
        state.reserve(now, &intent).unwrap();
        assert_eq!(
            state.active().unwrap().unwrap().client_order_id,
            intent.client_order_id
        );
        assert!(state.reserve(now, &intent).is_err());
        state.halt().unwrap();
        let restart = Safety::open(root.clone()).unwrap();
        let marker = restart.halted().unwrap().unwrap();
        restart.halt().unwrap();
        assert!(restart.resume(&marker).is_err());
        restart.resume(&restart.halted().unwrap().unwrap()).unwrap();
        assert!(restart
            .check_submission(now + chrono::TimeDelta::days(1))
            .is_err());
        restart.clear_active().unwrap();
        assert!(restart.check_submission(now).is_err());
        assert!(restart
            .check_submission(now + chrono::TimeDelta::days(1))
            .is_ok());
        fs::write(restart.active_path(), b"corrupt intent").unwrap();
        assert!(restart.active().is_err());
        assert!(restart
            .check_submission(now + chrono::TimeDelta::days(1))
            .is_err());
        drop(lock);
        fs::remove_dir_all(root).unwrap();
    }
}
