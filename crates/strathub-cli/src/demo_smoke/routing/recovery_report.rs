//! Offline demo evidence. Never open or initialize a writable safety store here.
use super::{
    result_path, risk, sync_parent, valid_token, write_new_json, Evidence, Intent, Journal,
    Terminal,
};
use crate::{demo_smoke::reconcile_order, demo_strategy};
use chrono::{DateTime, Utc};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    path::{Path, PathBuf},
};
use strathub_feeds::{kalshi_demo::DemoCheckpoint, FeedError};

mod transitions;
use transitions::{check_order, check_settlement};

#[derive(Deserialize, Serialize)]
struct SubmissionFailure {
    client_order_id: String,
    observed_at_ms: i64,
    failure: Failure,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Failure {
    Transport,
    HttpStatus(u16),
}

fn failure_path(journal: &Journal, sequence: usize) -> PathBuf {
    result_path(
        &journal.path.with_file_name("submission-failures"),
        sequence,
    )
}

/// Preserve a redacted fault after the durable intent, without retrying or clearing it.
pub(super) fn record_failure(
    journal: &Journal,
    intent: &Intent,
    error: &FeedError,
) -> Result<(), String> {
    let failure = match error {
        FeedError::DemoSubmissionTransport => Failure::Transport,
        FeedError::HttpStatus {
            venue: strathub_core::Venue::Kalshi,
            status,
            ..
        } => Failure::HttpStatus(*status),
        _ => return Ok(()),
    };
    let path = failure_path(journal, journal.entries.len());
    let dir = path.parent().ok_or("Missing failure directory")?;
    fs::create_dir_all(dir)
        .and_then(|_| sync_parent(dir))
        .map_err(|_| "Could not create the demo failure journal")?;
    write_new_json(
        &path,
        &SubmissionFailure {
            client_order_id: intent.client_order_id.clone(),
            observed_at_ms: Utc::now().timestamp_millis(),
            failure,
        },
    )
    .map_err(|_| "Could not persist demo submission failure".into())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RestartReceipt {
    environment: String,
    interrupted_after_submit: bool,
    client_order_id: String,
    order_id: String,
    expires_at: i64,
}

#[derive(Default, Serialize)]
struct Counts {
    verified_transitions: usize,
    saved_intents: usize,
    legacy_without_reservation_time: usize,
    unfilled_cancellations: usize,
    entry_fills: usize,
    bounded_reductions: usize,
    partial_fills: usize,
    recovered_while_halted: usize,
    matched_restart_receipts: usize,
    recovered_transport_failures: usize,
    recovered_order_rejections: usize,
    absent_after_expiry: usize,
    settlements: usize,
}

#[derive(Default)]
struct Review {
    counts: Counts,
    clients: BTreeSet<String>,
    orders: BTreeSet<String>,
    fills: BTreeSet<String>,
    receipts: BTreeMap<String, RestartReceipt>,
    signal: Option<demo_strategy::RoutedSignal>,
    matched_strategy: Option<Value>,
}

fn regular_file(path: &Path) -> Result<File, String> {
    if !path.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
        return Err("Expected an existing regular demo evidence file".into());
    }
    File::open(path).map_err(|_| "Could not read private demo evidence".into())
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    serde_json::from_reader(regular_file(path)?).map_err(|_| "Invalid private demo evidence".into())
}

fn shared_lock(path: &Path) -> Result<File, String> {
    let file = regular_file(path)?;
    file.try_lock_shared()
        .map_err(|_| "Demo journal is busy. Retry after reconciliation")?;
    Ok(file)
}

fn marker(path: &Path) -> Result<bool, String> {
    match path.symlink_metadata() {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        _ => Err("Cannot check demo safety marker".into()),
    }
}

fn verified_active_route<'a>(
    intent: &'a Intent,
    journal: &Journal,
) -> Option<&'a super::RouteMeta> {
    let route = intent.route.as_ref()?;
    let millis = route.reserved_at_ms?;
    let observed = DateTime::from_timestamp_millis(millis)?;
    let submitted = intent.expires_at.checked_sub(60)?;
    if route.sequence != journal.entries.len()
        || route.day != observed.date_naive()
        || intent.version != 1
        || observed.timestamp() != submitted
        || observed > Utc::now()
        || intent.submitted_after != submitted.checked_sub(30)?
        || intent.expires_at <= intent.submitted_after
        || !(1..=99).contains(&intent.bid_cents)
        || !valid_token(&intent.ticker)
        || !intent
            .client_order_id
            .strip_prefix("strathub-route-")
            .is_some_and(valid_token)
        || (route.lifecycle_entry && intent.reduce_quantity_hundredths.is_some())
        || !intent.baseline.is_primary_checkpoint()
        || intent.baseline.has_resting_orders()
        || ((route.lifecycle_entry || journal.entries.is_empty())
            && !intent.baseline.is_flat_with_available_cash(0))
        || journal
            .entries
            .last()
            .is_some_and(|row| row.state != intent.baseline)
    {
        return None;
    }
    let mut authorized = if let Some(quantity) = intent.reduce_quantity_hundredths {
        risk::authorize_reduction(&journal.entries, &intent.baseline, &intent.ticker, observed)
            .ok()
            .filter(|(_, expected)| quantity <= *expected)
            .map(|(meta, _)| meta)
    } else {
        risk::authorize(
            &journal.entries,
            &intent.baseline,
            &intent.ticker,
            intent.bid_cents,
            observed,
        )
        .ok()
    };
    let expected = authorized.as_mut()?;
    expected.lifecycle_entry = route.lifecycle_entry;
    (*expected == *route).then_some(route)
}

pub(crate) fn recovery_report(
    journal_dir: &Path,
    baseline: Option<&Path>,
    restart_receipts: &[PathBuf],
    strategy_journal: Option<&Path>,
) -> Result<String, String> {
    let baseline = baseline.map(read::<DemoCheckpoint>).transpose()?;
    let mut review = Review::default();
    for path in restart_receipts {
        let receipt: RestartReceipt = read(path)?;
        if receipt.environment != "kalshi_demo"
            || !receipt.interrupted_after_submit
            || review
                .receipts
                .insert(receipt.client_order_id.clone(), receipt)
                .is_some()
        {
            return Err("Invalid or duplicate demo restart receipt".into());
        }
    }
    if let Some(path) = strategy_journal {
        regular_file(path)?;
        review.signal = Some(
            demo_strategy::routed_signal(path)
                .map_err(|_| "Could not replay a capped passive demo signal")?,
        );
    }

    let _execution = shared_lock(&journal_dir.join("execution.lock"))?;
    let journal =
        Journal::read(journal_dir.join("routes")).map_err(|_| "Invalid demo route journal")?;
    let last = journal.entries.last().ok_or("No terminal demo routes")?;
    let initial = baseline
        .as_ref()
        .or_else(|| journal.entries[0].intent.as_ref().map(|i| &i.baseline));
    if initial.is_some_and(|b| !b.is_primary_checkpoint() || !b.is_flat_with_available_cash(0)) {
        return Err("Invalid initial demo checkpoint".into());
    }
    let now = Utc::now();
    let mut before = initial;
    for (index, row) in journal.entries.iter().enumerate() {
        if !review.clients.insert(row.client_order_id.clone())
            || !row.state.is_primary_checkpoint()
            || row.state.has_resting_orders()
            || row.evidence["environment"] != "kalshi_demo"
            || row.route.opening_risk_cents < 0
            || row.route.day > now.date_naive()
        {
            return Err(format!("Inconsistent demo checkpoint at sequence {index}"));
        }
        let checked = if row.client_order_id.starts_with("settlement-") {
            check_settlement(&journal.entries[..index], row, now)
                .map(|()| review.counts.settlements += 1)
        } else {
            check_order(&mut review, &journal, row, before, now)
        };
        checked.map_err(|reason| format!("Demo sequence {index}: {reason}"))?;
        review.counts.verified_transitions += usize::from(before.is_some());
        before = Some(&row.state);
    }
    if !review.receipts.is_empty() || review.signal.is_some() {
        return Err("A supplied receipt or signal has no matching verified demo transition".into());
    }

    let active = marker(&journal_dir.join("active.json"))?;
    let historical_risk = if active {
        match read::<Intent>(&journal_dir.join("active.json")) {
            Ok(intent) => verified_active_route(&intent, &journal)
                .map_or_else(risk::unavailable_summary, |route| {
                    risk::historical_summary(&journal.entries, Some(route))
                }),
            Err(_) => risk::unavailable_summary(),
        }
    } else {
        risk::historical_summary(&journal.entries, None)
    };
    // Do not block an emergency halt while reading or verifying historical files.
    let halt_lock = journal_dir.join("halt.lock");
    let halted = if marker(&halt_lock)? {
        let _halt = shared_lock(&halt_lock)?;
        marker(&journal_dir.join("halted"))?
    } else {
        // A store that has never been halted has no halt lock yet.
        if marker(&journal_dir.join("halted"))? || marker(&halt_lock)? {
            return Err("Demo halt state changed during review".into());
        }
        false
    };
    let counts = review.counts;
    let flat = last.state.is_flat_with_available_cash(0);
    let checks = BTreeMap::from([
        ("positive_entry", counts.entry_fills > 0),
        ("bounded_reduction", counts.bounded_reductions > 0),
        ("partial_fill", counts.partial_fills > 0),
        ("forced_restart", counts.matched_restart_receipts > 0),
        ("halt_reconciliation", counts.recovered_while_halted > 0),
        (
            "transport_interruption",
            counts.recovered_transport_failures > 0,
        ),
        ("venue_rejection", counts.recovered_order_rejections > 0),
        ("settlement", counts.settlements > 0),
    ]);
    let verified = checks.values().all(|v| *v) && flat && !active;
    serde_json::to_string_pretty(&json!({
        "schema_version": 1,
        "environment": "kalshi_demo",
        "source": "offline_route_journal",
        "status": if verified { "complete" } else { "incomplete" },
        "production_armed": false,
        "live_demo_rehearsal_verified": verified,
        "initial_checkpoint_available": initial.is_some(),
        "terminal_entries": journal.entries.len(),
        "active_intent": active,
        "halt_marker_present": halted,
        "historical_risk": historical_risk,
        "last_checkpoint_flat": flat,
        "counts": counts,
        "checks": checks,
        "strategy_route": review.matched_strategy,
    }))
    .map_err(|_| "Cannot encode demo recovery report".into())
}

#[cfg(test)]
mod tests;
