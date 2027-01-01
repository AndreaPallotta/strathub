use super::super::{finish, Safety};
use super::*;

struct Fixture {
    root: PathBuf,
    safety: Safety,
}

fn checkpoint(cents: i64, held: Option<&str>) -> DemoCheckpoint {
    let positions: Vec<Value> = held
        .into_iter()
        .map(|size| {
            json!({
                "ticker": "PRIVATE", "position_fp": size, "exchange_index": 0,
                "market_exposure_dollars": "0.0200",
            })
        })
        .collect();
    serde_json::from_value(json!({
        "schema_version": 1, "key_fingerprint": vec![7;32],
        "balance_cents": cents, "resting_orders": {}, "positions": positions,
    }))
    .unwrap()
}

impl Fixture {
    fn new() -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "strathub-offline-recovery-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            Utc::now().timestamp_nanos_opt().unwrap()
        ));
        fs::create_dir(&root).unwrap();
        let safety = Safety::open(root.clone()).unwrap();
        drop(safety.try_execution_lock().unwrap());
        safety.halt().unwrap();
        Self { root, safety }
    }

    fn order(
        &self,
        price: u8,
        size: &str,
        reducing: bool,
        after: DemoCheckpoint,
        error: Option<FeedError>,
    ) -> Intent {
        let journal = Journal::open(&self.safety).unwrap();
        let baseline = journal
            .entries
            .last()
            .map_or_else(|| checkpoint(10000, None), |r| r.state.clone());
        let index = journal.entries.len();
        let at = DateTime::from_timestamp(1_700_000_000 + 120 * index as i64, 0).unwrap();
        let (route, reduction) = if reducing {
            let (meta, qty) =
                risk::authorize_reduction(&journal.entries, &baseline, "PRIVATE", at).unwrap();
            (meta, Some(qty))
        } else {
            (
                risk::authorize(&journal.entries, &baseline, "PRIVATE", price, at).unwrap(),
                None,
            )
        };
        let id = format!("strathub-route-private-{index}");
        let intent = Intent {
            version: 1,
            route: Some(route),
            ticker: "PRIVATE".into(),
            client_order_id: id.clone(),
            bid_cents: price,
            reduce_quantity_hundredths: reduction,
            submitted_after: at.timestamp() - 30,
            expires_at: at.timestamp() + 60,
            baseline,
        };
        self.safety.record_active(&intent).unwrap();
        let order_id = format!("private-order-{index}");
        let matched = size == "0.00";
        let mut evidence = json!({
            "environment": "kalshi_demo", "client_order_id": id, "expires_at": intent.expires_at,
            "fills_match_order": error.is_none(), "canceled_without_fill": matched && error.is_none(),
            "account_matches_baseline": matched, "fills": [], "order": null,
        });
        if let Some(error) = error {
            record_failure(&journal, &intent, &error).unwrap();
        } else {
            evidence["order"] = json!({
                "ticker": "PRIVATE", "order_id": order_id, "client_order_id": id,
                "status": if reducing || size == "1.00" { "executed" } else { "canceled" },
                "fill_count_fp":size, "remaining_count_fp":"0.00",
            });
            if !matched {
                evidence["fills"] = json!([{
                    "order_id": order_id, "fill_id": format!("private-fill-{index}"),
                    "ticker":"PRIVATE", "count_fp":size, "fee_cost":"0.000000",
                    "is_taker":reducing, "book_side": if reducing { "ask" } else { "bid" },
                    "yes_price_dollars":format!("0.{price:02}00"),
                }]);
            }
        }
        let e: Evidence = serde_json::from_value(evidence).unwrap();
        risk::verify_fill_transition(&intent, &e, &after, Utc::now()).unwrap();
        let printed = finish(&self.safety, &journal, &intent, after, &e, true).unwrap();
        assert!(!printed.contains("key_fingerprint"));
        intent
    }

    fn receipt(&self, intent: &Intent) -> PathBuf {
        let path = self.root.join("receipt.json");
        write_new_json(
            &path,
            &json!({
                "environment":"kalshi_demo","client_order_id":intent.client_order_id,
                "order_id":"private-order-0","expires_at":intent.expires_at,
                "interrupted_after_submit":true,
            }),
        )
        .unwrap();
        path
    }

    fn report(&self, receipts: &[PathBuf]) -> Value {
        let output = recovery_report(&self.root, None, receipts, None).unwrap();
        for private in [
            "PRIVATE",
            "private-",
            "key_fingerprint",
            "client_order_id",
            "balance_cents",
        ] {
            assert!(!output.contains(private));
        }
        serde_json::from_str(&output).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn strategy_order_requires_the_same_fresh_passive_signal() {
    let fixture = Fixture::new();
    let first = fixture.order(39, "0.00", false, checkpoint(10000, None), None);
    let journal = Journal::open(&fixture.safety).unwrap();
    let row = &journal.entries[0];
    let at = row.route.reserved_at_ms.unwrap();
    for (ticker, cents, age, valid) in [
        ("PRIVATE", 39, 200, true),
        ("OTHER", 39, 200, false),
        ("PRIVATE", 40, 200, false),
        ("PRIVATE", 39, 15001, false),
        ("PRIVATE", 39, -1, false),
    ] {
        let mut review = Review {
            signal: Some(demo_strategy::RoutedSignal {
                client_order_id: first.client_order_id.clone(),
                ticker: ticker.into(),
                bid_cents: cents,
                observed_at_ms: at - age,
                received_at_ms: at - age,
                replayed_original_build: false,
                candidate: Value::Null,
            }),
            ..Default::default()
        };
        let checked = check_order(
            &mut review,
            &journal,
            row,
            Some(&first.baseline),
            Utc::now(),
        );
        assert_eq!(checked.is_ok(), valid);
        assert_eq!(review.matched_strategy.is_some(), valid);
    }
}

#[test]
fn replay_matches_restarts_partial_fills_reductions_and_settlement() {
    let fixture = Fixture::new();
    let first = fixture.order(1, "0.00", false, checkpoint(10000, None), None);
    let receipt = fixture.receipt(&first);
    fixture.order(8, "0.25", false, checkpoint(9998, Some("0.25")), None);
    fixture.order(8, "0.25", true, checkpoint(10000, None), None);
    let report = fixture.report(std::slice::from_ref(&receipt));
    assert_eq!(report["counts"]["verified_transitions"], 3);
    assert_eq!(report["counts"]["partial_fills"], 1);
    assert_eq!(report["checks"]["bounded_reduction"], true);
    assert_eq!(report["checks"]["forced_restart"], true);
    assert_eq!(report["checks"]["venue_rejection"], false);
    assert_eq!(report["live_demo_rehearsal_verified"], false);
    assert_eq!(report["historical_risk"]["historical_only"], true);
    assert_eq!(
        report["historical_risk"]["last_observed_utc_reservation_day"],
        "2023-11-14"
    );
    assert_eq!(
        report["historical_risk"]["reserved_cents_in_last_observed_day"],
        24
    );
    assert_eq!(
        report["historical_risk"]["remaining_cents_in_last_observed_day"],
        276
    );
    assert_eq!(
        report["historical_risk"]["limits"]["daily_worst_case_risk_cents"],
        300
    );
    assert_eq!(
        report["historical_risk"]["largest_daily_reserved_cents"],
        24
    );

    fixture.order(8, "1.00", false, checkpoint(9992, Some("1.00")), None);
    let journal = Journal::open(&fixture.safety).unwrap();
    let mut route = journal.entries[3].route;
    route.sequence = 4;
    route.reserve_cents = 0;
    let settled = DateTime::<Utc>::from_timestamp(1_700_000_480, 0).unwrap();
    route.reserved_at_ms = Some(settled.timestamp_millis());
    journal.record(&Terminal {
        client_order_id: "settlement-4".into(), route, intent: None, state: checkpoint(10092, None),
        evidence: json!({"environment": "kalshi_demo", "ticker":"PRIVATE","account_reconciled":true,
            "settlement_checkpoint_recorded":true, "market_result":"yes","payout_cents":100,
            "settled_at":settled, "settled_quantity_hundredths":100}),
    }).unwrap();
    assert_eq!(fixture.report(&[])["checks"]["settlement"], true);
    let path = result_path(&journal.path, 4);
    let mut row: Value = read(&path).unwrap();
    row["evidence"]["payout_cents"] = json!(99);
    fs::write(&path, row.to_string()).unwrap();
    assert!(recovery_report(&fixture.root, None, &[], None).is_err());
}

#[test]
fn expired_absence_requires_matching_fault_and_never_confuses_rate_limits_with_rejection() {
    let fixture = Fixture::new();
    let http = |status| FeedError::HttpStatus {
        venue: strathub_core::Venue::Kalshi,
        status,
        body: "must not persist".into(),
    };
    for fault in [http(429), FeedError::DemoSubmissionTransport, http(422)] {
        fixture.order(1, "0.00", false, checkpoint(10000, None), Some(fault));
    }
    let report = fixture.report(&[]);
    assert_eq!(report["counts"]["absent_after_expiry"], 3);
    assert_eq!(report["counts"]["recovered_transport_failures"], 1);
    assert_eq!(report["counts"]["recovered_order_rejections"], 1);
    assert_eq!(report["live_demo_rehearsal_verified"], false);
    let journal = Journal::open(&fixture.safety).unwrap();
    let path = failure_path(&journal, 0);
    let mut row: Value = read(&path).unwrap();
    assert!(!row.to_string().contains("must not persist"));
    row["client_order_id"] = json!("different");
    fs::write(path, row.to_string()).unwrap();
    assert!(recovery_report(&fixture.root, None, &[], None).is_err());
}

#[test]
fn offline_review_fails_closed_on_bad_receipts_locked_or_modified_journals() {
    let fixture = Fixture::new();
    let missing = fixture.root.join("no-such-store");
    assert!(recovery_report(&missing, None, &[], None).is_err());
    assert!(!missing.exists());
    let first = fixture.order(1, "0.00", false, checkpoint(10000, None), None);
    let receipt = fixture.receipt(&first);
    assert!(recovery_report(
        &fixture.root,
        None,
        &[receipt.clone(), receipt.clone()],
        None
    )
    .is_err());
    let lock = fixture.safety.try_execution_lock().unwrap();
    assert!(recovery_report(&fixture.root, None, &[], None).is_err());
    drop(lock);
    fixture.safety.record_active(&first).unwrap();
    assert_eq!(fixture.report(&[])["active_intent"], true);
    assert_eq!(
        fixture.report(&[])["historical_risk"]["status"],
        "unavailable"
    );
    let active_path = fixture.root.join("active.json");
    let mut active: Value = read(&active_path).unwrap();
    active["bid_cents"] = json!(99);
    fs::write(&active_path, active.to_string()).unwrap();
    let risk = fixture.report(&[])["historical_risk"].clone();
    assert_eq!(risk["status"], "unavailable");
    assert!(risk["reserved_cents_in_last_observed_day"].is_null());
    assert!(fixture.safety.active().unwrap().is_some());
    fixture.safety.clear_active().unwrap();
    let path = result_path(&fixture.safety.routing_dir(), 0);
    let mut row: Value = read(&path).unwrap();
    row.as_object_mut().unwrap().remove("intent");
    fs::write(&path, row.to_string()).unwrap();
    assert_eq!(fixture.report(&[])["counts"]["verified_transitions"], 0);
    assert!(recovery_report(&fixture.root, None, std::slice::from_ref(&receipt), None).is_err());
    let initial = fixture.root.join("before.json");
    write_new_json(&initial, &first.baseline).unwrap();
    assert!(recovery_report(&fixture.root, Some(&initial), &[receipt], None).is_ok());
    fixture.order(8, "0.25", false, checkpoint(9998, Some("0.25")), None);
    let path = result_path(&fixture.safety.routing_dir(), 1);
    let original: Value = read(&path).unwrap();
    for (field, wrong) in [
        ("/state/balance_cents", json!(10000)),
        ("/state/key_fingerprint/0", json!(6)),
        ("/evidence/fills/0/fee_cost", json!("0.060000")),
        ("/evidence/fills/0/order_id", json!("wrong")),
        ("/evidence/order/fill_count_fp", json!("0.50")),
        ("/evidence/order/ticker", json!("wrong")),
        ("/route/reserve_cents", json!(5)),
        ("/intent/bid_cents", json!(9)),
    ] {
        let mut altered = original.clone();
        *altered.pointer_mut(field).unwrap() = wrong;
        fs::write(&path, altered.to_string()).unwrap();
        assert!(
            recovery_report(&fixture.root, None, &[], None).is_err(),
            "{field}"
        );
    }
}

#[test]
fn historical_risk_summary_tracks_prior_utc_days() {
    let fixture = Fixture::new();
    fixture.order(1, "0.00", false, checkpoint(10000, None), None);
    fixture.order(2, "0.00", false, checkpoint(10000, None), None);
    let journal = Journal::open(&fixture.safety).unwrap();
    let mut rows = journal.entries;
    rows[1].route.day = rows[0].route.day.succ_opt().unwrap();
    rows[1].route.opening_risk_cents = 20;
    let summary = risk::historical_summary(&rows, None);
    let value = serde_json::to_value(summary).unwrap();
    assert_eq!(
        value["last_observed_utc_reservation_day"],
        rows[1].route.day.to_string()
    );
    assert_eq!(value["reserved_cents_in_last_observed_day"], 27);
    assert_eq!(value["largest_daily_reserved_cents"], 27);
}

#[test]
fn active_reduction_reservation_is_counted_only_when_intent_terms_match() {
    let fixture = Fixture::new();
    fixture.order(8, "0.25", false, checkpoint(9998, Some("0.25")), None);
    let journal = Journal::open(&fixture.safety).unwrap();
    let baseline = journal.entries.last().unwrap().state.clone();
    let at = DateTime::from_timestamp_millis(
        journal
            .entries
            .last()
            .unwrap()
            .route
            .reserved_at_ms
            .unwrap()
            + 120_000,
    )
    .unwrap();
    let (route, held) =
        risk::authorize_reduction(&journal.entries, &baseline, "PRIVATE", at).unwrap();
    let intent = Intent {
        version: 1,
        route: Some(route),
        ticker: "PRIVATE".into(),
        client_order_id: "strathub-route-pending".into(),
        bid_cents: 8,
        reduce_quantity_hundredths: Some(held.min(10)),
        submitted_after: at.timestamp() - 30,
        expires_at: at.timestamp() + 60,
        baseline,
    };
    fixture.safety.record_active(&intent).unwrap();
    let summary = fixture.report(&[])["historical_risk"].clone();
    assert_eq!(summary["unresolved_intent_reserved_cents"], 5);
    assert_eq!(summary["reserved_cents_in_last_observed_day"], 18);

    let active_path = fixture.root.join("active.json");
    let mut active: Value = read(&active_path).unwrap();
    active["submitted_after"] = json!(intent.submitted_after - 1);
    fs::write(&active_path, active.to_string()).unwrap();
    assert_eq!(
        fixture.report(&[])["historical_risk"]["status"],
        "unavailable"
    );
}

#[test]
fn lifecycle_active_entry_replays_its_lifecycle_flag() {
    let fixture = Fixture::new();
    let journal = Journal::open(&fixture.safety).unwrap();
    let baseline = checkpoint(10000, None);
    let at = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
    let mut route = risk::authorize(&journal.entries, &baseline, "PRIVATE", 1, at).unwrap();
    route.lifecycle_entry = true;
    let intent = Intent {
        version: 1,
        route: Some(route),
        ticker: "PRIVATE".into(),
        client_order_id: "strathub-route-lifecycle".into(),
        bid_cents: 1,
        reduce_quantity_hundredths: None,
        submitted_after: at.timestamp() - 30,
        expires_at: at.timestamp() + 60,
        baseline,
    };
    assert!(verified_active_route(&intent, &journal).is_some());
    let mut malformed = intent;
    malformed.reduce_quantity_hundredths = Some(1);
    assert!(verified_active_route(&malformed, &journal).is_none());
}
