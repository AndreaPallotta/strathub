use std::{fs::OpenOptions, io::Write, path::Path};
use strathub_feeds::kalshi_demo::DemoIdentityCheckpoint;

pub(crate) fn compare_or_create(
    path: &Path,
    current: &DemoIdentityCheckpoint,
    initialize: bool,
) -> Result<String, Box<dyn std::error::Error>> {
    if initialize {
        write_new_json(path, current)?;
        return Ok("Kalshi demo checkpoint initialized".into());
    }
    let saved: DemoIdentityCheckpoint = serde_json::from_reader(std::fs::File::open(path)?)?;
    if !saved.matches_demo(current) {
        return Err("Kalshi demo account differs from the saved checkpoint. Review balances, positions, and resting orders.".into());
    }
    Ok("Kalshi demo account matches the saved checkpoint".into())
}

pub(crate) fn write_new_json(
    path: &Path,
    value: &impl serde::Serialize,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    sync_parent(path)?;
    Ok(())
}

pub(crate) fn sync_parent(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::File::open(parent)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn checkpoint_rejects_changes_and_preserves_the_original() {
        let state = |balance| {
            serde_json::from_value::<DemoIdentityCheckpoint>(json!({
                "schema_version":1, "key_fingerprint": vec![0;32], "balance_cents":balance,
                "resting_orders": {}, "positions": []
            }))
            .unwrap()
        };
        let path = std::env::temp_dir().join(format!(
            "strathub-demo-baseline-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        assert!(compare_or_create(&path, &state(2_000), false).is_err());
        compare_or_create(&path, &state(2_000), true).unwrap();
        assert!(compare_or_create(&path, &state(1_999), true).is_err());
        assert!(compare_or_create(&path, &state(1_999), false).is_err());
        compare_or_create(&path, &state(2_000), false).unwrap();
        std::fs::remove_file(path).unwrap();
    }
}
