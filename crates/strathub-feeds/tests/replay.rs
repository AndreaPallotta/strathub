use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use strathub_core::{
    ExecutionSimulator, FeeSchedule, OrderBook, OrderIntent, OrderSide, Outcome, Price, PriceLevel,
    Venue,
};
use strathub_feeds::{
    candles_to_events, event_timestamp_ms, fetch_kalshi_history, fetch_polymarket_history,
    load_recorded_events, record_feed, CandlePoint, DatasetWriter, FeedEvent, KalshiClient,
    MarketFeed, PolymarketClient, RecordedEvent, ReplayFeed, RetryPolicy,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

static TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp_path(name: &str) -> PathBuf {
    let n = TMP_SEQ.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "strathub_replay_test_{}_{}_{name}",
        std::process::id(),
        n
    ))
}

fn sample_dataset_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/fixtures/fed_rate_2025_synthetic.ndjson")
}

#[tokio::test]
async fn replays_checked_in_sample_deterministically_and_settles_positions() {
    let path = sample_dataset_path();
    let mut feed = ReplayFeed::from_path(&path).unwrap();
    assert!(!feed.is_empty());
    assert_eq!(feed.len(), 19);
    assert_eq!(feed.remaining(), 19);
    assert!(feed.name().contains("fed_rate_2025_synthetic.ndjson"));

    let mut run1 = Vec::new();
    while let Some(evt) = feed.next_event().await.unwrap() {
        run1.push(evt);
    }
    assert_eq!(feed.remaining(), 0);
    assert_eq!(run1.len(), 19);

    // Rewind and verify bit-for-bit identical chronological replay.
    feed.reset();
    assert_eq!(feed.remaining(), 19);
    let mut run2 = Vec::new();
    while let Some(evt) = feed.next_event().await.unwrap() {
        run2.push(evt);
    }
    assert_eq!(run1, run2);

    // Verify monotonic timestamps and feed events into ExecutionSimulator through settlement.
    let mut prev_ts = i64::MIN;
    let mut sim = ExecutionSimulator::new(100.0, 100.0)
        .unwrap()
        .with_venue_fee(Venue::Kalshi, FeeSchedule::Zero);
    let mut bought = false;
    let mut settlements = 0usize;

    for evt in &run1 {
        let ts = event_timestamp_ms(evt);
        assert!(ts >= prev_ts);
        prev_ts = ts;
        match evt {
            FeedEvent::OrderBookSnapshot(book) => {
                if !bought && book.venue == Venue::Kalshi {
                    let intent = OrderIntent::new(
                        "demo",
                        Venue::Kalshi,
                        &book.market_id,
                        Outcome::Yes,
                        OrderSide::Buy,
                        10.0,
                        None,
                        "sample buy",
                    )
                    .unwrap();
                    sim.execute(&intent, book).unwrap().unwrap();
                    bought = true;
                }
                sim.update_mark(book);
            }
            FeedEvent::Settlement(ev) => {
                settlements += 1;
                sim.settle_market(ev).unwrap();
            }
            FeedEvent::TradeTick(_) => {}
        }
    }

    assert_eq!(settlements, 2);
    assert!(bought);
    assert!(sim.ledger().total_exposure_usd().abs() < 1e-9);
    // Bought 10 YES @ 0.45 ($4.50), settled to $1.00 ($10.00) -> +$5.50
    assert!((sim.ledger().strategy_realized_pnl_usd("demo") - 5.50).abs() < 1e-9);
}

#[tokio::test]
async fn dataset_writer_roundtrips_plain_and_gzip_with_monotonic_clamp() {
    let make_book = |ts: i64| {
        FeedEvent::OrderBookSnapshot(
            OrderBook::new(
                Venue::Kalshi,
                "KXTEST",
                Outcome::Yes,
                ts,
                vec![PriceLevel::new(Price::from_cents(45).unwrap(), 10.0).unwrap()],
                vec![PriceLevel::new(Price::from_cents(55).unwrap(), 10.0).unwrap()],
            )
            .unwrap(),
        )
    };

    for ext in ["ndjson", "ndjson.gz"] {
        let out = temp_path(&format!("roundtrip.{ext}"));
        let mut writer = DatasetWriter::create(&out).unwrap();
        let r1 = writer.write_event(make_book(2_000)).unwrap();
        // Out-of-order earlier timestamp gets clamped to maintain monotonic order.
        let r2 = writer.write_event(make_book(1_000)).unwrap();
        let r3 = writer.write_event(make_book(3_000)).unwrap();
        assert_eq!((r1.seq, r2.seq, r3.seq), (1, 2, 3));
        assert_eq!(r2.timestamp_ms, 2_000);
        assert_eq!(writer.events_written(), 3);
        assert_eq!(writer.finish().unwrap(), 3);

        let loaded = load_recorded_events(&out).unwrap();
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[1].timestamp_ms, 2_000);
        let _ = fs::remove_file(&out);
    }

    // record_feed honors max_events and ReplayFeed::from_events sorts out-of-order inputs.
    let e_late = RecordedEvent {
        seq: 2,
        timestamp_ms: 5_000,
        event: make_book(5_000),
    };
    let e_early = RecordedEvent {
        seq: 1,
        timestamp_ms: 1_000,
        event: make_book(1_000),
    };
    let mut mem = ReplayFeed::from_events("mem", vec![e_late, e_early]);
    assert_eq!(event_timestamp_ms(&mem.events()[0].event), 1_000);
    let rec_out = temp_path("bounded.ndjson.gz");
    let count = record_feed(&mut mem, &rec_out, Some(1)).await.unwrap();
    assert_eq!(count, 1);
    let loaded = load_recorded_events(&rec_out).unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].timestamp_ms, 1_000);
    let _ = fs::remove_file(&rec_out);
}

#[tokio::test]
async fn fetch_history_helpers_write_replayable_gzip_with_settlement() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let body = if path.contains("/candlesticks") {
                    include_str!("fixtures/kalshi_candlesticks.json")
                } else {
                    include_str!("fixtures/polymarket_prices_history.json")
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    let base = format!("http://{addr}");
    let retry = RetryPolicy {
        max_attempts: 1,
        base_delay_ms: 1,
        max_delay_ms: 1,
    };

    let k_out = temp_path("kalshi_hist.ndjson.gz");
    let k_client = KalshiClient::with_base_url(&base, retry).unwrap();
    let k_count = fetch_kalshi_history(
        &k_client,
        "KXFED",
        "KXFED-26DEC",
        1,
        2,
        60,
        Some(Outcome::Yes),
        &k_out,
    )
    .await
    .unwrap();
    assert_eq!(k_count, 3); // 2 candles + 1 settlement
    let k_events = load_recorded_events(&k_out).unwrap();
    match &k_events[0].event {
        FeedEvent::OrderBookSnapshot(b) => {
            assert!((b.best_bid().unwrap().price.value() - 0.43).abs() < 1e-12);
            assert!((b.best_ask().unwrap().price.value() - 0.46).abs() < 1e-12);
        }
        other => panic!("expected OrderBookSnapshot, got {other:?}"),
    }
    assert!(matches!(
        k_events.last().unwrap().event,
        FeedEvent::Settlement(_)
    ));
    let _ = fs::remove_file(&k_out);

    let p_out = temp_path("poly_hist.ndjson.gz");
    let p_client = PolymarketClient::with_urls(&base, &base, retry)
        .unwrap()
        .with_data_api_url(&base);
    let p_count = fetch_polymarket_history(
        &p_client,
        "512345",
        "100001",
        "1d",
        Some(Outcome::No),
        &p_out,
    )
    .await
    .unwrap();
    assert_eq!(p_count, 4); // 3 history points + 1 settlement
    let p_events = load_recorded_events(&p_out).unwrap();
    match &p_events[0].event {
        FeedEvent::OrderBookSnapshot(b) => {
            assert!((b.best_bid().unwrap().price.value() - 0.43).abs() < 1e-12);
            assert!((b.best_ask().unwrap().price.value() - 0.45).abs() < 1e-12);
        }
        other => panic!("expected OrderBookSnapshot, got {other:?}"),
    }
    assert!(matches!(
        p_events.last().unwrap().event,
        FeedEvent::Settlement(_)
    ));
    let _ = fs::remove_file(&p_out);

    let paired_out = temp_path("paired_hist.ndjson.gz");
    let paired_count = strathub_feeds::fetch_paired_history(
        &k_client,
        &p_client,
        "KXFED",
        "KXFED-26DEC",
        "512345",
        "100001",
        1,
        2,
        60,
        "1d",
        Outcome::Yes,
        Outcome::No,
        &paired_out,
    )
    .await
    .unwrap();
    let paired_events = load_recorded_events(&paired_out).unwrap();
    assert_eq!(paired_count, paired_events.len() as u64);
    assert!(paired_events
        .windows(2)
        .all(|w| w[0].seq < w[1].seq && w[0].timestamp_ms <= w[1].timestamp_ms));
    assert!(matches!(
        paired_events[paired_events.len() - 2].event,
        FeedEvent::Settlement(_)
    ));
    assert!(matches!(
        paired_events.last().unwrap().event,
        FeedEvent::Settlement(_)
    ));
    let _ = fs::remove_file(&paired_out);

    // Direct check of candles_to_events skipping empty points.
    let empty_candle = CandlePoint {
        venue: Venue::Kalshi,
        market_id: "EMPTY".to_string(),
        timestamp_ms: 1_000,
        yes_bid_close: None,
        yes_ask_close: None,
        last_price: None,
        volume: 0.0,
    };
    assert!(candles_to_events(&[empty_candle], None, 0.01)
        .unwrap()
        .is_empty());
}
