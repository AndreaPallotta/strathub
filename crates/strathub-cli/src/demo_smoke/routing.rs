use super::{client_from_env, observe_with_checkpoint, safety_error, Evidence, Intent, Safety};
use crate::demo_checkpoint::{sync_parent, write_new_json};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use strathub_feeds::kalshi_demo::{
    DemoCheckpoint, DemoSubmission, KalshiDemoClient, KalshiDemoMarketData,
};

mod recovery_report;
mod risk;
mod settlement;
pub(crate) use recovery_report::recovery_report;
pub(crate) use risk::{fresh as fresh_signal, passive_entry};
pub(crate) use settlement::audit_settlement;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct RouteMeta {
    sequence: usize,
    day: NaiveDate,
    reserve_cents: i64,
    opening_risk_cents: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reserved_at_ms: Option<i64>,
    #[serde(default)]
    lifecycle_entry: bool,
}

#[derive(Deserialize, Serialize)]
struct Terminal {
    client_order_id: String,
    route: RouteMeta,
    state: DemoCheckpoint,
    evidence: serde_json::Value,
    // Kept in the private journal only. Never return the account baseline in CLI output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    intent: Option<Intent>,
}

struct Journal {
    path: PathBuf,
    entries: Vec<Terminal>,
}

impl Journal {
    fn open(safety: &Safety) -> Result<Self, String> {
        Self::read(safety.routing_dir())
    }

    fn read(path: PathBuf) -> Result<Self, String> {
        let mut entries = Vec::new();
        if path.try_exists().map_err(safety_error)? {
            if !path.symlink_metadata().map_err(safety_error)?.is_dir() {
                return Err("Expected a demo route journal directory".into());
            }
            for item in fs::read_dir(&path).map_err(safety_error)? {
                let item = item.map_err(safety_error)?;
                if !item.file_type().map_err(safety_error)?.is_file() {
                    return Err("Expected a regular demo route journal file".into());
                }
                let file = fs::File::open(item.path()).map_err(safety_error)?;
                let row: Terminal = serde_json::from_reader(file).map_err(safety_error)?;
                if item.path() != result_path(&path, row.route.sequence) {
                    return Err("Demo route journal contains an unexpected filename".into());
                }
                entries.push(row);
            }
        }
        entries.sort_unstable_by_key(|row| row.route.sequence);
        if entries
            .iter()
            .enumerate()
            .any(|(index, row)| index != row.route.sequence)
        {
            return Err("Demo route journal has missing or duplicate results".into());
        }
        Ok(Self { path, entries })
    }

    fn record(&self, terminal: &Terminal) -> Result<(), String> {
        fs::create_dir_all(&self.path).map_err(safety_error)?;
        sync_parent(&self.path).map_err(safety_error)?;
        write_new_json(&result_path(&self.path, terminal.route.sequence), terminal)
            .map_err(safety_error)
    }

    fn verify(&self, current: &DemoCheckpoint) -> bool {
        match self.entries.last() {
            Some(last) => &last.state == current,
            None => current.is_flat_with_available_cash(0),
        }
    }
}

fn result_path(dir: &Path, seq: usize) -> PathBuf {
    dir.join(format!("{seq:010}.json"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Entry {
    Passive,
    Recovery,
    Strategy,
    Lifecycle,
}

pub(crate) async fn route(
    signal_id: &str,
    ticker: &str,
    bid_cents: u8,
    observed_at: DateTime<Utc>,
    recovery_test: bool,
) -> Result<String, String> {
    let entry = if recovery_test {
        Entry::Recovery
    } else {
        Entry::Passive
    };
    route_once(signal_id, ticker, bid_cents, observed_at, entry).await
}

pub(crate) async fn route_strategy(
    signal_id: &str,
    ticker: &str,
    bid_cents: u8,
    observed_at: DateTime<Utc>,
) -> Result<String, String> {
    route_once(signal_id, ticker, bid_cents, observed_at, Entry::Strategy).await
}

pub(crate) async fn enter(signal_id: &str, ticker: &str, max_cents: u8) -> Result<String, String> {
    route_once(signal_id, ticker, max_cents, Utc::now(), Entry::Lifecycle).await
}

async fn route_once(
    signal_id: &str,
    ticker: &str,
    bid_cents: u8,
    observed_at: DateTime<Utc>,
    entry: Entry,
) -> Result<String, String> {
    if entry == Entry::Recovery && bid_cents != 1 {
        return Err("Demo recovery testing requires a 1-cent bid.".into());
    }
    if !valid_token(signal_id) || !valid_token(ticker) || !(1..=99).contains(&bid_cents) {
        return Err(
            "Use a valid signal ID, demo ticker, and YES bid between 1 and 99 cents".into(),
        );
    }
    let safety = Safety::local().map_err(safety_error)?;
    let _lock = safety.try_execution_lock().map_err(safety_error)?;
    safety.ensure_route_available().map_err(safety_error)?;
    let journal = Journal::open(&safety)?;
    let client_order_id = format!("strathub-route-{signal_id}");
    if journal
        .entries
        .iter()
        .any(|row| row.client_order_id == client_order_id)
    {
        return Err(
            "This signal ID already has a terminal journal entry. No order was sent.".into(),
        );
    }
    risk::fresh(observed_at, Utc::now())?;
    let client = client_from_env()?;
    let baseline = match client.reconciliation_checkpoint().await {
        Ok(checkpoint) if journal.verify(&checkpoint) => checkpoint,
        Ok(_) => {
            return halt_error(
                &safety,
                "Demo account differs from the last reconciled journal",
            )
        }
        Err(error) => return halt_error(&safety, error),
    };
    if matches!(entry, Entry::Strategy | Entry::Lifecycle)
        && !baseline.is_flat_with_available_cash(0)
    {
        return Err("The demo entry requires a flat account without resting orders".into());
    }
    if entry == Entry::Lifecycle {
        let market_data = KalshiDemoMarketData::new().map_err(safety_error)?;
        let market = match market_data.market(ticker).await {
            Ok(market) => market,
            Err(error) => return halt_error(&safety, error),
        };
        if !market.is_open_winner(ticker) {
            return Err("Lifecycle entry requires an open binary winner market".into());
        }
    }
    let quote_started = std::time::Instant::now();
    if entry == Entry::Strategy {
        let market_data = KalshiDemoMarketData::new().map_err(safety_error)?;
        let book = match market_data.orderbook(ticker).await {
            Ok(book) => book,
            Err(error) => return halt_error(&safety, error),
        };
        risk::passive_entry(&book, ticker, bid_cents)?;
    } else {
        let book = match client.demo_no_bids(ticker).await {
            Ok(book) => book,
            Err(error) => return halt_error(&safety, error),
        };
        if entry == Entry::Lifecycle {
            risk::executable_entry(&book, bid_cents)?;
        } else {
            risk::non_crossing(&book, bid_cents)?;
        }
    }
    risk::fresh_book(quote_started)?;
    let now = Utc::now();
    risk::fresh(observed_at, now)?;
    if safety.smoke_reserved(now).map_err(safety_error)? {
        return Err("A manual demo smoke attempt already used today's budget".into());
    }
    let mut meta = risk::authorize(&journal.entries, &baseline, ticker, bid_cents, now)?;
    meta.lifecycle_entry = entry == Entry::Lifecycle;
    let intent = Intent {
        version: 1,
        route: Some(meta),
        ticker: ticker.into(),
        client_order_id,
        bid_cents,
        reduce_quantity_hundredths: None,
        submitted_after: now.timestamp() - 30,
        expires_at: now.timestamp() + 60,
        baseline,
    };
    safety.record_active(&intent).map_err(safety_error)?;
    let result = submit_and_reconcile(
        &safety,
        &client,
        &journal,
        &intent,
        observed_at,
        quote_started,
        entry == Entry::Recovery,
    )
    .await;
    result.or_else(|error| halt_error(&safety, error))
}

pub(crate) async fn reduce(
    signal_id: &str,
    ticker: &str,
    floor_cents: u8,
) -> Result<String, String> {
    if !valid_token(signal_id) || !valid_token(ticker) || !(1..=99).contains(&floor_cents) {
        return Err(
            "Use a valid signal ID, demo ticker, and YES exit floor between 1 and 99 cents".into(),
        );
    }
    let safety = Safety::local().map_err(safety_error)?;
    let _lock = safety.try_execution_lock().map_err(safety_error)?;
    safety.ensure_route_available().map_err(safety_error)?;
    let journal = Journal::open(&safety)?;
    let client_order_id = format!("strathub-route-{signal_id}");
    if journal
        .entries
        .iter()
        .any(|row| row.client_order_id == client_order_id)
    {
        return Err(
            "This signal ID already has a terminal journal entry. No order was sent.".into(),
        );
    }
    let client = client_from_env()?;
    let baseline = match client.reconciliation_checkpoint().await {
        Ok(checkpoint) if journal.verify(&checkpoint) => checkpoint,
        Ok(_) => {
            return halt_error(
                &safety,
                "Demo account differs from the last reconciled journal",
            )
        }
        Err(error) => return halt_error(&safety, error),
    };
    let quote_started = std::time::Instant::now();
    let bids = match client.demo_yes_bids(ticker).await {
        Ok(bids) => bids,
        Err(error) => return halt_error(&safety, error),
    };
    let executable_quantity = risk::executable_reduction(&bids, floor_cents)?;
    let now = Utc::now();
    let (meta, held_quantity) =
        risk::authorize_reduction(&journal.entries, &baseline, ticker, now)?;
    let quantity = held_quantity.min(executable_quantity);
    let intent = Intent {
        version: 1,
        route: Some(meta),
        ticker: ticker.into(),
        client_order_id,
        bid_cents: floor_cents,
        reduce_quantity_hundredths: Some(quantity),
        submitted_after: now.timestamp() - 30,
        expires_at: now.timestamp() + 60,
        baseline,
    };
    risk::fresh_book(quote_started)?;
    safety.record_active(&intent).map_err(safety_error)?;
    submit_and_reconcile(
        &safety,
        &client,
        &journal,
        &intent,
        now,
        quote_started,
        false,
    )
    .await
    .or_else(|error| halt_error(&safety, error))
}

async fn submit_and_reconcile(
    safety: &Safety,
    client: &KalshiDemoClient,
    journal: &Journal,
    intent: &Intent,
    observed_at: DateTime<Utc>,
    quote_started: std::time::Instant,
    recovery_test: bool,
) -> Result<String, String> {
    if safety.halted().map_err(safety_error)?.is_some() {
        return Err("Demo was halted before send".into());
    }
    risk::fresh(observed_at, Utc::now())?;
    risk::fresh_book(quote_started)?;
    let lifecycle_entry = intent.route.is_some_and(|route| route.lifecycle_entry);
    let receipt = match intent.reduce_quantity_hundredths {
        Some(quantity) => {
            client
                .submit_reduce_yes(
                    &intent.ticker,
                    &intent.client_order_id,
                    intent.bid_cents,
                    quantity,
                )
                .await
        }
        None if lifecycle_entry => {
            client
                .submit_lifecycle_bid(&intent.ticker, &intent.client_order_id, intent.bid_cents)
                .await
        }
        None => {
            client
                .submit_routed_bid(
                    &intent.ticker,
                    &intent.client_order_id,
                    intent.bid_cents,
                    intent.expires_at,
                )
                .await
        }
    }
    .map_err(|error| {
        if let Err(record_error) = recovery_report::record_failure(journal, intent, &error) {
            return format!("{}; {record_error}", safety_error(error));
        }
        safety_error(error)
    })?;
    if recovery_test && recovery_receipt(&receipt, intent, std::io::stdout().lock()) {
        // Exit before cancellation, leaving the synced intent and venue order
        // for an independent process to recover.
        std::process::exit(75);
    }
    let cancellation_acknowledged = if (lifecycle_entry
        || intent.reduce_quantity_hundredths.is_some())
        && super::hundredths(&receipt.remaining_count) == Some(0)
    {
        true
    } else {
        client
            .cancel_smoke_bid(&intent.ticker, &intent.client_order_id, &receipt.order_id)
            .await
            .is_ok()
    };
    for attempt in 0..4 {
        let (evidence, state) = observe_with_checkpoint(client, intent)
            .await
            .map_err(safety_error)?;
        if evidence
            .order
            .as_ref()
            .is_some_and(|order| order.order_id != receipt.order_id)
        {
            return Err("Kalshi order history differs from the submit acknowledgement".into());
        }
        match risk::verify_fill_transition(intent, &evidence, &state, Utc::now()) {
            Ok(()) => return finish(safety, journal, intent, state, &evidence, false),
            Err(error) if attempt == 3 => return Err(format!(
                "{error}. Cancellation acknowledged: {}. Use kalshi-demo-halt and kalshi-demo-resume to reconcile.",
                cancellation_acknowledged
            )),
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(350)).await,
        }
    }
    unreachable!("final iteration returns")
}

fn recovery_receipt(receipt: &DemoSubmission, intent: &Intent, mut output: impl Write) -> bool {
    if super::hundredths(&receipt.fill_count) != Some(0)
        || super::hundredths(&receipt.remaining_count) != Some(100)
    {
        return false;
    }

    let evidence = serde_json::json!({
        "environment": "kalshi_demo",
        "interrupted_after_submit": true,
        "client_order_id": intent.client_order_id,
        "order_id": receipt.order_id,
        "expires_at": intent.expires_at,
    });
    writeln!(output, "{evidence}")
        .and_then(|()| output.flush())
        .is_ok()
}

pub(super) async fn recover(
    safety: &Safety,
    client: &KalshiDemoClient,
    intent: &Intent,
) -> Result<(), String> {
    let journal = Journal::open(safety)?;
    let (evidence, state) = observe_with_checkpoint(client, intent)
        .await
        .map_err(safety_error)?;
    let meta = intent
        .route
        .ok_or("Active intent is missing its route metadata")?;
    if let Some(row) = journal.entries.get(meta.sequence) {
        if meta.sequence + 1 != journal.entries.len()
            || row.client_order_id != intent.client_order_id
            || row.state != state
        {
            return Err(
                "Saved route result and recovered account disagree; demo stays halted".into(),
            );
        }
        risk::verify_fill_transition(intent, &evidence, &state, Utc::now())?;
        return safety.clear_active().map_err(safety_error);
    }
    if meta.sequence != journal.entries.len() || !journal.verify(&intent.baseline) {
        return Err("Active route does not follow the journal; demo stays halted".into());
    }
    risk::verify_fill_transition(intent, &evidence, &state, Utc::now())?;
    finish(safety, &journal, intent, state, &evidence, true).map(|_| ())
}

pub(super) async fn check_resume(
    safety: &Safety,
    client: &KalshiDemoClient,
) -> Result<bool, String> {
    let journal = Journal::open(safety)?;
    let state = client
        .reconciliation_checkpoint()
        .await
        .map_err(safety_error)?;
    Ok(journal.verify(&state))
}

fn finish(
    safety: &Safety,
    journal: &Journal,
    intent: &Intent,
    state: DemoCheckpoint,
    evidence: &Evidence,
    recovered_while_halted: bool,
) -> Result<String, String> {
    let route = intent.route.ok_or("Missing route metadata")?;
    let mut output = serde_json::to_value(evidence).map_err(safety_error)?;
    output["recovered_while_halted"] = serde_json::json!(recovered_while_halted);
    output["reconciled_at_ms"] = serde_json::json!(Utc::now().timestamp_millis());
    if let Some(quantity) = intent.reduce_quantity_hundredths {
        let remaining = state
            .positions()
            .find_map(|(ticker, quantity)| (ticker == intent.ticker).then_some(quantity));
        output["reconciled_reduction"] = serde_json::json!({
            "requested_hundredths": quantity,
            "minimum_price_cents": intent.bid_cents,
            "remaining_yes_contracts": remaining.unwrap_or("0.00"),
            "cash_change_cents": state.available_cents() - intent.baseline.available_cents(),
        });
    }
    if route.lifecycle_entry {
        let acquired = state
            .positions()
            .find_map(|(ticker, quantity)| (ticker == intent.ticker).then_some(quantity));
        output["reconciled_entry"] = serde_json::json!({
            "maximum_price_cents": intent.bid_cents,
            "acquired_yes_contracts": acquired.unwrap_or("0.00"),
            "cash_change_cents": state.available_cents() - intent.baseline.available_cents(),
        });
    }
    let terminal = Terminal {
        intent: Some(intent.clone()),
        client_order_id: intent.client_order_id.clone(),
        route,
        state,
        evidence: output,
    };
    journal.record(&terminal)?;
    safety.clear_active().map_err(safety_error)?;
    serde_json::to_string_pretty(&terminal.evidence).map_err(safety_error)
}

fn valid_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 40
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn halt_error<T>(safety: &Safety, error: impl std::fmt::Display) -> Result<T, String> {
    match safety.halt() {
        Ok(()) => Err(format!("{error}. Demo submissions are halted.")),
        Err(halt) => Err(format!("{error}. Could not persist the demo halt: {halt}.")),
    }
}

#[cfg(test)]
mod tests;
