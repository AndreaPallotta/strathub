use super::{client_from_env, risk::fixed, safety_error, Journal, Safety};
use chrono::Utc;
use strathub_feeds::kalshi_demo::{DemoCheckpoint, DemoSettlement};

pub(crate) async fn audit_settlement(ticker: &str) -> Result<String, String> {
    let safety = Safety::local().map_err(safety_error)?;
    let _lock = safety.try_execution_lock().map_err(safety_error)?;
    if safety.active().map_err(safety_error)?.is_some() {
        return Err("Reconcile the unresolved demo intent before auditing settlement".into());
    }
    let journal = Journal::open(&safety)?;
    let last = journal.entries.last().ok_or("No reconciled demo route")?;
    let mut positions = last.state.positions();
    let (Some((market, quantity)), None) = (positions.next(), positions.next()) else {
        return Err("Settlement audit requires exactly one journaled demo position".into());
    };
    if market != ticker || last.state.has_resting_orders() {
        return Err(
            "Settlement audit requires the journaled market and zero resting orders".into(),
        );
    }
    let quantity = fixed(quantity, 2)
        .filter(|quantity| (1..=100).contains(quantity))
        .ok_or("Settlement audit requires a long YES position of at most one contract")?;
    let reserved_at_ms = last
        .route
        .reserved_at_ms
        .ok_or("Missing journal timestamp")?;
    let client = client_from_env()?;
    if !client.owns_checkpoint(&last.state) {
        return Err("Demo credentials differ from the journaled account".into());
    }
    let settlement = client.settlement(ticker).await.map_err(safety_error)?;
    let current = client
        .reconciliation_checkpoint()
        .await
        .map_err(safety_error)?;
    let payout_cents = verify(
        &last.state,
        &current,
        &settlement,
        quantity,
        reserved_at_ms,
        Utc::now().timestamp_millis(),
    )?;
    serde_json::to_string_pretty(&serde_json::json!({
        "environment": "kalshi_demo",
        "ticker": ticker,
        "settled_at": settlement.settled_time,
        "market_result": settlement.market_result,
        "settled_quantity_hundredths": quantity,
        "payout_cents": payout_cents,
        "account_reconciled": true,
        "routing_state_changed": false,
    }))
    .map_err(safety_error)
}

fn verify(
    before: &DemoCheckpoint,
    after: &DemoCheckpoint,
    settlement: &DemoSettlement,
    quantity: i64,
    reserved_at_ms: i64,
    now_ms: i64,
) -> Result<i64, String> {
    let settled_at_ms = settlement.settled_time.timestamp_millis();
    if !before.same_account_as(after)
        || !after.is_flat_with_available_cash(0)
        || settlement.exchange_index != 0
        || settled_at_ms <= reserved_at_ms
        || settled_at_ms > now_ms
        || fixed(&settlement.yes_count_fp, 2) != Some(quantity)
        || fixed(&settlement.no_count_fp, 2) != Some(0)
    {
        return Err("Demo settlement does not match the journaled long YES position".into());
    }
    let payout_cents = match settlement.market_result.as_str() {
        "yes" => quantity,
        "no" => 0,
        _ => return Err("Settlement audit supports binary YES or NO results".into()),
    };
    if fixed(&settlement.revenue_dollars, 6) != Some(payout_cents * 10_000)
        || after
            .available_cents()
            .checked_sub(before.available_cents())
            != Some(payout_cents)
    {
        return Err("Demo settlement payout does not match the account cash change".into());
    }
    Ok(payout_cents)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_the_journaled_position_and_exact_binary_payout() {
        let checkpoint = |cash, fingerprint, positions| {
            serde_json::from_value(serde_json::json!({
                "schema_version":1, "key_fingerprint": vec![fingerprint;32],
                "balance_cents": cash, "resting_orders": {}, "positions": positions,
            }))
            .unwrap()
        };
        let before = checkpoint(
            9980,
            0,
            serde_json::json!([
                {"ticker":"A", "position_fp":"0.50", "exchange_index":0, "market_exposure_dollars":"0.20"}
            ]),
        );
        let flat = |cash, fingerprint| checkpoint(cash, fingerprint, serde_json::json!([]));
        let mut settlement = DemoSettlement {
            ticker: "A".into(),
            exchange_index: 0,
            settled_time: chrono::DateTime::from_timestamp_millis(2000).unwrap(),
            market_result: "yes".into(),
            yes_count_fp: "0.50".into(),
            no_count_fp: "0.00".into(),
            revenue_dollars: "0.500000".into(),
        };
        assert_eq!(
            verify(&before, &flat(10030, 0), &settlement, 50, 1000, 3000).unwrap(),
            50
        );
        assert!(verify(&before, &flat(10029, 0), &settlement, 50, 1000, 3000).is_err());
        assert!(verify(&before, &flat(10030, 1), &settlement, 50, 1000, 3000).is_err());
        assert!(verify(&before, &flat(10030, 0), &settlement, 50, 2500, 3000).is_err());
        assert!(verify(&before, &flat(10030, 0), &settlement, 99, 1000, 3000).is_err());
        settlement.market_result = "no".into();
        settlement.revenue_dollars = "0.00".into();
        assert_eq!(
            verify(&before, &flat(9980, 0), &settlement, 50, 1000, 3000).unwrap(),
            0
        );
    }
}
