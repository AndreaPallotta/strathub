use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use strathub_core::Outcome;
use strathub_feeds::{
    FeedError, FeedEvent, KalshiClient, KalshiPollingFeed, MarketFeed, PolymarketClient,
    PolymarketWsFeed, RetryPolicy,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;

async fn spawn_http_mock(
    handler: impl Fn(String, usize) -> (&'static str, &'static str, &'static str)
        + Send
        + Sync
        + 'static,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let h = Arc::clone(&handler);
            let hits = Arc::clone(&hits);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let idx = hits.fetch_add(1, Ordering::SeqCst);
                let (status, extra_headers, body) = h(path, idx);
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    format!("http://{addr}")
}

#[tokio::test]
async fn kalshi_client_and_polling_feed_roundtrip_against_loopback() {
    let base = spawn_http_mock(|path, _| {
        if path.starts_with("/markets/KXFED/orderbook") {
            ("200 OK", "", include_str!("fixtures/kalshi_orderbook.json"))
        } else if path.starts_with("/markets/trades") {
            ("200 OK", "", include_str!("fixtures/kalshi_trades.json"))
        } else if path.starts_with("/markets?") {
            ("200 OK", "", include_str!("fixtures/kalshi_markets.json"))
        } else if path.contains("/candlesticks") {
            (
                "200 OK",
                "",
                include_str!("fixtures/kalshi_candlesticks.json"),
            )
        } else {
            ("404 Not Found", "", r#"{"error":"missing"}"#)
        }
    })
    .await;

    let fast_retry = RetryPolicy {
        max_attempts: 2,
        base_delay_ms: 1,
        max_delay_ms: 5,
    };
    let client = KalshiClient::with_base_url(&base, fast_retry).unwrap();

    assert_eq!(
        client.list_markets(Some("open"), 10).await.unwrap().len(),
        3
    );
    assert_eq!(client.fetch_trades("KXFED", 5).await.unwrap().len(), 2);
    assert_eq!(
        client
            .fetch_candlesticks("KXFED", "KXFED", 1, 2, 60)
            .await
            .unwrap()
            .len(),
        2
    );
    let err = client.fetch_orderbook("MISSING", 1).await.unwrap_err();
    assert!(matches!(err, FeedError::HttpStatus { status: 404, .. }));

    let mut feed = KalshiPollingFeed::new(
        client,
        vec!["KXFED".to_string()],
        Duration::from_millis(0),
        Some(1),
    );
    assert_eq!(feed.name(), "kalshi_polling");
    assert!(matches!(
        feed.next_event().await.unwrap(),
        Some(FeedEvent::OrderBookSnapshot(_))
    ));
    assert!(feed.next_event().await.unwrap().is_none());
}

#[tokio::test]
async fn retry_handles_429_recovery_and_exhaustion() {
    let recover_url = spawn_http_mock(|_, idx| {
        if idx == 0 {
            ("429 Too Many Requests", "Retry-After: 0\r\n", "")
        } else {
            ("200 OK", "", include_str!("fixtures/kalshi_markets.json"))
        }
    })
    .await;
    let fast_retry = RetryPolicy {
        max_attempts: 2,
        base_delay_ms: 1,
        max_delay_ms: 5,
    };
    let recovering = KalshiClient::with_base_url(&recover_url, fast_retry).unwrap();
    assert_eq!(recovering.list_markets(None, 5).await.unwrap().len(), 3);

    let always_429 =
        spawn_http_mock(|_, _| ("429 Too Many Requests", "Retry-After: 0\r\n", "")).await;
    let exhausted = KalshiClient::with_base_url(&always_429, fast_retry).unwrap();
    assert!(matches!(
        exhausted.list_markets(None, 5).await,
        Err(FeedError::RateLimited { .. })
    ));
}

#[tokio::test]
async fn polymarket_rest_and_ws_feed_roundtrip_against_loopback() {
    let base = spawn_http_mock(|path, _| {
        if path.starts_with("/markets") {
            (
                "200 OK",
                "",
                include_str!("fixtures/polymarket_gamma_markets.json"),
            )
        } else if path.starts_with("/book") {
            (
                "200 OK",
                "",
                include_str!("fixtures/polymarket_clob_book.json"),
            )
        } else if path.starts_with("/v2/prices-history") {
            (
                "200 OK",
                "",
                include_str!("fixtures/polymarket_prices_history_v2.json"),
            )
        } else {
            ("404 Not Found", "", "")
        }
    })
    .await;
    let fast_retry = RetryPolicy {
        max_attempts: 2,
        base_delay_ms: 1,
        max_delay_ms: 5,
    };
    let client = PolymarketClient::with_urls(&base, &base, fast_retry)
        .unwrap()
        .with_data_api_url(&base);
    assert_eq!(
        client
            .list_gamma_markets(Some(true), 5)
            .await
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        client
            .fetch_orderbook("512345", "100001", Outcome::Yes)
            .await
            .unwrap()
            .bids
            .len(),
        2
    );
    assert_eq!(
        client
            .fetch_price_history("512345", "100001", "1d")
            .await
            .unwrap()
            .len(),
        3
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        // Keep the listener alive so the feed can reconnect after the first close.
        for _ in 0..2 {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let sub_msg = ws.next().await.unwrap().unwrap().into_text().unwrap();
            let subscription: serde_json::Value = serde_json::from_str(&sub_msg).unwrap();
            assert_eq!(subscription["type"], "market");
            assert_eq!(subscription["assets_ids"], serde_json::json!(["100001"]));
            ws.send(Message::Text("PONG".into())).await.unwrap();
            ws.send(Message::Text(
                include_str!("fixtures/polymarket_ws_events.json").into(),
            ))
            .await
            .unwrap();
            ws.send(Message::Close(None)).await.unwrap();
        }
    });

    tokio::time::timeout(Duration::from_secs(10), async {
        let mut token_map = HashMap::new();
        token_map.insert("100001".to_string(), ("512345".to_string(), Outcome::Yes));
        let mut feed = PolymarketWsFeed::connect(&format!("ws://{ws_addr}"), token_map)
            .await
            .unwrap();
        assert_eq!(feed.name(), "polymarket_ws");
        for _ in 0..2 {
            assert!(matches!(
                feed.next_event().await.unwrap(),
                Some(FeedEvent::OrderBookSnapshot(_))
            ));
            assert!(matches!(
                feed.next_event().await.unwrap(),
                Some(FeedEvent::TradeTick(_))
            ));
        }
        server.await.unwrap();
    })
    .await
    .expect("feed should subscribe, receive events, reconnect, and receive new events");
}
