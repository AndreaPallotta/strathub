use strathub_core::{
    CoreError, ExecutionSimulator, FeeSchedule, LiquidityRole, OrderBook, OrderIntent, OrderSide,
    Outcome, PositionKey, Price, PriceLevel, SettlementEvent, Venue,
};

fn p(cents: u8) -> Price {
    Price::from_cents(cents).unwrap()
}

fn lvl(cents: u8, size: f64) -> PriceLevel {
    PriceLevel::new(p(cents), size).unwrap()
}

fn book(
    venue: Venue,
    market: &str,
    outcome: Outcome,
    bids: Vec<PriceLevel>,
    asks: Vec<PriceLevel>,
) -> OrderBook {
    OrderBook::new(venue, market, outcome, 1_700_000_000_000, bids, asks).unwrap()
}

fn intent(
    strategy: &str,
    venue: Venue,
    market: &str,
    outcome: Outcome,
    side: OrderSide,
    qty: f64,
    limit: Option<Price>,
) -> OrderIntent {
    OrderIntent::new(strategy, venue, market, outcome, side, qty, limit, "test").unwrap()
}

#[test]
fn price_validation_complement_and_serde_roundtrip() {
    assert_eq!(Price::new(0.0).unwrap().value(), 0.0);
    assert_eq!(Price::new(1.0).unwrap().value(), 1.0);
    assert!((p(35).complement().value() - 0.65).abs() < 1e-12);
    assert!(Price::new(-0.01).is_err());
    assert!(Price::new(1.01).is_err());
    assert!(Price::new(f64::NAN).is_err());
    assert!(Price::new(f64::INFINITY).is_err());
    assert!(Price::from_cents(101).is_err());

    let serialized = serde_json::to_string(&p(42)).unwrap();
    let decoded: Price = serde_json::from_str(&serialized).unwrap();
    assert!((decoded.value() - 0.42).abs() < 1e-12);
    assert!(serde_json::from_str::<Price>("1.5").is_err());
    assert!(serde_json::from_str::<Price>("-0.1").is_err());
}

#[test]
fn orderbook_sorting_crossed_rejection_and_complement_parity() {
    let yes = book(
        Venue::Kalshi,
        "KXTEST",
        Outcome::Yes,
        vec![lvl(40, 10.0), lvl(45, 5.0)],
        vec![lvl(55, 8.0), lvl(50, 4.0)],
    );
    assert_eq!(yes.best_bid().unwrap().price, p(45));
    assert_eq!(yes.best_ask().unwrap().price, p(50));
    assert!((yes.mid_price().unwrap().value() - 0.475).abs() < 1e-12);
    assert!((yes.spread().unwrap() - 0.05).abs() < 1e-12);

    let no = yes.complement_book();
    assert_eq!(no.outcome, Outcome::No);
    assert_eq!(
        no.best_bid().unwrap().price.value(),
        p(50).complement().value()
    );
    assert_eq!(
        no.best_ask().unwrap().price.value(),
        p(45).complement().value()
    );
    assert_eq!(no.best_bid().unwrap().size, 4.0);
    assert_eq!(no.best_ask().unwrap().size, 5.0);

    let crossed = OrderBook::new(
        Venue::Kalshi,
        "KXTEST",
        Outcome::Yes,
        0,
        vec![lvl(55, 5.0)],
        vec![lvl(50, 5.0)],
    );
    assert!(matches!(crossed, Err(CoreError::CrossedOrderBook { .. })));
}

#[test]
fn multi_level_depth_slippage_partial_fills_and_limit_prices() {
    let mut sim = ExecutionSimulator::new(1_000.0, 500.0)
        .unwrap()
        .with_venue_fee(Venue::Polymarket, FeeSchedule::flat_bps(0.0, 0.0).unwrap());
    assert_eq!(
        sim.fee_schedule(Venue::Polymarket),
        FeeSchedule::FlatBps {
            maker_bps: 0.0,
            taker_bps: 0.0
        }
    );
    let kalshi_custom = FeeSchedule::binary_variance(0.0175, 0.07, true).unwrap();
    assert_eq!(sim.fee_schedule(Venue::Kalshi), kalshi_custom);

    let ob = book(
        Venue::Polymarket,
        "PM-1",
        Outcome::Yes,
        vec![lvl(40, 5.0)],
        vec![lvl(50, 4.0), lvl(55, 6.0), lvl(65, 10.0)],
    );

    // Limit price blocks all asks -> Ok(None)
    let miss = intent(
        "s1",
        Venue::Polymarket,
        "PM-1",
        Outcome::Yes,
        OrderSide::Buy,
        5.0,
        Some(p(49)),
    );
    assert_eq!(sim.execute(&miss, &ob).unwrap(), None);

    // Buy 15 with limit 60 -> fills 4@0.50 + 6@0.55 = 10 (partial fill, skips 0.65 level)
    let buy = intent(
        "s1",
        Venue::Polymarket,
        "PM-1",
        Outcome::Yes,
        OrderSide::Buy,
        15.0,
        Some(p(60)),
    );
    let fill = sim.execute(&buy, &ob).unwrap().unwrap();
    assert!(fill.is_partial());
    assert_eq!(fill.slices.len(), 2);
    assert!((fill.filled_quantity - 10.0).abs() < 1e-12);
    assert!((fill.notional_usd() - 5.30).abs() < 1e-12);
    assert!((fill.vwap_price.value() - 0.53).abs() < 1e-12);

    // Empty sell side returns EmptyOrderBook error
    let empty_bids = book(
        Venue::Polymarket,
        "PM-1",
        Outcome::Yes,
        vec![],
        vec![lvl(55, 10.0)],
    );
    let sell = intent(
        "s1",
        Venue::Polymarket,
        "PM-1",
        Outcome::Yes,
        OrderSide::Sell,
        5.0,
        None,
    );
    assert!(matches!(
        sim.execute(&sell, &empty_bids),
        Err(CoreError::EmptyOrderBook { .. })
    ));

    // Wrong market returns OrderBookMismatch
    let wrong = book(
        Venue::Polymarket,
        "PM-OTHER",
        Outcome::Yes,
        vec![lvl(50, 10.0)],
        vec![],
    );
    assert!(matches!(
        sim.execute(&sell, &wrong),
        Err(CoreError::OrderBookMismatch { .. })
    ));
}

#[test]
fn v2_exposure_leak_regression_repeated_full_closes() {
    // Tight $50 max exposure budget; trade $40 round-trip 25 times ($1,000 gross volume).
    let mut sim = ExecutionSimulator::new(500.0, 50.0)
        .unwrap()
        .with_venue_fee(Venue::Kalshi, FeeSchedule::Zero);
    let ob = book(
        Venue::Kalshi,
        "KXLEAK",
        Outcome::Yes,
        vec![lvl(40, 200.0)],
        vec![lvl(40, 200.0)],
    );

    for _ in 0..25 {
        let buy = intent(
            "arb",
            Venue::Kalshi,
            "KXLEAK",
            Outcome::Yes,
            OrderSide::Buy,
            100.0,
            None,
        );
        sim.execute(&buy, &ob).unwrap().unwrap();
        assert!((sim.ledger().total_exposure_usd() - 40.0).abs() < 1e-9);
        assert!((sim.ledger().available_exposure_usd() - 10.0).abs() < 1e-9);

        let sell = intent(
            "arb",
            Venue::Kalshi,
            "KXLEAK",
            Outcome::Yes,
            OrderSide::Sell,
            100.0,
            None,
        );
        sim.execute(&sell, &ob).unwrap().unwrap();
        assert!(sim.ledger().total_exposure_usd().abs() < 1e-9);
        assert!((sim.ledger().available_exposure_usd() - 50.0).abs() < 1e-9);
    }

    assert!((sim.ledger().cash_usd() - 500.0).abs() < 1e-9);
    assert!(sim.ledger().total_realized_pnl_usd().abs() < 1e-9);
}

#[test]
fn partial_close_strategy_isolation_and_fees() {
    let kalshi_fee = FeeSchedule::kalshi_default();
    let mut sim = ExecutionSimulator::new(1_000.0, 100.0).unwrap();

    // Strategy A buys 10 @ 0.40, then 10 @ 0.60 (cost basis 10.00, avg 0.50).
    let ob1 = book(
        Venue::Kalshi,
        "KXISO",
        Outcome::Yes,
        vec![lvl(38, 50.0)],
        vec![lvl(40, 50.0)],
    );
    let ob2 = book(
        Venue::Kalshi,
        "KXISO",
        Outcome::Yes,
        vec![lvl(58, 50.0)],
        vec![lvl(60, 50.0)],
    );
    let f1 = sim
        .execute(
            &intent(
                "A",
                Venue::Kalshi,
                "KXISO",
                Outcome::Yes,
                OrderSide::Buy,
                10.0,
                None,
            ),
            &ob1,
        )
        .unwrap()
        .unwrap();
    let f2 = sim
        .execute(
            &intent(
                "A",
                Venue::Kalshi,
                "KXISO",
                Outcome::Yes,
                OrderSide::Buy,
                10.0,
                None,
            ),
            &ob2,
        )
        .unwrap()
        .unwrap();
    let exp_f1 = kalshi_fee.calculate_fee(LiquidityRole::Taker, p(40), 10.0);
    let exp_f2 = kalshi_fee.calculate_fee(LiquidityRole::Taker, p(60), 10.0);
    assert!((f1.fee_usd - exp_f1).abs() < 1e-12);
    assert!((f2.fee_usd - exp_f2).abs() < 1e-12);

    // Strategy B independently buys 10 @ 0.40.
    sim.execute(
        &intent(
            "B",
            Venue::Kalshi,
            "KXISO",
            Outcome::Yes,
            OrderSide::Buy,
            10.0,
            None,
        ),
        &ob1,
    )
    .unwrap()
    .unwrap();
    assert!((sim.ledger().strategy_exposure_usd("A") - 10.0).abs() < 1e-9);
    assert!((sim.ledger().strategy_exposure_usd("B") - 4.0).abs() < 1e-9);

    // Strategy A sells 5 @ 0.70 (partial close releases 2.50 cost basis, leaves 15 @ 0.50 = 7.50).
    let ob3 = book(
        Venue::Kalshi,
        "KXISO",
        Outcome::Yes,
        vec![lvl(70, 50.0)],
        vec![lvl(72, 50.0)],
    );
    let f3 = sim
        .execute(
            &intent(
                "A",
                Venue::Kalshi,
                "KXISO",
                Outcome::Yes,
                OrderSide::Sell,
                5.0,
                None,
            ),
            &ob3,
        )
        .unwrap()
        .unwrap();
    let key_a = PositionKey::new("A", Venue::Kalshi, "KXISO", Outcome::Yes);
    let pos_a = sim.ledger().position(&key_a).unwrap();
    assert!((pos_a.quantity - 15.0).abs() < 1e-9);
    assert!((pos_a.avg_entry_price - 0.50).abs() < 1e-9);
    assert!((sim.ledger().strategy_exposure_usd("A") - 7.5).abs() < 1e-9);
    assert!((sim.ledger().strategy_exposure_usd("B") - 4.0).abs() < 1e-9);

    let expected_a_pnl = (5.0 * 0.70 - 2.50) - (f1.fee_usd + f2.fee_usd + f3.fee_usd);
    assert!((sim.ledger().strategy_realized_pnl_usd("A") - expected_a_pnl).abs() < 1e-9);

    // Update mark to 0.71 and verify unrealized PnL and equity identity.
    sim.update_mark(&ob3);
    assert!((sim.ledger().strategy_unrealized_pnl_usd("A") - (15.0 * 0.71 - 7.50)).abs() < 1e-9);
    assert!((sim.ledger().position(&key_a).unwrap().market_value() - 15.0 * 0.71).abs() < 1e-9);

    // Overselling B fails cleanly without altering ledger state.
    let before_cash = sim.ledger().cash_usd();
    let err = sim.execute(
        &intent(
            "B",
            Venue::Kalshi,
            "KXISO",
            Outcome::Yes,
            OrderSide::Sell,
            20.0,
            None,
        ),
        &ob3,
    );
    assert!(matches!(err, Err(CoreError::InsufficientPosition { .. })));
    assert!((sim.ledger().cash_usd() - before_cash).abs() < 1e-12);
    assert!(
        (sim.ledger().total_fees_usd() - (f1.fee_usd + f2.fee_usd + f3.fee_usd + f1.fee_usd)).abs()
            < 1e-9
    );
}

#[test]
fn binary_settlement_resolves_yes_and_no_and_blocks_post_settlement() {
    let mut sim = ExecutionSimulator::new(100.0, 100.0)
        .unwrap()
        .with_venue_fee(Venue::Kalshi, FeeSchedule::Zero);

    let yes_ob = book(
        Venue::Kalshi,
        "KXSET",
        Outcome::Yes,
        vec![lvl(35, 10.0)],
        vec![lvl(40, 10.0)],
    );
    let no_ob = yes_ob.complement_book();

    sim.execute(
        &intent(
            "bull",
            Venue::Kalshi,
            "KXSET",
            Outcome::Yes,
            OrderSide::Buy,
            10.0,
            None,
        ),
        &yes_ob,
    )
    .unwrap()
    .unwrap();
    sim.execute(
        &intent(
            "bear",
            Venue::Kalshi,
            "KXSET",
            Outcome::No,
            OrderSide::Buy,
            10.0,
            None,
        ),
        &no_ob,
    )
    .unwrap()
    .unwrap();
    assert!((sim.ledger().total_exposure_usd() - 10.50).abs() < 1e-9);

    let event = SettlementEvent {
        venue: Venue::Kalshi,
        market_id: "KXSET".to_string(),
        winning_outcome: Outcome::Yes,
        timestamp_ms: 1_700_000_010_000,
    };
    let recs = sim.settle_market(&event).unwrap();
    assert_eq!(recs.len(), 2);
    assert!(sim.ledger().is_market_settled(Venue::Kalshi, "KXSET"));
    assert!(sim.ledger().total_exposure_usd().abs() < 1e-9);
    // Bull paid $4, won $10 (+6); Bear paid $6.50, won $0 (-6.50); net = -$0.50
    assert!((sim.ledger().strategy_realized_pnl_usd("bull") - 6.0).abs() < 1e-9);
    assert!((sim.ledger().strategy_realized_pnl_usd("bear") + 6.5).abs() < 1e-9);
    assert!((sim.ledger().cash_usd() - 99.50).abs() < 1e-9);
    assert!(sim.ledger().equity_usd() > 99.0);
    assert_eq!(sim.ledger().all_positions().len(), 2);
    let bull_positions = sim.ledger().positions_for_strategy("bull");
    assert_eq!(bull_positions.len(), 1);
    assert_eq!(bull_positions[0].key.strategy_id, "bull");
    assert_eq!(bull_positions[0].key.outcome, Outcome::Yes);

    // Duplicate settlement & post-settlement trades are rejected.
    assert!(matches!(
        sim.settle_market(&event),
        Err(CoreError::MarketAlreadySettled { .. })
    ));
    assert!(matches!(
        sim.execute(
            &intent(
                "bull",
                Venue::Kalshi,
                "KXSET",
                Outcome::Yes,
                OrderSide::Buy,
                1.0,
                None
            ),
            &yes_ob
        ),
        Err(CoreError::MarketAlreadySettled { .. })
    ));

    // Also verify Outcome::No settlement pays $1.00 to No and $0.00 to Yes.
    let mut sim2 = ExecutionSimulator::new(100.0, 100.0)
        .unwrap()
        .with_venue_fee(Venue::Kalshi, FeeSchedule::Zero);
    let y2 = book(
        Venue::Kalshi,
        "KXNO",
        Outcome::Yes,
        vec![lvl(60, 10.0)],
        vec![lvl(60, 10.0)],
    );
    let n2 = y2.complement_book();
    sim2.execute(
        &intent(
            "yes_s",
            Venue::Kalshi,
            "KXNO",
            Outcome::Yes,
            OrderSide::Buy,
            10.0,
            None,
        ),
        &y2,
    )
    .unwrap()
    .unwrap();
    sim2.execute(
        &intent(
            "no_s",
            Venue::Kalshi,
            "KXNO",
            Outcome::No,
            OrderSide::Buy,
            10.0,
            None,
        ),
        &n2,
    )
    .unwrap()
    .unwrap();
    sim2.settle_market(&SettlementEvent {
        venue: Venue::Kalshi,
        market_id: "KXNO".to_string(),
        winning_outcome: Outcome::No,
        timestamp_ms: 1_700_000_020_000,
    })
    .unwrap();
    assert!((sim2.ledger().strategy_realized_pnl_usd("yes_s") + 6.0).abs() < 1e-9);
    assert!((sim2.ledger().strategy_realized_pnl_usd("no_s") - 6.0).abs() < 1e-9);
}

#[test]
fn deterministic_property_sequence_preserves_accounting_invariants() {
    let mut sim = ExecutionSimulator::new(2_000.0, 400.0).unwrap();
    let strategies = ["s1", "s2", "s3"];
    let markets = ["M1", "M2"];
    let mut seed: u64 = 0x5EED_CAFE_1234_5678;
    let mut next_u64 = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        seed
    };

    for step in 0..120 {
        let strat = strategies[(next_u64() as usize) % strategies.len()];
        let market = markets[(next_u64() as usize) % markets.len()];
        let outcome = if next_u64().is_multiple_of(2) {
            Outcome::Yes
        } else {
            Outcome::No
        };
        let bid_c = 20 + ((next_u64() % 50) as u8);
        let ask_c = bid_c + 2 + ((next_u64() % 6) as u8);
        let ob = book(
            Venue::Kalshi,
            market,
            outcome,
            vec![lvl(bid_c, 15.0), lvl(bid_c.saturating_sub(2), 20.0)],
            vec![lvl(ask_c, 15.0), lvl((ask_c + 2).min(99), 20.0)],
        );

        let qty = 1.0 + ((next_u64() % 12) as f64);
        let side = if next_u64().is_multiple_of(2) {
            OrderSide::Buy
        } else {
            OrderSide::Sell
        };
        let _ = sim.execute(
            &intent(strat, Venue::Kalshi, market, outcome, side, qty, None),
            &ob,
        );
        sim.update_mark(&ob);

        if step == 90 {
            let _ = sim.settle_market(&SettlementEvent {
                venue: Venue::Kalshi,
                market_id: "M1".to_string(),
                winning_outcome: Outcome::Yes,
                timestamp_ms: 1_700_000_090_000,
            });
        }

        let ledger = sim.ledger();
        let sum_basis: f64 = ledger
            .all_positions()
            .iter()
            .map(|p| p.cost_basis_usd)
            .sum();
        assert!((ledger.total_exposure_usd() - sum_basis).abs() < 1e-8);
        assert!(ledger.total_exposure_usd() <= ledger.max_exposure_usd() + 1e-9);
        assert!(ledger.cash_usd() >= -1e-9);

        let expected_equity = ledger.initial_cash_usd()
            + ledger.total_realized_pnl_usd()
            + ledger.total_unrealized_pnl_usd();
        assert!((ledger.equity_usd() - expected_equity).abs() < 1e-8);
    }
}
