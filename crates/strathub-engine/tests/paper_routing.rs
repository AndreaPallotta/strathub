use strathub_core::{
    CoreError, OrderBook, OrderIntent, OrderSide, Outcome, ParamSpec, Price, PriceLevel, Strategy,
    StrategyContext, StrategyParams, Venue,
};
use strathub_engine::{EngineConfig, EngineHandle};
use strathub_feeds::FeedEvent;

struct Buyer(&'static str, StrategyParams);

impl Strategy for Buyer {
    fn id(&self) -> &str {
        self.0
    }

    fn name(&self) -> &str {
        self.id()
    }

    fn param_schema(&self) -> Vec<ParamSpec> {
        Vec::new()
    }

    fn params(&self) -> &StrategyParams {
        &self.1
    }

    fn update_params(&mut self, params: StrategyParams) -> Result<(), CoreError> {
        self.1 = params;
        Ok(())
    }

    fn on_tick(&mut self, _ctx: &StrategyContext<'_>, book: &OrderBook) -> Vec<OrderIntent> {
        let side = if book
            .best_bid()
            .is_some_and(|bid| bid.price.value() >= self.1.get("sell_at", f64::INFINITY))
        {
            OrderSide::Sell
        } else {
            OrderSide::Buy
        };
        vec![OrderIntent::new(
            self.id(),
            Venue::Kalshi,
            "game",
            Outcome::Yes,
            side,
            6.0,
            None,
            format!("test tick {}", book.market_id),
        )
        .unwrap()]
    }
}

fn book(market: &str, timestamp_ms: i64) -> FeedEvent {
    let price = Price::new(0.4).unwrap();
    FeedEvent::OrderBookSnapshot(
        OrderBook::new(
            Venue::Kalshi,
            market,
            Outcome::Yes,
            timestamp_ms,
            Vec::new(),
            vec![PriceLevel::new(price, 10.0).unwrap()],
        )
        .unwrap(),
    )
}

#[test]
fn paper_settlement_broadcasts_closed_position() {
    let engine = EngineHandle::new(EngineConfig::default()).unwrap();
    engine.register_strategy(Box::new(Buyer("first", StrategyParams::new())), true);
    let fills = engine
        .process_feed_event_at(book("game", 1_000), 1_001)
        .unwrap();
    assert_eq!(fills.len(), 1);
    let mut events = engine.subscribe();
    engine
        .process_feed_event_at(
            FeedEvent::Settlement(strathub_core::SettlementEvent {
                venue: Venue::Kalshi,
                market_id: "game".into(),
                winning_outcome: Outcome::Yes,
                timestamp_ms: 2_000,
            }),
            2_000,
        )
        .unwrap();
    assert!(
        std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(
            event,
            strathub_engine::EngineEvent::PositionUpdate { position }
                if position.key.strategy_id == "first" && position.quantity == 0.0
        ))
    );
    assert_eq!(engine.snapshot().total_exposure_usd, 0.0);
}

#[test]
fn shadow_routes_against_remaining_depth_and_reports_stale_quotes() {
    let engine = EngineHandle::new(EngineConfig::default()).unwrap();
    engine.register_strategy(Box::new(Buyer("first", StrategyParams::new())), true);
    engine.register_strategy(Box::new(Buyer("second", StrategyParams::new())), true);
    engine.configure_shadow_execution(250, 1_000, 0.0);
    engine.start_shadow_session_at(60_000, 1_000);

    let (fills, reports) = engine
        .process_feed_event_with_reports_at(book("game", 1_000), 1_001)
        .unwrap();
    assert_eq!(
        fills.iter().map(|fill| fill.filled_quantity).sum::<f64>(),
        10.0
    );
    assert_eq!(reports[0].status, "filled");
    assert_eq!(reports[1].status, "partial_fill");
    assert_eq!(reports[1].filled_quantity, 4.0);
    assert_eq!(reports[1].quote_timestamp_ms, Some(1_000));

    let (fills, reports) = engine
        .process_feed_event_with_reports_at(book("other", 1_100), 1_105)
        .unwrap();
    assert!(fills.is_empty());
    assert!(reports.iter().all(|report| report.status == "rejected"));

    let (fills, reports) = engine
        .process_feed_event_with_reports_at(book("other", 2_100), 2_105)
        .unwrap();
    assert!(fills.is_empty());
    assert!(reports
        .iter()
        .all(|report| report.status == "skipped_stale"));
    assert_eq!(
        engine.snapshot().recent_execution_reports.last(),
        reports.last()
    );
}

#[test]
fn shared_exposure_serializes_competing_strategy_fills_under_the_cap() {
    let engine = EngineHandle::new(EngineConfig {
        max_exposure_usd: 2.5,
        ..EngineConfig::default()
    })
    .unwrap();
    engine.register_strategy(Box::new(Buyer("first", StrategyParams::new())), true);
    engine.register_strategy(Box::new(Buyer("second", StrategyParams::new())), true);

    let fills = engine
        .process_feed_event_at(book("game", 1_000), 1_001)
        .unwrap();

    assert_eq!(fills.len(), 1);
    assert_eq!(fills[0].strategy_id, "first");
    assert!(engine.snapshot().total_exposure_usd <= 2.5);
}

#[test]
fn duplicate_settlement_fails_closed_and_latches_entry_hold() {
    let engine = EngineHandle::new(EngineConfig::default()).unwrap();
    engine.register_strategy(Box::new(Buyer("first", StrategyParams::new())), true);
    engine
        .process_feed_event_at(book("game", 1_000), 1_001)
        .unwrap();
    let settlement = || {
        FeedEvent::Settlement(strathub_core::SettlementEvent {
            venue: Venue::Kalshi,
            market_id: "game".into(),
            winning_outcome: Outcome::Yes,
            timestamp_ms: 2_000,
        })
    };
    engine.process_feed_event_at(settlement(), 2_000).unwrap();

    assert!(engine.process_feed_event_at(settlement(), 2_001).is_err());
    let (fills, reports) = engine
        .process_feed_event_with_reports_at(book("other", 3_000), 3_001)
        .unwrap();
    assert!(fills.is_empty());
    assert!(reports.iter().any(|report| report.status == "observe_only"));
}

#[test]
fn stale_feed_holds_routing_until_both_venues_recover_and_preserves_manual_hold() {
    let engine = EngineHandle::new(EngineConfig::default()).unwrap();
    for id in ["automatic", "manual"] {
        engine.register_strategy(Box::new(Buyer(id, StrategyParams::new())), true);
    }
    engine.configure_shadow_execution(0, 1_000, 0.0);
    engine.start_shadow_session_at(60_000, 1_000);
    engine.set_strategy_observe_only("manual", true).unwrap();

    let update = |venue, timestamp_ms| {
        let book = OrderBook::new(
            venue,
            "game",
            Outcome::Yes,
            timestamp_ms,
            vec![PriceLevel::new(Price::new(0.39).unwrap(), 20.0).unwrap()],
            vec![PriceLevel::new(Price::new(0.40).unwrap(), 20.0).unwrap()],
        )
        .unwrap();
        engine
            .process_feed_event_with_reports_at(FeedEvent::OrderBookSnapshot(book), timestamp_ms)
            .unwrap()
    };
    engine.check_shadow_feed_health_at(1_000);
    let (fills, reports) = update(Venue::Kalshi, 1_001);
    assert!(fills.is_empty());
    assert_eq!(reports.len(), 2);
    assert!(reports.iter().all(|report| report.status == "observe_only"));
    assert!(
        !engine.strategies()[0]
            .routing_hold
            .as_ref()
            .unwrap()
            .requires_review
    );

    let (fills, _) = update(Venue::Polymarket, 1_002);
    assert_eq!(fills.len(), 1);
    assert_eq!(fills[0].strategy_id, "automatic");
    assert!(
        engine.strategies()[1]
            .routing_hold
            .as_ref()
            .unwrap()
            .requires_review
    );

    engine.check_shadow_feed_health_at(2_010);
    let (fills, _) = update(Venue::Kalshi, 2_011);
    assert!(fills.is_empty());
    let (fills, _) = update(Venue::Polymarket, 2_012);
    assert_eq!(fills.len(), 1);
    assert_eq!(fills[0].strategy_id, "automatic");
}

#[test]
fn observe_only_evaluates_and_reports_without_filling_other_strategies_orders() {
    let engine = EngineHandle::new(EngineConfig::default()).unwrap();
    engine.register_strategy(Box::new(Buyer("held", StrategyParams::new())), true);
    engine.register_strategy(Box::new(Buyer("active", StrategyParams::new())), true);
    let summary = engine.set_strategy_observe_only("held", true).unwrap();
    assert!(summary.enabled && summary.routing_hold.is_some());

    let (fills, reports) = engine
        .process_feed_event_with_reports_at(book("game", 1_000), 1_001)
        .unwrap();
    assert_eq!(fills.len(), 1);
    assert_eq!(fills[0].strategy_id, "active");
    assert!(reports.iter().any(|report| report.strategy_id == "held"
        && report.status == "observe_only"
        && report.filled_quantity == 0.0));

    let summary = engine.set_strategy_observe_only("held", false).unwrap();
    assert!(summary.routing_hold.is_none());
    let (fills, _) = engine
        .process_feed_event_with_reports_at(book("game", 2_000), 2_001)
        .unwrap();
    assert!(fills.iter().any(|fill| fill.strategy_id == "held"));
}

#[test]
fn filtered_pnl_includes_fees_and_settlement_with_sport_attribution() {
    let engine = EngineHandle::new(EngineConfig::default()).unwrap();
    let pair = serde_json::from_value(serde_json::json!({
        "sport": "nfl", "event_key": "fixture", "away_team": "NE", "home_team": "KC",
        "kickoff_ms": 30_000, "kalshi_market_id": "game", "kalshi_yes_team": "NE",
        "polymarket_market_id": "poly", "polymarket_yes_token_id": "1",
        "polymarket_no_token_id": "2"
    }))
    .unwrap();
    engine.track_sports_games(vec![pair]);
    engine.register_strategy(Box::new(Buyer("fair", StrategyParams::new())), true);
    let mut events = engine.subscribe();
    engine
        .process_feed_event_at(book("game", 1_000), 1_001)
        .unwrap();
    let event = std::iter::from_fn(|| events.try_recv().ok())
        .find_map(|event| match event {
            strathub_engine::EngineEvent::PnlUpdate { breakdown, .. } => Some(breakdown),
            _ => None,
        })
        .unwrap();
    assert_eq!(event.len(), 1);
    assert_eq!(event[0].strategy_id, "fair");
    assert_eq!(event[0].sport, Some(strathub_feeds::Sport::Nfl));
    assert!(event[0].pnl_usd < 0.0);
    assert!((event[0].pnl_usd - engine.snapshot().total_pnl_usd).abs() < 1e-8);
    assert_eq!(engine.snapshot().pnl_timestamp_ms, Some(1_000));

    engine.track_sports_games(vec![]);
    engine
        .process_feed_event_at(
            FeedEvent::Settlement(strathub_core::SettlementEvent {
                venue: Venue::Kalshi,
                market_id: "game".into(),
                winning_outcome: Outcome::Yes,
                timestamp_ms: 2_000,
            }),
            2_000,
        )
        .unwrap();
    let snapshot = engine.snapshot();
    assert_eq!(snapshot.total_exposure_usd, 0.0);
    assert_eq!(
        snapshot.pnl_breakdown[0].sport,
        Some(strathub_feeds::Sport::Nfl)
    );
    assert!(snapshot.pnl_breakdown[0].pnl_usd > 0.0);
    assert!((snapshot.pnl_breakdown[0].pnl_usd - snapshot.total_pnl_usd).abs() < 1e-8);
}

#[test]
fn trade_pnl_exposes_the_buy_fee_and_the_net_close_in_snapshot_and_stream() {
    let engine = EngineHandle::new(EngineConfig::default()).unwrap();
    engine.register_strategy(
        Box::new(Buyer(
            "round_trip",
            StrategyParams::new().with_param("sell_at", 0.60),
        )),
        true,
    );
    let mut events = engine.subscribe();
    let buy = engine
        .process_feed_event_at(book("game", 1_000), 1_001)
        .unwrap()
        .pop()
        .unwrap();

    let sell_book = OrderBook::new(
        Venue::Kalshi,
        "game",
        Outcome::Yes,
        2_000,
        vec![PriceLevel::new(Price::new(0.60).unwrap(), 10.0).unwrap()],
        vec![],
    )
    .unwrap();
    let sell = engine
        .process_feed_event_at(FeedEvent::OrderBookSnapshot(sell_book), 2_001)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(sell.side, OrderSide::Sell);
    let expected_close = sell.notional_usd() - buy.notional_usd() - sell.fee_usd;
    let snapshot = engine.snapshot();
    assert_eq!(
        snapshot.recent_fills[0].realized_pnl_usd,
        Some(-buy.fee_usd)
    );
    assert!((snapshot.recent_fills[1].realized_pnl_usd.unwrap() - expected_close).abs() < 1e-9);
    let serialized = serde_json::to_value(&snapshot.recent_fills[0]).unwrap();
    assert_eq!(serialized["strategy_id"], "round_trip");
    assert_eq!(serialized["realized_pnl_usd"], -buy.fee_usd);

    let stream_records: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            strathub_engine::EngineEvent::Fill { fill } => fill.realized_pnl_usd,
            _ => None,
        })
        .collect();
    assert_eq!(stream_records.len(), 2);
    assert!((stream_records.iter().sum::<f64>() - snapshot.realized_pnl_usd).abs() < 1e-9);
}
