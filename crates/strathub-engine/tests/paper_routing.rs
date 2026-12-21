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
        vec![OrderIntent::new(
            self.id(),
            Venue::Kalshi,
            "game",
            Outcome::Yes,
            OrderSide::Buy,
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
