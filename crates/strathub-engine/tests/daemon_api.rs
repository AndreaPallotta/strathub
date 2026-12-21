use futures_util::StreamExt;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;
use strathub_engine::{
    serve_on_listener, EngineConfig, EngineHandle, WebhookNotifier, WebhookPlatform,
};
use strathub_feeds::ReplayFeed;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn static_dashboard_serves_assets_and_spa_fallback_alongside_api() {
    let dir = std::env::temp_dir().join(format!("strathub_ui_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("index.html"), "<html>dashboard</html>").unwrap();
    std::fs::write(dir.join("app.js"), "console.log('ui')").unwrap();
    let engine = EngineHandle::with_default_strategies(EngineConfig::default()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = strathub_engine::serve_on_listener_with_static(listener, engine, dir).await;
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    assert_eq!(
        client
            .get(&base)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "<html>dashboard</html>"
    );
    assert_eq!(
        client
            .get(format!("{base}/app.js"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "console.log('ui')"
    );
    assert_eq!(
        client
            .get(format!("{base}/dashboard/backtests"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "<html>dashboard</html>"
    );
    assert_eq!(
        client
            .get(format!("{base}/api/health"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let _ = std::fs::remove_dir_all(
        std::env::temp_dir().join(format!("strathub_ui_{}", std::process::id())),
    );
}

fn samples_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/fixtures")
}

#[tokio::test]
async fn replay_uses_paired_market_ids_and_generates_paper_fills() {
    let dataset = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../data/samples/fed_decision_dec_2026.ndjson.gz");
    let engine = EngineHandle::with_default_strategies_for_markets(
        EngineConfig::default(),
        "KXFEDDECISION-26DEC-H25",
        "3215008",
    )
    .unwrap();
    let mut feed = ReplayFeed::from_path(dataset).unwrap();
    let events = engine
        .run_feed(&mut feed, Some(Duration::ZERO))
        .await
        .unwrap();
    let snapshot = engine.snapshot();
    assert_eq!(events, 4_673);
    assert!(!snapshot.recent_fills.is_empty());
    assert!(!snapshot.recent_execution_reports.is_empty());
    assert!(snapshot
        .recent_execution_reports
        .iter()
        .any(|report| report.status == "filled"));
    assert!(snapshot.recent_execution_reports.iter().all(|report| {
        report.requested_quantity > 0.0
            && report.filled_quantity <= report.requested_quantity
            && report.latency_ms < 1_000
    }));
    assert_ne!(snapshot.total_pnl_usd, 0.0);
}

#[tokio::test]
async fn daemon_rest_api_and_ws_stream_contract_tests() {
    // Spawn loopback webhook receiver.
    let wh_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let wh_addr = wh_listener.local_addr().unwrap();
    let wh_task = tokio::spawn(async move {
        let (mut stream, _) = wh_listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).await.unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]).to_string();
        let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
        let _ = stream.write_all(resp.as_bytes()).await;
        let _ = stream.shutdown().await;
        req
    });

    let cfg = EngineConfig {
        dataset_dir: samples_dir(),
        ..EngineConfig::default()
    };
    let engine = EngineHandle::with_default_strategies(cfg).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let eng_srv = engine.clone();
    tokio::spawn(async move {
        let _ = serve_on_listener(listener, eng_srv).await;
    });

    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    // Version, health, datasets, strategies, snapshot, and real sysinfo metrics.
    let ver: Value = client
        .get(format!("{base}/api/version"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ver["mode"], "paper");
    assert_eq!(ver["engine"], "strathub-engine");

    let health: Value = client
        .get(format!("{base}/api/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["status"], "ok");

    let readiness: Value = client
        .get(format!("{base}/api/risk/readiness"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(readiness["trading_mode"], "paper");
    assert_eq!(readiness["ready_for_demo"], false);
    assert_eq!(readiness["checks"][2]["name"], "demo_adapter_available");
    assert_eq!(readiness["checks"][3]["name"], "restart_reconciliation");

    let metrics: Value = client
        .get(format!("{base}/api/metrics"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(metrics["pid"].as_u64().unwrap() > 0);
    assert!(metrics["memory_bytes"].as_u64().unwrap() > 0);

    let datasets: Value = client
        .get(format!("{base}/api/datasets"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(datasets["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "fed_rate_2025_synthetic.ndjson"));

    let strategies: Value = client
        .get(format!("{base}/api/strategies"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(strategies.as_array().unwrap().len(), 2);
    assert!(strategies
        .as_array()
        .unwrap()
        .iter()
        .all(|s| s["enabled"] == true));
    assert!(engine.snapshot().running);

    // Strategy toggle & isolated per-strategy param update (+ 400 validation).
    let toggled = client
        .post(format!("{base}/api/strategies/mean_reversion_mm/toggle"))
        .json(&json!({ "enabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(toggled.status(), 200);
    let t_json: Value = toggled.json().await.unwrap();
    assert_eq!(t_json["enabled"], false);

    let updated = client
        .put(format!("{base}/api/strategies/cross_venue_arb/params"))
        .json(&json!({ "params": { "min_edge_usd": 0.01, "order_size": 10.0 } }))
        .send()
        .await
        .unwrap();
    assert_eq!(updated.status(), 200);

    let bad_param = client
        .put(format!("{base}/api/strategies/cross_venue_arb/params"))
        .json(&json!({ "params": { "min_edge_usd": 99.0 } }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_param.status(), 400);

    // Engine running toggle & emergency kill switch.
    let paused: Value = client
        .post(format!("{base}/api/engine/running"))
        .json(&json!({ "running": false }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(paused["running"], false);
    client
        .post(format!("{base}/api/engine/running"))
        .json(&json!({ "running": true }))
        .send()
        .await
        .unwrap();

    let killed: Value = client
        .post(format!("{base}/api/kill-switch"))
        .json(&json!({ "halted": true, "reason": "test halt" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(killed["kill_switch_halted"], true);
    let reset: Value = client
        .post(format!("{base}/api/kill-switch"))
        .json(&json!({ "halted": false }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reset["kill_switch_halted"], false);

    // Real backtest and optimizer jobs over HTTP.
    let bt: Value = client
        .post(format!("{base}/api/backtest"))
        .json(&json!({
            "dataset": "fed_rate_2025_synthetic.ndjson",
            "strategy_id": "cross_venue_arb",
            "params": { "min_edge_usd": 0.01 }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(bt["metrics"]["total_trades"].as_u64().unwrap() > 0);
    assert!(bt["metrics"]["total_pnl_usd"].as_f64().unwrap() > 0.0);

    let opt: Value = client
        .post(format!("{base}/api/optimize"))
        .json(&json!({
            "dataset": "fed_rate_2025_synthetic.ndjson",
            "strategy_id": "cross_venue_arb",
            "grids": [{ "name": "order_size", "values": [5.0, 10.0] }],
            "train_ratio": 0.7
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(opt["candidates_evaluated"], 2);

    // Webhook payload format & delivery check.
    let discord_payload = WebhookNotifier::build_payload(WebhookPlatform::Discord, "T", "M");
    assert!(discord_payload.get("embeds").is_some());
    let wh_resp = client
        .post(format!("{base}/api/webhooks/test"))
        .json(&json!({ "url": format!("http://{wh_addr}/hook"), "platform": "slack" }))
        .send()
        .await
        .unwrap();
    assert_eq!(wh_resp.status(), 200);
    let wh_req = wh_task.await.unwrap();
    assert!(wh_req.contains("StratHub v3 Test Alert"));

    // Connect WebSocket client and run ReplayFeed paper trading live.
    let (mut ws, _) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
    let first = ws.next().await.unwrap().unwrap().into_text().unwrap();
    assert!(first.contains("\"type\":\"engine_state\""));

    let mut feed =
        ReplayFeed::from_path(samples_dir().join("fed_rate_2025_synthetic.ndjson")).unwrap();
    let processed = engine
        .run_feed(&mut feed, Some(Duration::from_millis(0)))
        .await
        .unwrap();
    assert_eq!(processed, 19);

    let mut saw_fill = false;
    let mut saw_pnl = false;
    let mut saw_settlement = false;
    while let Ok(Some(Ok(msg))) = tokio::time::timeout(Duration::from_millis(100), ws.next()).await
    {
        if let Message::Text(text) = msg {
            if text.contains("\"type\":\"fill\"") {
                saw_fill = true;
            }
            if text.contains("\"type\":\"pnl_update\"") {
                saw_pnl = true;
            }
            if text.contains("\"type\":\"settlement\"") {
                saw_settlement = true;
            }
        }
    }
    assert!(saw_fill && saw_pnl && saw_settlement);

    let snap: Value = client
        .get(format!("{base}/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap["events_processed"], 19);
    assert!(snap["total_pnl_usd"].as_f64().unwrap() > 0.0);

    // Verify WS broadcast carries exact kill-switch halted true/false transitions.
    let mut rx = engine.subscribe();
    engine.trigger_kill_switch("direct test".to_string());
    let halted_evt = rx.recv().await.unwrap();
    assert!(serde_json::to_string(&halted_evt)
        .unwrap()
        .contains("\"kill_switch_halted\":true"));
    engine.reset_kill_switch();
    let _ = rx.recv().await.unwrap(); // log entry from trigger_kill_switch
    let reset_evt = rx.recv().await.unwrap();
    assert!(serde_json::to_string(&reset_evt)
        .unwrap()
        .contains("\"kill_switch_halted\":false"));

    // Verify direct register_strategy + process_feed_event APIs.
    let standalone = EngineHandle::new(EngineConfig::default()).unwrap();
    let arb = strathub_core::CrossVenueArbStrategy::new(
        "solo_arb",
        "KX",
        "PM",
        None,
        strathub_core::StrategyParams::new(),
    )
    .unwrap();
    standalone.register_strategy(Box::new(arb), true);
    let fills = standalone
        .process_feed_event(strathub_feeds::FeedEvent::TradeTick(
            strathub_feeds::TradeTick {
                venue: strathub_core::Venue::Kalshi,
                market_id: "KX".to_string(),
                outcome: strathub_core::Outcome::Yes,
                price: strathub_core::Price::from_cents(50).unwrap(),
                size: 1.0,
                taker_side: None,
                timestamp_ms: 1,
            },
        ))
        .unwrap();
    assert!(fills.is_empty());
}

#[tokio::test]
async fn nfl_shadow_strategy_and_exit_estimates_are_visible_in_the_api() {
    let engine = EngineHandle::new(EngineConfig::default()).unwrap();
    engine.enable_nfl_fair_value(true);
    engine.start_shadow_session(60_000);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_engine = engine.clone();
    tokio::spawn(async move {
        let _ = serve_on_listener(listener, server_engine).await;
    });

    let client = reqwest::Client::new();
    let base = format!("http://{addr}/api");
    let snapshot: Value = client
        .get(format!("{base}/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snapshot["strategies"][0]["id"], "nfl_fair_value");
    assert_eq!(snapshot["strategies"][0]["shadow_only"], true);
    assert_eq!(snapshot["strategies"][0]["enabled"], true);
    let toggled = client
        .post(format!("{base}/strategies/nfl_fair_value/toggle"))
        .json(&json!({"enabled": false}))
        .send()
        .await
        .unwrap();
    assert!(toggled.status().is_success());
    let candidates: Value = client
        .get(format!("{base}/nfl-candidates"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(candidates["enabled"], false);

    engine.finish_shadow_session("completed");
    let exits: Value = client
        .get(format!("{base}/shadow-exits"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        exits["latest"]["timestamp_ms"],
        engine
            .snapshot()
            .shadow_session
            .unwrap()
            .completed_at_ms
            .unwrap()
    );
    assert_eq!(exits["latest"]["full_close_pnl_usd"], 0.0);
    assert!(exits["five_minutes_ago"].is_null());
}

#[tokio::test]
async fn shadow_dashboard_commands_wait_for_session_acknowledgment() {
    let engine = EngineHandle::with_default_strategies(EngineConfig::default()).unwrap();
    let (sender, mut commands) = tokio::sync::mpsc::channel(1);
    let dashboard = engine.clone().with_shadow_controls(sender);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { serve_on_listener(listener, dashboard).await });

    let request = tokio::spawn(async move {
        reqwest::Client::new()
            .post(format!(
                "http://{addr}/api/strategies/mean_reversion_mm/observe-only"
            ))
            .json(&json!({ "observe_only": true }))
            .send()
            .await
            .unwrap()
    });
    let command = tokio::time::timeout(Duration::from_secs(3), commands.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(engine
        .strategies()
        .iter()
        .all(|strategy| strategy.routing_hold.is_none()));
    assert!(!request.is_finished());
    let result = engine.apply_shadow_control(command.control, 42);
    command.reply.send(result).unwrap();
    let response = request.await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["routing_hold"]["since_ms"], 42);
    server.abort();
}
