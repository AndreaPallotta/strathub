use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use strathub_core::{
    BacktestConfig, BacktestEngine, BacktestEvent, BacktestReport, CrossVenueArbStrategy,
    FeeSchedule, MeanReversionMmStrategy, OptimizationConfig, OrderBook, Outcome, ParamGridAxis,
    ParameterOptimizer, Price, PriceLevel, SettlementEvent, StrategyParams, Venue,
};

static TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp_path(name: &str) -> PathBuf {
    let n = TMP_SEQ.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "strathub_bt_test_{}_{}_{name}",
        std::process::id(),
        n
    ))
}

fn snap(venue: Venue, market: &str, bid_c: u8, ask_c: u8, size: f64, ts: i64) -> BacktestEvent {
    BacktestEvent::OrderBookSnapshot(
        OrderBook::new(
            venue,
            market,
            Outcome::Yes,
            ts,
            vec![PriceLevel::new(Price::from_cents(bid_c).unwrap(), size).unwrap()],
            vec![PriceLevel::new(Price::from_cents(ask_c).unwrap(), size).unwrap()],
        )
        .unwrap(),
    )
}

fn build_paired_dataset(winning: Outcome) -> Vec<BacktestEvent> {
    let t0 = 1_765_000_000_000i64;
    let mut events = vec![
        snap(Venue::Kalshi, "KX", 38, 40, 100.0, t0),
        snap(Venue::Polymarket, "PM", 52, 54, 100.0, t0 + 100),
        snap(Venue::Kalshi, "KX", 44, 46, 100.0, t0 + 1_000),
        snap(Venue::Polymarket, "PM", 50, 52, 100.0, t0 + 1_100),
        snap(Venue::Kalshi, "KX", 36, 38, 100.0, t0 + 2_000),
        snap(Venue::Polymarket, "PM", 54, 56, 100.0, t0 + 2_100),
        snap(Venue::Kalshi, "KX", 58, 60, 100.0, t0 + 3_000),
        snap(Venue::Polymarket, "PM", 56, 58, 100.0, t0 + 3_100),
        snap(Venue::Kalshi, "KX", 40, 42, 100.0, t0 + 4_000),
        snap(Venue::Polymarket, "PM", 55, 57, 100.0, t0 + 4_100),
        snap(Venue::Kalshi, "KX", 68, 70, 100.0, t0 + 5_000),
        snap(Venue::Polymarket, "PM", 66, 68, 100.0, t0 + 5_100),
        BacktestEvent::Settlement(SettlementEvent {
            venue: Venue::Kalshi,
            market_id: "KX".to_string(),
            winning_outcome: winning,
            timestamp_ms: t0 + 6_000,
        }),
        BacktestEvent::Settlement(SettlementEvent {
            venue: Venue::Polymarket,
            market_id: "PM".to_string(),
            winning_outcome: winning,
            timestamp_ms: t0 + 6_100,
        }),
    ];
    events.sort_by_key(|e| match e {
        BacktestEvent::OrderBookSnapshot(b) => b.timestamp_ms,
        BacktestEvent::Settlement(s) => s.timestamp_ms,
    });
    events
}

#[test]
fn different_strategies_params_and_settlements_produce_distinct_results() {
    let yes_data = build_paired_dataset(Outcome::Yes);
    let cfg = BacktestConfig {
        initial_cash_usd: 2_000.0,
        max_exposure_usd: 1_000.0,
        max_drawdown_pct: 0.50,
        fee_kalshi: FeeSchedule::kalshi_default(),
        fee_polymarket: FeeSchedule::polymarket_default(),
    };
    let engine = BacktestEngine::new(cfg);

    let arb_small_p = StrategyParams::new()
        .with_param("min_edge_usd", 0.01)
        .with_param("order_size", 5.0)
        .with_param("max_position", 50.0);
    let arb_large_p = StrategyParams::new()
        .with_param("min_edge_usd", 0.01)
        .with_param("order_size", 20.0)
        .with_param("max_position", 50.0);

    let mut arb_small = CrossVenueArbStrategy::new("arb_s", "KX", "PM", None, arb_small_p).unwrap();
    let mut arb_large = CrossVenueArbStrategy::new("arb_l", "KX", "PM", None, arb_large_p).unwrap();
    let mut mm_yes = MeanReversionMmStrategy::new(
        "mm",
        StrategyParams::new()
            .with_param("ema_alpha", 0.5)
            .with_param("min_edge", 0.02)
            .with_param("order_size", 10.0),
    )
    .unwrap();
    let mut mm_no = mm_yes.clone();

    let r_small = engine.run(&mut arb_small, &yes_data).unwrap();
    let r_large = engine.run(&mut arb_large, &yes_data).unwrap();
    let r_mm_yes = engine.run(&mut mm_yes, &yes_data).unwrap();

    // Truncate after the dip so MM holds open long Kalshi YES into opposite settlements.
    let mut held_yes = yes_data[..10].to_vec();
    held_yes.push(BacktestEvent::Settlement(SettlementEvent {
        venue: Venue::Kalshi,
        market_id: "KX".to_string(),
        winning_outcome: Outcome::Yes,
        timestamp_ms: 1_765_000_005_000,
    }));
    let mut held_no = yes_data[..10].to_vec();
    held_no.push(BacktestEvent::Settlement(SettlementEvent {
        venue: Venue::Kalshi,
        market_id: "KX".to_string(),
        winning_outcome: Outcome::No,
        timestamp_ms: 1_765_000_005_000,
    }));
    let r_held_yes = engine.run(&mut mm_no.clone(), &held_yes).unwrap();
    let r_held_no = engine.run(&mut mm_no, &held_no).unwrap();

    assert!(r_small.metrics.total_trades > 0);
    assert!(r_large.metrics.total_pnl_usd > r_small.metrics.total_pnl_usd);
    assert_ne!(r_mm_yes.metrics.total_trades, r_small.metrics.total_trades);
    assert_ne!(
        r_mm_yes.metrics.total_pnl_usd,
        r_small.metrics.total_pnl_usd
    );
    // Opposite settlement resolution flips PnL sign for directional MM inventory.
    assert_ne!(
        r_held_yes.metrics.total_pnl_usd,
        r_held_no.metrics.total_pnl_usd
    );
    assert_eq!(r_small.events_processed, yes_data.len());
    assert_eq!(r_small.equity_curve.len(), yes_data.len());
    assert!(r_small.metrics.total_fees_usd > 0.0);
    assert_eq!(r_small.settlements.len(), 4);
    assert!(r_small.metrics.max_drawdown_pct > 0.0);
    assert!((r_small.metrics.win_rate - 0.5).abs() < 1e-12);
    assert!(r_small.metrics.profit_factor > 1.0 && r_small.metrics.profit_factor < 99.0);
    assert!(r_small.metrics.sharpe_ratio.is_finite() && r_small.metrics.sharpe_ratio > 0.0);
}

#[test]
fn artifact_save_and_load_roundtrips_plain_and_gzip() {
    let data = build_paired_dataset(Outcome::Yes);
    let engine = BacktestEngine::new(BacktestConfig::default());
    let mut strat = CrossVenueArbStrategy::new(
        "arb_art",
        "KX",
        "PM",
        None,
        StrategyParams::new().with_param("min_edge_usd", 0.01),
    )
    .unwrap();
    let report = engine.run(&mut strat, &data).unwrap();

    let json_path = temp_path("report.json");
    let gz_path = temp_path("report.json.gz");
    let (raw_j, written_j) = report.save_artifact(&json_path).unwrap();
    let (raw_g, written_g) = report.save_artifact(&gz_path).unwrap();
    assert_eq!(raw_j, written_j);
    assert_eq!(raw_j, raw_g);
    assert!(written_g < raw_g);

    let loaded_j = BacktestReport::load_artifact(&json_path).unwrap();
    let loaded_g = BacktestReport::load_artifact(&gz_path).unwrap();
    assert_eq!(loaded_j.strategy_id, report.strategy_id);
    assert_eq!(loaded_g.strategy_id, report.strategy_id);
    assert_eq!(loaded_j.fills.len(), report.fills.len());
    assert_eq!(loaded_g.fills.len(), report.fills.len());
    assert_eq!(loaded_j.settlements.len(), report.settlements.len());
    assert_eq!(loaded_g.settlements.len(), report.settlements.len());
    assert!((loaded_j.metrics.total_pnl_usd - report.metrics.total_pnl_usd).abs() < 1e-12);
    assert!((loaded_g.metrics.total_pnl_usd - report.metrics.total_pnl_usd).abs() < 1e-12);
    assert!((loaded_g.metrics.sharpe_ratio - report.metrics.sharpe_ratio).abs() < 1e-12);

    let _ = fs::remove_file(&json_path);
    let _ = fs::remove_file(&gz_path);
}

#[test]
fn rayon_walk_forward_optimizer_ranks_deterministically_and_validates_inputs() {
    assert!(ParamGridAxis::linspace("x", 0.1, 0.05, 0.01).is_err());
    assert!(ParamGridAxis::linspace("x", 0.0, 1.0, 0.0).is_err());
    assert!(ParameterOptimizer::new(OptimizationConfig {
        train_ratio: 0.05,
        ..OptimizationConfig::default()
    })
    .is_err());
    assert!(ParameterOptimizer::new(OptimizationConfig {
        overfitting_penalty: -1.0,
        ..OptimizationConfig::default()
    })
    .is_err());

    let data = build_paired_dataset(Outcome::Yes);
    let opt = ParameterOptimizer::new(OptimizationConfig {
        backtest: BacktestConfig::default(),
        train_ratio: 0.65,
        overfitting_penalty: 0.50,
    })
    .unwrap();

    assert!(opt
        .run_walk_forward(&data[..1], &[], |p| {
            Ok(Box::new(CrossVenueArbStrategy::new(
                "a", "KX", "PM", None, p,
            )?))
        })
        .is_err());

    let axes = vec![
        ParamGridAxis::linspace("min_edge_usd", 0.01, 0.04, 0.015).unwrap(),
        ParamGridAxis::linspace("order_size", 5.0, 15.0, 5.0).unwrap(),
    ];
    let grid = ParameterOptimizer::expand_grid(&axes);
    assert_eq!(grid.len(), 9);

    let factory = |p: StrategyParams| -> Result<Box<dyn strathub_core::Strategy>, _> {
        Ok(Box::new(CrossVenueArbStrategy::new(
            "opt_arb", "KX", "PM", None, p,
        )?))
    };
    let r1 = opt.run_walk_forward(&data, &axes, factory).unwrap();
    let r2 = opt.run_walk_forward(&data, &axes, factory).unwrap();
    assert_eq!(r1, r2);
    assert_eq!(r1.candidates_evaluated, 9);
    assert_eq!(r1.train_events + r1.validation_events, data.len());
    assert!(r1.ranked[0].score >= r1.ranked.last().unwrap().score);
    assert!(r1.ranked.iter().all(|c| c.overfitting_gap >= 0.0));
}
