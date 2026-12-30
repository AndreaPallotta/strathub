use super::*;
use crate::demo_smoke::reconcile_order;
use serde_json::json;
use strathub_feeds::kalshi_demo::{DemoFill, DemoOrderState};

fn account(cash: i64, values: &[(&str, &str)]) -> DemoCheckpoint {
    let positions: Vec<_> = values.iter().map(|(ticker, quantity)| json!({
        "ticker":ticker, "position_fp":quantity, "market_exposure_dollars":"0.0200", "exchange_index":0
    })).collect();
    serde_json::from_value(json!({
        "schema_version":1, "key_fingerprint":vec![0;32], "balance_cents":cash,
        "positions":positions, "resting_orders":{}
    }))
    .unwrap()
}

fn now() -> DateTime<Utc> {
    "2026-12-22T12:00:00Z".parse().unwrap()
}

#[test]
fn passive_entry_requires_the_live_bid_and_safe_book_depth() {
    use strathub_core::PriceLevel;
    let book = |bid, ask, size| {
        OrderBook::new(
            Venue::Kalshi,
            "A",
            Outcome::Yes,
            0,
            vec![PriceLevel::new(Price::from_cents(bid).unwrap(), size).unwrap()],
            vec![PriceLevel::new(Price::from_cents(ask).unwrap(), 1.0).unwrap()],
        )
        .unwrap()
    };
    assert!(passive_entry(&book(45, 46, 1.0), "A", 45).is_ok());
    assert!(passive_entry(&book(44, 46, 1.0), "A", 45).is_err());
    assert!(passive_entry(&book(45, 45, 1.0), "A", 45).is_err());
    assert!(passive_entry(&book(45, 46, 0.5), "A", 45).is_err());
    assert!(passive_entry(&book(45, 46, 1.0), "B", 45).is_err());
}

#[test]
fn enforce_exposure_daily_budget_and_freshness() {
    let flat = account(10_000, &[]);
    let date = now();
    let route = authorize(&[], &flat, "A", 99, date).unwrap();
    assert_eq!(route.reserve_cents, 104);
    assert!(
        authorize(&[], &account(500, &[("A", "1.01")]), "A", 1, date)
            .unwrap_err()
            .contains("per-market")
    );
    assert!(authorize(
        &[],
        &account(500, &[("B", "2.00"), ("C", "2.01")]),
        "A",
        1,
        date
    )
    .unwrap_err()
    .contains("total exposure"));
    let completed = |seq| Terminal {
        intent: None,
        client_order_id: format!("intent-{seq}"),
        route: RouteMeta {
            sequence: seq,
            ..route
        },
        state: flat.clone(),
        evidence: json!(null),
    };
    let prior = [completed(0), completed(1)];
    let persisted: Terminal =
        serde_json::from_value(serde_json::to_value(&prior[1]).unwrap()).unwrap();
    for age_ms in [-1, 0, 1999] {
        assert!(authorize(
            std::slice::from_ref(&persisted),
            &flat,
            "A",
            1,
            date + TimeDelta::milliseconds(age_ms)
        )
        .unwrap_err()
        .contains("rate limit"));
    }
    assert!(authorize(
        std::slice::from_ref(&persisted),
        &flat,
        "A",
        1,
        date + TimeDelta::seconds(2)
    )
    .is_ok());
    assert!(
        authorize(&prior, &flat, "A", 99, date + TimeDelta::seconds(2))
            .unwrap_err()
            .contains("budget")
    );
    assert!(authorize(&prior, &flat, "A", 99, date + TimeDelta::days(1)).is_ok());
    let opening = account(500, &[("B", "1.00"), ("C", "1.00")]);
    assert!(authorize(&[], &opening, "A", 99, date)
        .unwrap_err()
        .contains("budget"));
    assert!(fresh(date - TimeDelta::seconds(16), date).is_err());
    assert!(fresh(date + TimeDelta::seconds(1), date).is_err());
    assert!(non_crossing(&[("0.7500".into(), "1.00".into())], 24).is_ok());
    assert!(non_crossing(&[("0.7500".into(), "1.00".into())], 25).is_err());
    assert!(non_crossing(&[], 5).is_err());
    let book = [
        ("0.7500".into(), "0.60".into()),
        ("0.7400".into(), "0.50".into()),
    ];
    assert!(executable_entry(&book, 25).is_err());
    assert!(executable_entry(&book, 26).is_ok());
    assert!(executable_entry(&[], 99).is_err());
    let bids = [
        ("0.7300".into(), "0.25".into()),
        ("0.7400".into(), "0.30".into()),
        ("0.7299".into(), "5.00".into()),
    ];
    assert_eq!(executable_reduction(&bids, 73).unwrap(), 55);
    assert_eq!(executable_reduction(&bids, 72).unwrap(), 100);
    assert!(executable_reduction(&bids, 75).is_err());
    assert!(executable_reduction(&[], 73).is_err());
    assert!(executable_reduction(&[("0.7400".into(), "bad".into())], 73).is_err());
    let started = std::time::Instant::now();
    assert!(fresh_book(started).is_ok());
    assert!(fresh_book(started - std::time::Duration::from_secs(6)).is_err());
}

#[test]
fn reconcile_partial_fills_and_unacknowledged_orders() {
    let before = account(10_000, &[]);
    let intent = Intent {
        version: 1,
        ticker: "GAME".into(),
        client_order_id: "test".into(),
        bid_cents: 8,
        reduce_quantity_hundredths: None,
        submitted_after: now().timestamp() - 30,
        expires_at: now().timestamp() + 60,
        route: Some(authorize(&[], &before, "GAME", 8, now()).unwrap()),
        baseline: before.clone(),
    };
    let order: DemoOrderState = serde_json::from_value(json!({
        "order_id":"demo-1", "client_order_id":"test", "status":"canceled", "ticker":"GAME",
        "remaining_count_fp":"0.00", "fill_count_fp":"0.25"
    }))
    .unwrap();
    let fill: DemoFill = serde_json::from_value(json!({
        "fill_id":"fill-1", "order_id":"demo-1", "ticker":"GAME", "book_side":"bid",
        "is_taker":false, "count_fp":"0.25", "yes_price_dollars":"0.0800", "fee_cost":"0.0100"
    }))
    .unwrap();
    let fills = vec![fill];
    let (fills_match_order, _) = reconcile_order(Some(&order), &fills, false);
    let mut evidence = Evidence {
        environment: "kalshi_demo".into(),
        client_order_id: "test".into(),
        expires_at: intent.expires_at,
        order: Some(order),
        fills,
        fills_match_order,
        account_matches_baseline: false,
        canceled_without_fill: false,
    };
    assert!(verify_fill_transition(
        &intent,
        &evidence,
        &account(9_997, &[("GAME", "0.25")]),
        now()
    )
    .is_ok());
    assert!(verify_fill_transition(
        &intent,
        &evidence,
        &account(9_998, &[("GAME", "0.25")]),
        now()
    )
    .unwrap_err()
    .contains("cash"));
    assert!(verify_fill_transition(
        &intent,
        &evidence,
        &account(9_997, &[("GAME", "0.50")]),
        now()
    )
    .unwrap_err()
    .contains("positions"));
    evidence.fills[0].is_taker = true;
    let filled = account(9_997, &[("GAME", "0.25")]);
    assert!(verify_fill_transition(&intent, &evidence, &filled, now()).is_err());
    let mut lifecycle_route = intent.route.unwrap();
    lifecycle_route.lifecycle_entry = true;
    let intent = Intent {
        route: Some(lifecycle_route),
        ..intent
    };
    assert!(verify_fill_transition(&intent, &evidence, &filled, now()).is_ok());
    evidence.fills[0].fee_cost = "0.013500".into();
    assert!(verify_fill_transition(&intent, &evidence, &filled, now()).is_ok());
    assert!(verify_fill_transition(
        &intent,
        &evidence,
        &account(9_996, &[("GAME", "0.25")]),
        now()
    )
    .is_ok());
    assert!(verify_fill_transition(
        &intent,
        &evidence,
        &account(9_998, &[("GAME", "0.25")]),
        now()
    )
    .unwrap_err()
    .contains("cash"));
    evidence.fills[0].fee_cost = "0.050001".into();
    assert!(verify_fill_transition(&intent, &evidence, &filled, now())
        .unwrap_err()
        .contains("fee reserve"));
    evidence.fills[0].fee_cost = "0.013500".into();
    evidence.fills[0].yes_price_dollars = "0.0801".into();
    assert!(verify_fill_transition(&intent, &evidence, &filled, now())
        .unwrap_err()
        .contains("price bound"));
    evidence.order = None;
    evidence.fills.clear();
    let recovered_at = now() + TimeDelta::seconds(90);
    assert!(verify_fill_transition(&intent, &evidence, &before, now()).is_err());
    assert!(verify_fill_transition(&intent, &evidence, &before, recovered_at).is_ok());
    assert!(
        verify_fill_transition(&intent, &evidence, &account(9_999, &[]), recovered_at).is_err()
    );
}

#[test]
fn bounded_demo_reduction_reconciles_partial_exit_fees_cash_and_residual() {
    let before = account(9_970, &[("GAME", "0.50")]);
    assert!(authorize_reduction(&[], &before, "GAME", now()).is_err());
    let prior = Terminal {
        intent: None,
        client_order_id: "entry".into(),
        route: authorize(&[], &account(10_000, &[]), "GAME", 60, now()).unwrap(),
        state: before.clone(),
        evidence: json!(null),
    };
    assert!(authorize_reduction(
        std::slice::from_ref(&prior),
        &before,
        "OTHER",
        now() + TimeDelta::seconds(2)
    )
    .is_err());
    let (route, count) =
        authorize_reduction(&[prior], &before, "GAME", now() + TimeDelta::seconds(2)).unwrap();
    assert_eq!(count, 50);
    let intent = Intent {
        version: 1,
        route: Some(route),
        ticker: "GAME".into(),
        client_order_id: "reduce".into(),
        bid_cents: 50,
        reduce_quantity_hundredths: Some(count),
        submitted_after: now().timestamp() - 30,
        expires_at: now().timestamp() + 60,
        baseline: before,
    };
    let fill = json!({
        "fill_id":"partial", "order_id":"demo-exit", "ticker":"GAME", "book_side":"ask",
        "is_taker":true, "count_fp":"0.25", "yes_price_dollars":"0.5300", "fee_cost":"0.0100"
    });
    let mut evidence = Evidence {
        environment: "kalshi_demo".into(),
        client_order_id: "reduce".into(),
        expires_at: intent.expires_at,
        order: Some(
            serde_json::from_value(json!({
                "order_id":"demo-exit", "client_order_id":"reduce", "status":"canceled",
                "ticker":"GAME", "remaining_count_fp":"0.00", "fill_count_fp":"0.25"
            }))
            .unwrap(),
        ),
        fills: vec![serde_json::from_value(fill.clone()).unwrap()],
        fills_match_order: true,
        account_matches_baseline: false,
        canceled_without_fill: false,
    };
    let after = account(9_982, &[("GAME", "0.25")]);
    assert!(verify_fill_transition(&intent, &evidence, &after, now()).is_ok());
    assert!(verify_fill_transition(
        &intent,
        &evidence,
        &account(9_983, &[("GAME", "0.25")]),
        now()
    )
    .is_ok());
    assert!(verify_fill_transition(
        &intent,
        &evidence,
        &account(9_981, &[("GAME", "0.25")]),
        now()
    )
    .is_err());
    assert!(verify_fill_transition(&intent, &evidence, &account(9_982, &[]), now()).is_err());
    assert!(verify_fill_transition(
        &intent,
        &evidence,
        &account(9_982, &[("GAME", "0.25"), ("OTHER", "0.01")]),
        now()
    )
    .is_err());
    evidence.fills[0].yes_price_dollars = "0.4900".into();
    assert!(verify_fill_transition(&intent, &evidence, &after, now()).is_err());
    evidence.fills[0] = serde_json::from_value(fill).unwrap();
    evidence.order = None;
    evidence.fills.clear();
    assert!(verify_fill_transition(&intent, &evidence, &intent.baseline, now()).is_err());
    assert!(
        verify_fill_transition(&intent, &evidence, &after, now() + TimeDelta::seconds(90)).is_err()
    );
}
