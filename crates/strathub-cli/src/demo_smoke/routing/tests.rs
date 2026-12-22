use super::*;
use serde_json::json;

#[test]
fn journal_can_resume_after_result_is_persisted() {
    let path = std::env::temp_dir().join(format!(
        "strathub-route-{}-{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap()
    ));
    let safety = Safety::open(path.clone()).unwrap();
    let baseline = serde_json::from_value::<DemoCheckpoint>(json!({
        "schema_version":1,"key_fingerprint":vec![0;32],"balance_cents":100,
        "positions":[],"resting_orders":{}
    }))
    .unwrap();
    let now = "2026-12-22T12:00:00Z".parse::<DateTime<Utc>>().unwrap();
    let meta = risk::authorize(&[], &baseline, "DEMO", 5, now).unwrap();
    let intent = Intent {
        version: 1,
        ticker: "DEMO".into(),
        client_order_id: "restart".into(),
        bid_cents: 5,
        submitted_after: now.timestamp() - 30,
        expires_at: now.timestamp() + 60,
        route: Some(meta),
        baseline: baseline.clone(),
    };
    let journal = Journal::open(&safety).unwrap();
    safety.record_active(&intent).unwrap();
    journal
        .record(&Terminal {
            route: meta,
            client_order_id: intent.client_order_id.clone(),
            state: baseline.clone(),
            evidence: json!({"terminal":true}),
        })
        .unwrap();
    let restarted = Safety::open(path.clone()).unwrap();
    assert!(restarted.ensure_route_available().is_err());
    let recovered = Journal::open(&restarted).unwrap();
    assert!(recovered.verify(&baseline));
    assert_eq!(recovered.entries[0].client_order_id, "restart");
    assert_eq!(
        restarted.active().unwrap().unwrap().route.unwrap().sequence,
        0
    );
    restarted.clear_active().unwrap();
    assert!(restarted.ensure_route_available().is_ok());
    assert_eq!(
        risk::authorize(&recovered.entries, &baseline, "DEMO", 5, now)
            .unwrap()
            .sequence,
        1
    );
    fs::remove_dir_all(path).unwrap();
}
