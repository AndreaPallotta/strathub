use crate::demo_checkpoint::write_new_json;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    path::{Path, PathBuf},
};
use strathub_feeds::kalshi_demo::{DemoCheckpoint, DemoFill, DemoOrderState, KalshiDemoClient};

mod routing;
mod safety;
pub(crate) use routing::{
    audit_settlement, enter, fresh_signal, passive_entry, recovery_report, reduce, route,
    route_strategy,
};
use safety::Safety;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Intent {
    version: u32,
    #[serde(default)]
    route: Option<routing::RouteMeta>,
    ticker: String,
    client_order_id: String,
    bid_cents: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reduce_quantity_hundredths: Option<u16>,
    submitted_after: i64,
    expires_at: i64,
    baseline: DemoCheckpoint,
}

#[derive(Serialize, Deserialize)]
struct Evidence {
    environment: String,
    client_order_id: String,
    expires_at: i64,
    order: Option<DemoOrderState>,
    fills: Vec<DemoFill>,
    fills_match_order: bool,
    account_matches_baseline: bool,
    canceled_without_fill: bool,
}

pub(crate) fn client_from_env() -> Result<KalshiDemoClient, String> {
    let key_id = std::env::var("KALSHI_DEMO_KEY_ID")
        .map_err(|_| "set KALSHI_DEMO_KEY_ID to the demo key ID")?;
    let path = std::env::var_os("KALSHI_DEMO_PRIVATE_KEY_FILE")
        .map(PathBuf::from)
        .ok_or("set KALSHI_DEMO_PRIVATE_KEY_FILE to the local demo PEM file")?;
    KalshiDemoClient::from_key_file(&key_id, &path).map_err(|error| error.to_string())
}

pub(crate) async fn run(ticker: &str, bid_cents: u8, journal: &Path) -> Result<String, String> {
    let safety = Safety::local().map_err(safety_error)?;
    let _lock = safety.try_execution_lock().map_err(safety_error)?;
    safety
        .check_submission(chrono::Utc::now())
        .map_err(safety_error)?;
    let client = client_from_env()?;
    let baseline = client
        .reconciliation_checkpoint()
        .await
        .map_err(|error| error.to_string())?;
    if !baseline.is_flat_with_available_cash(i64::from(bid_cents) + 1) {
        return Err("The demo smoke test needs a flat primary account, no resting orders, and enough demo cash.".into());
    }
    let now = chrono::Utc::now();
    let intent = Intent {
        version: 1,
        route: None,
        ticker: ticker.into(),
        client_order_id: format!(
            "strathub-smoke-{}-{}",
            now.timestamp_nanos_opt().ok_or("invalid system clock")?,
            std::process::id()
        ),
        bid_cents,
        reduce_quantity_hundredths: None,
        submitted_after: now.timestamp() - 30,
        expires_at: now.timestamp() + 60,
        baseline,
    };
    write_new_json(journal, &intent)
        .map_err(|error| format!("Could not persist demo intent: {error}"))?;

    safety.reserve(now, &intent).map_err(safety_error)?;
    if safety.halted().map_err(safety_error)?.is_some() {
        safety.clear_active().map_err(safety_error)?;
        return Err(
            "Demo was halted before sending the order. The daily reservation remains spent.".into(),
        );
    }

    let result = async {
        let receipt = client
            .submit_smoke_bid(
                ticker,
                &intent.client_order_id,
                bid_cents,
                intent.expires_at,
            )
            .await?;
        let cancellation = client
            .cancel_smoke_bid(ticker, &intent.client_order_id, &receipt.order_id)
            .await;
        // Always look for the terminal order and fills, even if cancellation raced a fill.
        let mut evidence = observe(&client, &intent).await?;
        for _ in 0..3 {
            if evidence.canceled_without_fill {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            evidence = observe(&client, &intent).await?;
        }
        if evidence
            .order
            .as_ref()
            .is_some_and(|order| order.order_id != receipt.order_id)
        {
            return Err(strathub_feeds::FeedError::InvalidPayload(
                "Kalshi demo order history differs from the submitted order".into(),
            ));
        }
        Ok::<_, strathub_feeds::FeedError>((cancellation, evidence))
    }
    .await;
    let message = match result {
        Ok((Ok(()), evidence)) if evidence.canceled_without_fill => {
            safety.clear_active().map_err(safety_error)?;
            return json(&evidence);
        }
        Ok((cancellation, evidence)) => format!(
            "Demo order lifecycle did not complete cleanly (cancel acknowledged: {}). Inspect journal {}.\n{}",
            cancellation.is_ok(), journal.display(), json(&evidence).unwrap_or_else(|error| error)
        ),
        Err(error) => format!(
            "{error}. The prior submission may have reached Kalshi. Inspect journal {} before retrying.",
            journal.display()
        ),
    };
    if let Err(error) = safety.halt() {
        return Err(format!("{message}\nCould not write the halt marker: {error}. The unresolved intent still blocks new orders."));
    }
    Err(message)
}

pub(crate) async fn halt() -> Result<String, String> {
    let safety = Safety::local().map_err(safety_error)?;
    safety.halt().map_err(safety_error)?;
    let result = cancel_halted_order(&safety).await;
    result
        .map(|detail| format!("Demo submissions are halted. {detail}"))
        .map_err(|error| format!("Demo submissions are halted. {error}"))
}

async fn cancel_halted_order(safety: &Safety) -> Result<&'static str, String> {
    let Some(intent) = safety.active().map_err(safety_error)? else {
        return Ok("There is no recorded active order.");
    };
    let client = client_from_env()?;
    if intent.version != 1 || !client.owns_checkpoint(&intent.baseline) {
        return Err("The active intent belongs to a different demo key or journal version.".into());
    }
    let order = client
        .find_smoke_order(
            &intent.ticker,
            &intent.client_order_id,
            intent.submitted_after,
        )
        .await
        .map_err(safety_error)?;
    match order {
        Some(order) if order.status == "resting" => {
            client
                .cancel_smoke_bid(&intent.ticker, &intent.client_order_id, &order.order_id)
                .await
                .map_err(safety_error)?;
            Ok("Kalshi acknowledged cancellation. Run resume to reconcile the outcome.")
        }
        Some(_) => {
            Ok("The recorded order is no longer resting. Run resume to reconcile the outcome.")
        }
        None => Ok("Kalshi did not return the recorded order. Check again after its expiration."),
    }
}

pub(crate) async fn resume() -> Result<String, String> {
    let safety = Safety::local().map_err(safety_error)?;
    let _lock = safety.try_execution_lock().map_err(safety_error)?;
    let marker = safety
        .halted()
        .map_err(safety_error)?
        .ok_or("Demo submissions are not halted.")?;
    let client = client_from_env()?;
    if let Some(intent) = safety.active().map_err(safety_error)? {
        if intent.version != 1 || !client.owns_checkpoint(&intent.baseline) {
            return Err("Demo stays halted. The active intent belongs to a different demo key or journal version.".into());
        }
        if intent.route.is_some() {
            routing::recover(&safety, &client, &intent).await?;
            safety.resume(&marker).map_err(safety_error)?;
            return Ok("Demo submissions resumed after routing reconciliation.".into());
        }
        let evidence = observe(&client, &intent).await.map_err(safety_error)?;
        // A lost or rejected submission can leave no order. Wait past venue
        // expiration and require the original account state before clearing it.
        let absent_after_expiry = evidence.order.is_none()
            && evidence.account_matches_baseline
            && chrono::Utc::now().timestamp() >= intent.expires_at + 30;
        if !evidence.canceled_without_fill && !absent_after_expiry {
            return Err(format!(
                "Demo stays halted. Resolve the recorded order or account discrepancy.\n{}",
                json(&evidence)?
            ));
        }
        safety.clear_active().map_err(safety_error)?;
    } else if !routing::check_resume(&safety, &client).await? {
        return Err(
            "Demo stays halted because the account differs from the routing journal.".into(),
        );
    }
    safety.resume(&marker).map_err(safety_error)?;
    Ok("Demo submissions resumed. Existing daily reservations are preserved.".into())
}

fn safety_error(error: impl std::fmt::Display) -> String {
    format!("Kalshi demo safety gate: {error}")
}

pub(crate) async fn inspect(journal: Option<&Path>) -> Result<String, String> {
    let intent: Intent = if let Some(journal) = journal {
        let file =
            File::open(journal).map_err(|error| format!("Could not open demo journal: {error}"))?;
        serde_json::from_reader(file).map_err(|error| error.to_string())?
    } else {
        Safety::local()
            .map_err(safety_error)?
            .active()
            .map_err(safety_error)?
            .ok_or("There is no active demo intent.")?
    };
    if intent.version != 1 {
        return Err("Unsupported demo journal version".into());
    }
    let client = client_from_env()?;
    let evidence = observe(&client, &intent)
        .await
        .map_err(|error| error.to_string())?;
    json(&evidence)
}

async fn observe(
    client: &KalshiDemoClient,
    intent: &Intent,
) -> Result<Evidence, strathub_feeds::FeedError> {
    Ok(observe_with_checkpoint(client, intent).await?.0)
}

async fn observe_with_checkpoint(
    client: &KalshiDemoClient,
    intent: &Intent,
) -> Result<(Evidence, DemoCheckpoint), strathub_feeds::FeedError> {
    let order = client
        .find_smoke_order(
            &intent.ticker,
            &intent.client_order_id,
            intent.submitted_after,
        )
        .await?;
    let fills = match &order {
        Some(order) => client.smoke_fills(&order.order_id).await?,
        None => Vec::new(),
    };
    let current = client.reconciliation_checkpoint().await?;
    if !intent.baseline.same_account_as(&current) {
        return Err(strathub_feeds::FeedError::InvalidPayload(
            "demo journal belongs to a different key or checkpoint version".into(),
        ));
    }
    let account_matches_baseline = current == intent.baseline;
    let (fills_match_order, canceled_without_fill) =
        reconcile_order(order.as_ref(), &fills, account_matches_baseline);
    Ok((
        Evidence {
            environment: "kalshi_demo".into(),
            client_order_id: intent.client_order_id.clone(),
            expires_at: intent.expires_at,
            order,
            fills,
            fills_match_order,
            account_matches_baseline,
            canceled_without_fill,
        },
        current,
    ))
}

fn reconcile_order(
    order: Option<&DemoOrderState>,
    fills: &[DemoFill],
    account_matches_baseline: bool,
) -> (bool, bool) {
    let Some(order) = order else {
        return (false, false);
    };
    let fills_match_order = {
        let reported = hundredths(&order.fill_count_fp);
        let observed = fills.iter().try_fold(0_u16, |sum, fill| {
            let count = hundredths(&fill.count_fp).filter(|count| *count > 0)?;
            sum.checked_add(count)
        });
        reported.is_some() && reported == observed
    };
    let canceled_without_fill = account_matches_baseline
        && fills_match_order
        && fills.is_empty()
        && { order.status == "canceled" && hundredths(&order.remaining_count_fp) == Some(0) };
    (fills_match_order, canceled_without_fill)
}

fn hundredths(value: &str) -> Option<u16> {
    let (whole, decimal) = value.split_once('.')?;
    if whole.len() != 1 || decimal.len() != 2 {
        return None;
    }
    let scale = whole.parse::<u16>().ok()? * 100 + decimal.parse::<u16>().ok()?;
    (scale <= 100
        && value
            .bytes()
            .all(|byte| byte == b'.' || byte.is_ascii_digit()))
    .then_some(scale)
}

fn json(evidence: &Evidence) -> Result<String, String> {
    serde_json::to_string_pretty(evidence).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reconciliation_requires_clean_terminal_order_and_account() {
        let order = |status, filled, remaining| {
            serde_json::from_value::<DemoOrderState>(json!({
                "order_id":"order-1", "client_order_id":"smoke-1", "ticker":"GAME-A",
                "status":status, "fill_count_fp":filled, "remaining_count_fp":remaining,
            }))
            .unwrap()
        };
        let fill: DemoFill = serde_json::from_value(json!({
            "fill_id":"fill-1", "order_id":"order-1", "count_fp":"0.25",
            "yes_price_dollars":"0.0500", "fee_cost":"0.0000",
            "is_taker":false, "book_side":"bid", "ticker":"GAME-A",
        }))
        .unwrap();
        let canceled = order("canceled", "0.00", "0.00");
        assert_eq!(reconcile_order(Some(&canceled), &[], true), (true, true));
        assert_eq!(reconcile_order(Some(&canceled), &[], false), (true, false));
        assert_eq!(reconcile_order(None, &[], true), (false, false));
        let resting = order("resting", "0.00", "1.00");
        assert_eq!(reconcile_order(Some(&resting), &[], true), (true, false));
        let partial = order("canceled", "0.25", "0.00");
        assert_eq!(reconcile_order(Some(&partial), &[], false), (false, false));
        assert_eq!(
            reconcile_order(Some(&partial), &[fill], false),
            (true, false)
        );
    }

    #[test]
    fn smoke_requires_explicit_confirmation() {
        use clap::Parser;
        let mut args = vec![
            "strathub",
            "kalshi-demo-smoke",
            "--ticker",
            "GAME-A",
            "--bid-cents",
            "5",
            "--journal",
            "intent.json",
        ];
        assert!(crate::Cli::try_parse_from(&args).is_err());
        args.push("--confirm-demo");
        assert!(crate::Cli::try_parse_from(&args).is_ok());
    }

    #[test]
    fn fill_quantities_are_exact_and_bounded() {
        assert_eq!(hundredths("0.00"), Some(0));
        assert_eq!(hundredths("0.01"), Some(1));
        assert_eq!(hundredths("1.00"), Some(100));
        for invalid in ["1.01", "0.001", "-0.01", "0.+1", "NaN", "2.00"] {
            assert_eq!(hundredths(invalid), None, "{invalid}");
        }
    }
}
