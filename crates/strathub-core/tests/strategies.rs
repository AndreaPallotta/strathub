use std::collections::BTreeMap;
use strathub_core::{
    AccountLedger, CoreError, CrossVenueArbStrategy, DrawdownKillSwitch, ExecutionSimulator,
    FeeSchedule, MeanReversionMmStrategy, OrderBook, OrderIntent, OrderSide, Outcome, Price,
    PriceLevel, SettlementEvent, Strategy, StrategyContext, StrategyParams, Venue,
};

fn p(cents: u8) -> Price {
    Price::from_cents(cents).unwrap()
}

fn ob(venue: Venue, market: &str, bid_c: u8, ask_c: u8, size: f64) -> OrderBook {
    OrderBook::new(
        venue,
        market,
        Outcome::Yes,
        1_700_000_000_000,
        vec![PriceLevel::new(p(bid_c), size).unwrap()],
        vec![PriceLevel::new(p(ask_c), size).unwrap()],
    )
    .unwrap()
}

fn ctx<'a>(
    ledger: &'a AccountLedger,
    now_ms: i64,
    kill: bool,
    fee_kalshi: FeeSchedule,
    fee_polymarket: FeeSchedule,
) -> StrategyContext<'a> {
    StrategyContext {
        ledger,
        now_ms,
        kill_switch_triggered: kill,
        fee_kalshi,
        fee_polymarket,
    }
}

#[test]
fn isolated_params_validation_and_non_interference() {
    let mut map = BTreeMap::new();
    map.insert("min_edge".to_string(), 0.01);
    let mut p1 = StrategyParams::from_map(map);
    p1.set("order_size", 8.0).unwrap();
    assert_eq!(p1.as_map().len(), 2);
    assert!(matches!(
        p1.set("min_edge", f64::NAN),
        Err(CoreError::InvalidParam { .. })
    ));

    let p2 = StrategyParams::new()
        .with_param("min_edge", 0.25)
        .with_param("order_size", 2.0);
    let mut s1 = MeanReversionMmStrategy::new("mm_tight", p1).unwrap();
    let mut s2 = MeanReversionMmStrategy::new("mm_wide", p2).unwrap();
    s1.on_start();
    s2.on_start();

    let ledger = AccountLedger::new(1_000.0, 500.0).unwrap();
    let c = ctx(&ledger, 0, false, FeeSchedule::Zero, FeeSchedule::Zero);
    let warm = ob(Venue::Polymarket, "PM-1", 50, 52, 50.0);
    assert!(s1.on_tick(&c, &warm).is_empty());
    assert!(s2.on_tick(&c, &warm).is_empty());

    // Price drops from 0.51 mid to 0.45 ask: s1 buys 8, s2 stays flat (0.06 < 0.25).
    let dip = ob(Venue::Polymarket, "PM-1", 43, 45, 50.0);
    let i1 = s1.on_tick(&c, &dip);
    let i2 = s2.on_tick(&c, &dip);
    assert_eq!(i1.len(), 1);
    assert_eq!(i1[0].strategy_id, "mm_tight");
    assert_eq!(i1[0].side, OrderSide::Buy);
    assert_eq!(i1[0].quantity, 8.0);
    assert!(i2.is_empty());

    // Out-of-range param update rejected cleanly.
    let bad = StrategyParams::new().with_param("ema_alpha", 2.5);
    assert!(matches!(
        s1.update_params(bad),
        Err(CoreError::InvalidParam { .. })
    ));
    assert_eq!(s1.name(), "Binary Mean-Reversion MM");
    assert_eq!(s1.params().get("order_size", 0.0), 8.0);
}

#[test]
fn cross_venue_arb_respects_fees_slippage_caps_expiry_and_kill_switch() {
    let params = StrategyParams::new()
        .with_param("min_edge_usd", 0.02)
        .with_param("slippage_buffer", 0.005)
        .with_param("order_size", 10.0)
        .with_param("max_position", 15.0)
        .with_param("min_time_to_expiry_ms", 60_000.0);
    let mut strat =
        CrossVenueArbStrategy::new("arb1", "KXMKT", "PMMKT", Some(1_000_000), params).unwrap();
    strat.on_start();
    assert_eq!(strat.id(), "arb1");
    assert_eq!(strat.name(), "Cross-Venue Binary Arbitrage");
    assert_eq!(strat.param_schema().len(), 6);
    assert!(strat.update_params(strat.params().clone()).is_ok());

    let mut sim = ExecutionSimulator::new(1_000.0, 500.0).unwrap();
    let k_fee = FeeSchedule::kalshi_default();
    let p_fee = FeeSchedule::polymarket_default();

    // Gross spread = 1 - (0.47 + 0.50) = 0.03, but Kalshi taker fee at 0.47 (~0.018/u) + 0.005 slippage < 0.02 net -> NO trade!
    let k_tight = ob(Venue::Kalshi, "KXMKT", 45, 47, 50.0);
    let p_tight = ob(Venue::Polymarket, "PMMKT", 50, 52, 50.0);
    let c = ctx(sim.ledger(), 100_000, false, k_fee, p_fee);
    assert!(strat.on_tick(&c, &k_tight).is_empty());
    assert!(strat.on_tick(&c, &p_tight).is_empty());

    // Profitable spread: Buy Kalshi YES @ 0.40 + Buy Poly NO @ (1 - 0.52 = 0.48) => gross edge 0.12
    let k_arb = ob(Venue::Kalshi, "KXMKT", 38, 40, 50.0);
    let p_arb = ob(Venue::Polymarket, "PMMKT", 52, 54, 50.0);
    let intents = strat.on_tick(&c, &k_arb);
    assert_eq!(intents.len(), 2);
    assert_eq!(intents[0].venue, Venue::Kalshi);
    assert_eq!(intents[0].outcome, Outcome::Yes);
    assert_eq!(intents[1].venue, Venue::Polymarket);
    assert_eq!(intents[1].outcome, Outcome::No);

    // Execute both legs and invoke on_fill.
    let f_k = sim.execute(&intents[0], &k_arb).unwrap().unwrap();
    let p_no = p_arb.complement_book();
    let f_p = sim.execute(&intents[1], &p_no).unwrap().unwrap();
    strat.on_fill(&f_k);
    strat.on_fill(&f_p);
    assert_eq!(strat.fills_seen(), 2);

    // Room left under max_position (15) is 5 contracts.
    let c2 = ctx(sim.ledger(), 100_000, false, k_fee, p_fee);
    assert!(c2.strategy_exposure("arb1") > 0.0);
    let scaled = strat.on_tick(&c2, &k_arb);
    assert_eq!(scaled.len(), 2);
    assert!((scaled[0].quantity - 5.0).abs() < 1e-9);

    // Expiry guard blocks new entries.
    let c_exp = ctx(sim.ledger(), 950_000, false, k_fee, p_fee);
    assert!(strat.on_tick(&c_exp, &k_arb).is_empty());

    // Kill switch blocks new entries.
    let c_kill = ctx(sim.ledger(), 100_000, true, k_fee, p_fee);
    assert!(strat.on_tick(&c_kill, &k_arb).is_empty());

    // Settlement callback updates settlements_seen.
    let recs = sim
        .settle_market(&SettlementEvent {
            venue: Venue::Kalshi,
            market_id: "KXMKT".to_string(),
            winning_outcome: Outcome::Yes,
            timestamp_ms: 1_000_001,
        })
        .unwrap();
    strat.on_settle(&recs[0]);
    assert_eq!(strat.settlements_seen(), 1);
}

#[test]
fn quote_history_only_survives_continuous_subscriptions_to_the_same_outcome() {
    let ledger = AccountLedger::new(1_000.0, 500.0).unwrap();
    let c = ctx(&ledger, 0, false, FeeSchedule::Zero, FeeSchedule::Zero);
    let mut strategy = MeanReversionMmStrategy::new("mm", Default::default()).unwrap();
    let initial = ob(Venue::Polymarket, "swapped", 85, 87, 5.0);
    let opposite = ob(Venue::Polymarket, "swapped", 13, 15, 5.0);
    let steady = ob(Venue::Kalshi, "retained", 50, 52, 5.0);
    strategy.on_tick(&c, &initial);
    strategy.on_tick(&c, &steady);
    let mut original = strategy.clone().with_legacy_quote_history();
    for model in [&mut strategy, &mut original] {
        model.on_market_rotation(&[(Venue::Kalshi, "retained")]);
        assert!(model
            .ema_for(Venue::Kalshi, "retained", Outcome::Yes)
            .is_some());
    }
    assert!(strategy.on_tick(&c, &opposite).is_empty());
    assert_eq!(original.on_tick(&c, &opposite).len(), 1);
    strategy.on_feed_reset();
    assert_eq!(
        strategy.ema_for(Venue::Kalshi, "retained", Outcome::Yes),
        None
    );
    assert_eq!(
        strategy.ema_for(Venue::Polymarket, "swapped", Outcome::Yes),
        None
    );
}

#[test]
fn mean_reversion_mm_handles_skew_spread_limit_and_kill_switch_exits() {
    let params = StrategyParams::new()
        .with_param("ema_alpha", 0.5)
        .with_param("min_edge", 0.02)
        .with_param("inventory_skew", 0.01)
        .with_param("max_inventory", 10.0)
        .with_param("max_spread", 0.06)
        .with_param("order_size", 5.0);
    let mut strat = MeanReversionMmStrategy::new("mm1", params).unwrap();
    let mut sim = ExecutionSimulator::new(500.0, 200.0)
        .unwrap()
        .with_venue_fee(Venue::Polymarket, FeeSchedule::Zero);

    let c0 = ctx(sim.ledger(), 0, false, FeeSchedule::Zero, FeeSchedule::Zero);
    assert!(strat
        .on_tick(&c0, &ob(Venue::Polymarket, "M1", 50, 52, 50.0))
        .is_empty());
    assert!(
        (strat
            .ema_for(Venue::Polymarket, "M1", Outcome::Yes)
            .unwrap()
            - 0.51)
            .abs()
            < 1e-12
    );

    // Wide spread (> 0.06) is skipped.
    assert!(strat
        .on_tick(&c0, &ob(Venue::Polymarket, "M1", 40, 50, 50.0))
        .is_empty());

    // Dip triggers BUY (clear edge below EMA).
    let dip = ob(Venue::Polymarket, "M1", 42, 44, 50.0);
    let buy_intents = strat.on_tick(&c0, &dip);
    assert_eq!(buy_intents.len(), 1);
    assert_eq!(buy_intents[0].side, OrderSide::Buy);
    let f_buy = sim.execute(&buy_intents[0], &dip).unwrap().unwrap();
    strat.on_fill(&f_buy);
    assert_eq!(strat.fills_seen(), 1);

    // Under kill switch, BUY is suppressed while SELL exit still fires on rally.
    let rally = ob(Venue::Polymarket, "M1", 55, 57, 50.0);
    let c_kill = ctx(sim.ledger(), 10, true, FeeSchedule::Zero, FeeSchedule::Zero);
    let exit_intents = strat.on_tick(&c_kill, &rally);
    assert_eq!(exit_intents.len(), 1);
    assert_eq!(exit_intents[0].side, OrderSide::Sell);
    assert!((exit_intents[0].quantity - 5.0).abs() < 1e-9);
}

#[test]
fn drawdown_kill_switch_trips_filters_buys_and_resets() {
    assert!(DrawdownKillSwitch::new(0.0, 0.1).is_err());
    assert!(DrawdownKillSwitch::new(100.0, 0.0).is_err());
    assert!(DrawdownKillSwitch::new(100.0, 1.1).is_err());

    let mut ks = DrawdownKillSwitch::new(100.0, 0.10).unwrap();
    assert!(!ks.is_halted());
    assert!(!ks.observe_equity(120.0)); // new peak
    assert!((ks.current_drawdown_pct(114.0) - 0.05).abs() < 1e-12);
    assert!(!ks.observe_equity(114.0));
    assert!(ks.observe_equity(108.0)); // 10% drawdown from 120 peak
    assert!(ks.is_halted());
    assert!(ks.trigger_reason().unwrap().contains("10.00%"));

    let buy = OrderIntent::new(
        "s",
        Venue::Kalshi,
        "M",
        Outcome::Yes,
        OrderSide::Buy,
        5.0,
        None,
        "b",
    )
    .unwrap();
    let sell = OrderIntent::new(
        "s",
        Venue::Kalshi,
        "M",
        Outcome::Yes,
        OrderSide::Sell,
        5.0,
        None,
        "s",
    )
    .unwrap();
    let filtered = ks.filter_intents(vec![buy, sell]);
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].side, OrderSide::Sell);

    ks.reset(108.0);
    assert!(!ks.is_halted());
    assert!(ks.trigger_reason().is_none());
    ks.trigger_manual("operator halt");
    assert!(ks.is_halted());
    assert_eq!(ks.trigger_reason(), Some("operator halt"));
}
