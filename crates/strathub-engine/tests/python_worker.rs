use std::path::Path;
use std::time::{Duration, Instant};
use strathub_core::{
    AccountLedger, BacktestConfig, BacktestEngine, BacktestEvent, FeeSchedule, OrderBook,
    OrderSide, Outcome, Price, PriceLevel, SettlementEvent, Strategy, StrategyContext,
    StrategyParams, Venue,
};
use strathub_engine::{PythonWorkerConfig, PythonWorkerStrategy, WorkerError};

fn sdk_root() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk/python")
}

fn book(bid_c: u8, ask_c: u8, ts: i64) -> OrderBook {
    OrderBook::new(
        Venue::Polymarket,
        "PM-PY",
        Outcome::Yes,
        ts,
        vec![PriceLevel::new(Price::from_cents(bid_c).unwrap(), 50.0).unwrap()],
        vec![PriceLevel::new(Price::from_cents(ask_c).unwrap(), 50.0).unwrap()],
    )
    .unwrap()
}

#[test]
fn python_reference_strategy_runs_inside_backtest_engine() {
    let cfg = PythonWorkerConfig::for_module("strathub_sdk.examples.binary_arb", sdk_root());
    assert!(cfg.auto_restart);
    let params = StrategyParams::new()
        .with_param("entry_max_ask", 0.48)
        .with_param("exit_min_bid", 0.62)
        .with_param("order_size", 10.0)
        .with_param("max_position", 20.0);
    let mut strategy = PythonWorkerStrategy::spawn(cfg, params).unwrap();
    assert_eq!(strategy.id(), "py_binary_arb");
    assert_eq!(strategy.name(), "Python Reference Binary Arb");
    assert!(strategy.last_error().is_none());
    assert!(!strategy.circuit_open());

    strategy
        .update_params(
            StrategyParams::new()
                .with_param("entry_max_ask", 0.46)
                .with_param("exit_min_bid", 0.64)
                .with_param("order_size", 10.0)
                .with_param("max_position", 20.0),
        )
        .unwrap();

    let events = vec![
        BacktestEvent::OrderBookSnapshot(book(42, 44, 1_000)), // BUY 10 @ 0.44
        BacktestEvent::OrderBookSnapshot(book(66, 68, 2_000)), // SELL 10 @ 0.66 (+$2.20)
        BacktestEvent::OrderBookSnapshot(book(40, 42, 3_000)), // BUY 10 @ 0.42
        BacktestEvent::Settlement(SettlementEvent {
            venue: Venue::Polymarket,
            market_id: "PM-PY".to_string(),
            winning_outcome: Outcome::Yes,
            timestamp_ms: 4_000, // settles +$5.80
        }),
    ];

    let report = BacktestEngine::new(BacktestConfig {
        fee_polymarket: FeeSchedule::Zero,
        ..BacktestConfig::default()
    })
    .run(&mut strategy, &events)
    .unwrap();

    assert!(strategy.last_error().is_none());
    assert!(!strategy.circuit_open());
    assert_eq!(strategy.restart_count(), 0);
    assert!(report.fills.iter().any(|f| f.side == OrderSide::Buy));
    assert!(report.fills.iter().any(|f| f.side == OrderSide::Sell));
    assert!((report.metrics.total_pnl_usd - 8.0).abs() < 1e-9);
    assert_eq!(report.settlements.len(), 1);
}

#[test]
fn python_worker_enforces_tick_timeout_and_opens_circuit_breaker() {
    let script = r#"
import json, sys, time
for line in sys.stdin:
    req = json.loads(line)
    m = req.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":req["id"],"result":{"strategy_id":"hang","name":"Hang"}}), flush=True)
    elif m == "on_tick":
        time.sleep(5.0)
    elif m == "shutdown":
        print(json.dumps({"jsonrpc":"2.0","id":req["id"],"result":{"ok":True}}), flush=True)
        break
"#;
    let cfg = PythonWorkerConfig {
        args: vec!["-u".to_string(), "-c".to_string(), script.to_string()],
        tick_timeout: Duration::from_millis(80),
        max_consecutive_failures: 2,
        auto_restart: true,
        ..PythonWorkerConfig::default()
    };
    let mut worker = PythonWorkerStrategy::spawn(cfg, StrategyParams::new()).unwrap();
    let ledger = AccountLedger::new(1_000.0, 500.0).unwrap();
    let ctx = StrategyContext {
        ledger: &ledger,
        now_ms: 1,
        kill_switch_triggered: false,
        fee_kalshi: FeeSchedule::Zero,
        fee_polymarket: FeeSchedule::Zero,
    };
    let ob = book(45, 50, 1);

    assert!(matches!(
        worker.tick_checked(&ctx, &ob),
        Err(WorkerError::Timeout { .. })
    ));
    assert!(!worker.circuit_open());
    assert!(matches!(
        worker.tick_checked(&ctx, &ob),
        Err(WorkerError::Timeout { .. })
    ));
    assert!(worker.circuit_open());
    assert!(worker.restart_count() >= 1);

    let t0 = Instant::now();
    assert!(matches!(
        worker.tick_checked(&ctx, &ob),
        Err(WorkerError::CircuitOpen { failures: 2, .. })
    ));
    assert!(t0.elapsed() < Duration::from_millis(50));
}

#[test]
fn python_worker_captures_stderr_and_surfaces_remote_errors_without_fallback() {
    let script = r#"
import json, sys
for line in sys.stdin:
    req = json.loads(line)
    m = req.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":req["id"],"result":{"strategy_id":"err","name":"Err"}}), flush=True)
    elif m == "on_tick":
        sys.stderr.write("boom stderr line\n")
        sys.stderr.flush()
        print(json.dumps({"jsonrpc":"2.0","id":req["id"],"error":{"code":-32000,"message":"bad tick"}}), flush=True)
    elif m == "shutdown":
        print(json.dumps({"jsonrpc":"2.0","id":req["id"],"result":{"ok":True}}), flush=True)
        break
"#;
    let cfg = PythonWorkerConfig {
        args: vec!["-u".to_string(), "-c".to_string(), script.to_string()],
        tick_timeout: Duration::from_secs(2),
        max_consecutive_failures: 3,
        ..PythonWorkerConfig::default()
    };
    let mut worker = PythonWorkerStrategy::spawn(cfg, StrategyParams::new()).unwrap();
    let ledger = AccountLedger::new(1_000.0, 500.0).unwrap();
    let ctx = StrategyContext {
        ledger: &ledger,
        now_ms: 1,
        kill_switch_triggered: false,
        fee_kalshi: FeeSchedule::Zero,
        fee_polymarket: FeeSchedule::Zero,
    };
    let ob = book(45, 50, 1);

    let err = worker.tick_checked(&ctx, &ob).unwrap_err();
    assert!(matches!(err, WorkerError::RemoteError { code: -32000, .. }));
    // Strategy::on_tick must return empty Vec (no silent fake fallback trades).
    assert!(worker.on_tick(&ctx, &ob).is_empty());
    assert!(worker.last_error().unwrap().contains("bad tick"));
    assert_eq!(worker.error_log().len(), 2);

    // Give the stderr reader thread a brief moment to drain.
    let mut saw_stderr = false;
    for _ in 0..20 {
        if worker
            .captured_stderr()
            .iter()
            .any(|l| l.contains("boom stderr line"))
        {
            saw_stderr = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(saw_stderr);
}
