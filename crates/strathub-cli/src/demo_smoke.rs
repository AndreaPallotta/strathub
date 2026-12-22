use crate::demo_checkpoint::write_new_json;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    path::{Path, PathBuf},
};
use strathub_feeds::kalshi_demo::{DemoCheckpoint, DemoFill, DemoOrderState, KalshiDemoClient};

#[derive(Serialize, Deserialize)]
struct Intent {
    version: u32,
    ticker: String,
    client_order_id: String,
    bid_cents: u8,
    submitted_after: i64,
    expires_at: i64,
    baseline: DemoCheckpoint,
}

#[derive(Serialize)]
struct Evidence {
    environment: &'static str,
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
        ticker: ticker.into(),
        client_order_id: format!(
            "strathub-smoke-{}-{}",
            now.timestamp_nanos_opt().ok_or("invalid system clock")?,
            std::process::id()
        ),
        bid_cents,
        submitted_after: now.timestamp() - 30,
        expires_at: now.timestamp() + 60,
        baseline,
    };
    write_new_json(journal, &intent)
        .map_err(|error| format!("Could not persist demo intent: {error}"))?;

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
    match result {
        Ok((Ok(()), evidence)) if evidence.canceled_without_fill => json(&evidence),
        Ok((cancellation, evidence)) => Err(format!(
            "Demo order lifecycle did not complete cleanly (cancel acknowledged: {}). Inspect journal {}.\n{}",
            cancellation.is_ok(), journal.display(), json(&evidence)?
        )),
        Err(error) => Err(format!(
            "{error}. The prior submission may have reached Kalshi. Inspect journal {} before retrying.",
            journal.display()
        )),
    }
}

pub(crate) async fn inspect(journal: &Path) -> Result<String, String> {
    let file =
        File::open(journal).map_err(|error| format!("Could not open demo journal: {error}"))?;
    let intent: Intent = serde_json::from_reader(file).map_err(|error| error.to_string())?;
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
    Ok(Evidence {
        environment: "kalshi_demo",
        client_order_id: intent.client_order_id.clone(),
        expires_at: intent.expires_at,
        order,
        fills,
        fills_match_order,
        account_matches_baseline,
        canceled_without_fill,
    })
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
