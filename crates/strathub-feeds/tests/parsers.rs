use std::collections::HashMap;
use std::time::Duration;
use strathub_core::{OrderSide, Outcome, Venue};
use strathub_feeds::{
    build_clob_ws_subscribe_payload, check_staleness, parse_candlesticks_response,
    parse_clob_orderbook, parse_clob_price_history, parse_clob_ws_message, parse_gamma_markets,
    parse_markets_response, parse_orderbook_response, parse_trades_response, FeedError, FeedEvent,
    PairRegistry, RetryPolicy,
};

#[test]
fn parses_kalshi_markets_orderbook_sparse_trades_and_candles() {
    let markets = parse_markets_response(include_str!("fixtures/kalshi_markets.json")).unwrap();
    assert_eq!(markets.len(), 3);
    assert_eq!(markets[0].market_id, "KXFED-26DEC-T425");
    assert_eq!(markets[0].settled_outcome, None);
    assert_eq!(markets[1].settled_outcome, Some(Outcome::Yes));
    assert_eq!(markets[2].settled_outcome, Some(Outcome::No));
    assert!(markets[0].close_time_ms.is_some());

    let ob = parse_orderbook_response(
        "KXFED-26DEC-T425",
        include_str!("fixtures/kalshi_orderbook.json"),
        1_700_000_000_000,
    )
    .unwrap();
    assert_eq!(ob.venue, Venue::Kalshi);
    assert_eq!(ob.outcome, Outcome::Yes);
    assert!((ob.best_bid().unwrap().price.value() - 0.44).abs() < 1e-12);
    // Highest NO bid is 54c -> lowest YES ask is 46c
    assert!((ob.best_ask().unwrap().price.value() - 0.46).abs() < 1e-12);
    assert_eq!(ob.best_ask().unwrap().size, 110.0);

    let sparse = parse_orderbook_response(
        "KXSPARSE",
        include_str!("fixtures/kalshi_orderbook_sparse.json"),
        1_700_000_000_001,
    )
    .unwrap();
    assert_eq!(sparse.bids.len(), 1);
    assert!(sparse.asks.is_empty());

    let trades = parse_trades_response(include_str!("fixtures/kalshi_trades.json")).unwrap();
    assert_eq!(trades.len(), 2);
    assert!((trades[0].price.value() - 0.46).abs() < 1e-12);
    assert_eq!(trades[0].taker_side, Some(OrderSide::Buy));
    assert_eq!(trades[1].taker_side, Some(OrderSide::Sell));
    assert!(trades[0].timestamp_ms > 0);

    let candles = parse_candlesticks_response(
        "KXFED-26DEC-T425",
        include_str!("fixtures/kalshi_candlesticks.json"),
    )
    .unwrap();
    assert_eq!(candles.len(), 2);
    assert_eq!(candles[0].timestamp_ms, 1_765_807_200_000);
    assert!((candles[0].yes_bid_close.unwrap().value() - 0.43).abs() < 1e-12);
    assert!((candles[0].yes_ask_close.unwrap().value() - 0.46).abs() < 1e-12);
    assert!((candles[1].volume - 410.0).abs() < 1e-12);

    assert!(matches!(
        parse_markets_response("not json"),
        Err(FeedError::Json(_))
    ));
}

#[test]
fn parses_polymarket_gamma_clob_sparse_history_and_ws_events() {
    let markets =
        parse_gamma_markets(include_str!("fixtures/polymarket_gamma_markets.json")).unwrap();
    assert_eq!(markets.len(), 3);
    assert_eq!(markets[0].yes_token_id.as_deref(), Some("100001"));
    assert_eq!(markets[0].no_token_id.as_deref(), Some("100002"));
    assert_eq!(markets[0].status, "active");
    assert_eq!(markets[0].settled_outcome, None);
    assert_eq!(markets[1].settled_outcome, Some(Outcome::Yes));
    assert_eq!(markets[2].settled_outcome, Some(Outcome::No));

    let ob = parse_clob_orderbook(
        "512345",
        Outcome::Yes,
        include_str!("fixtures/polymarket_clob_book.json"),
    )
    .unwrap();
    assert_eq!(ob.timestamp_ms, 1_765_808_525_000);
    assert_eq!(ob.bids.len(), 2);
    assert!((ob.best_bid().unwrap().price.value() - 0.45).abs() < 1e-12);
    assert!((ob.best_ask().unwrap().price.value() - 0.48).abs() < 1e-12);

    let sparse = parse_clob_orderbook(
        "512345",
        Outcome::No,
        include_str!("fixtures/polymarket_clob_book_sparse.json"),
    )
    .unwrap();
    assert_eq!(sparse.timestamp_ms, 1_765_808_525_123);
    assert_eq!(sparse.bids.len(), 1);
    assert!(sparse.asks.is_empty());

    let hist = parse_clob_price_history(
        "512345",
        include_str!("fixtures/polymarket_prices_history.json"),
    )
    .unwrap();
    assert_eq!(hist.len(), 3);
    assert!((hist[2].last_price.unwrap().value() - 0.48).abs() < 1e-12);

    let sub = build_clob_ws_subscribe_payload(&["100001".to_string()]);
    assert!(sub.contains("\"type\":\"market\""));
    assert!(sub.contains("100001"));

    let mut token_map = HashMap::new();
    token_map.insert("100001".to_string(), ("512345".to_string(), Outcome::Yes));
    assert!(parse_clob_ws_message("PONG", &token_map)
        .unwrap()
        .is_empty());
    assert!(parse_clob_ws_message("   ", &token_map).unwrap().is_empty());

    let events = parse_clob_ws_message(
        include_str!("fixtures/polymarket_ws_events.json"),
        &token_map,
    )
    .unwrap();
    assert_eq!(events.len(), 2);
    assert!(matches!(events[0], FeedEvent::OrderBookSnapshot(_)));
    match &events[1] {
        FeedEvent::TradeTick(t) => {
            assert_eq!(t.taker_side, Some(OrderSide::Buy));
            assert!((t.price.value() - 0.46).abs() < 1e-12);
            assert!((t.size - 15.0).abs() < 1e-12);
        }
        other => panic!("expected TradeTick, got {other:?}"),
    }
}

#[test]
fn parses_current_fixed_point_and_data_api_v2_fixtures() {
    let candles = parse_candlesticks_response(
        "KXFEDDECISION-26DEC-H25",
        include_str!("fixtures/kalshi_candlesticks_fp.json"),
    )
    .unwrap();
    assert_eq!(candles.len(), 2);
    assert_eq!(candles[0].yes_bid_close.unwrap().value(), 0.0);
    assert_eq!(candles[0].yes_ask_close.unwrap().value(), 0.02);
    assert_eq!(candles[0].volume, 0.0);

    let book = parse_orderbook_response("KX", include_str!("fixtures/kalshi_orderbook_fp.json"), 1)
        .unwrap();
    assert!(book.bids.is_empty() && book.asks.is_empty());
    let trades = parse_trades_response(include_str!("fixtures/kalshi_trades_fp.json")).unwrap();
    assert_eq!(trades.len(), 1);
    assert_eq!(trades[0].price.value(), 0.98);
    assert_eq!(trades[0].size, 98.0);

    let history = parse_clob_price_history(
        "559651",
        include_str!("fixtures/polymarket_prices_history_v2.json"),
    )
    .unwrap();
    assert_eq!(history.len(), 3);
    assert_eq!(history[0].timestamp_ms, 1_797_182_400_000);
    assert_eq!(history[2].last_price.unwrap().value(), 0.0025);
    assert!(matches!(
        parse_clob_price_history("x", r#"{"oops":[]}"#),
        Err(FeedError::SchemaDrift(_))
    ));
}

#[test]
fn staleness_guard_and_retry_backoff_work() {
    assert!(check_staleness(1_000, 1_500, 500, "KXTEST").is_ok());
    assert!(matches!(
        check_staleness(1_000, 1_501, 500, "KXTEST"),
        Err(FeedError::StaleData {
            age_ms: 501,
            max_age_ms: 500,
            ..
        })
    ));

    let policy = RetryPolicy {
        max_attempts: 4,
        base_delay_ms: 100,
        max_delay_ms: 1_500,
    };
    assert_eq!(
        policy.delay_for_attempt(0, None),
        Duration::from_millis(100)
    );
    assert_eq!(
        policy.delay_for_attempt(2, None),
        Duration::from_millis(400)
    );
    assert_eq!(
        policy.delay_for_attempt(10, None),
        Duration::from_millis(1_500)
    );
    assert_eq!(
        policy.delay_for_attempt(0, Some(1)),
        Duration::from_millis(1_000)
    );
    assert_eq!(
        policy.delay_for_attempt(0, Some(9)),
        Duration::from_millis(1_500)
    );
}

#[test]
fn pair_registry_maps_normal_and_inverted_outcomes() {
    let json = r#"[
      {
        "canonical_id": "fed_dec_2026",
        "description": "Fed rate > 4.25%",
        "kalshi_ticker": "KXFED-26DEC-T425",
        "polymarket_market_id": "512345",
        "polymarket_yes_token_id": "100001",
        "polymarket_no_token_id": "100002",
        "invert_polymarket_outcome": false
      },
      {
        "canonical_id": "cpi_inv",
        "description": "Inverted contract mapping",
        "kalshi_ticker": "KXCPI-INV",
        "polymarket_market_id": "999",
        "polymarket_yes_token_id": "999Y",
        "polymarket_no_token_id": "999N",
        "invert_polymarket_outcome": true
      }
    ]"#;
    let reg = PairRegistry::from_json_str(json).unwrap();
    let rebuilt = PairRegistry::from_pairs(reg.all().to_vec());
    assert_eq!(rebuilt.all().len(), 2);
    assert!(rebuilt.by_canonical("fed_dec_2026").is_some());
    assert!(rebuilt.by_kalshi_ticker("KXFED-26DEC-T425").is_some());
    assert!(rebuilt.by_polymarket_market("512345").is_some());

    let (_, normal_out) = rebuilt.by_polymarket_token("100001").unwrap();
    assert_eq!(normal_out, Outcome::Yes);
    let (inv_pair, inv_out) = rebuilt.by_polymarket_token("999Y").unwrap();
    assert_eq!(inv_pair.canonical_id, "cpi_inv");
    assert_eq!(inv_out, Outcome::No);
    assert!(rebuilt.by_polymarket_token("missing").is_none());

    assert_eq!(
        rebuilt
            .canonical_outcome(Venue::Kalshi, "KXFED-26DEC-T425", Outcome::Yes)
            .unwrap(),
        ("fed_dec_2026".to_string(), Outcome::Yes)
    );
    assert_eq!(
        rebuilt
            .canonical_outcome(Venue::Polymarket, "999", Outcome::Yes)
            .unwrap(),
        ("cpi_inv".to_string(), Outcome::No)
    );
    assert!(matches!(
        rebuilt.canonical_outcome(Venue::Kalshi, "UNKNOWN", Outcome::Yes),
        Err(FeedError::PairNotFound(_))
    ));
}
