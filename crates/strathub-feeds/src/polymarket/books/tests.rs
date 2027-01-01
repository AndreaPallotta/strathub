use super::*;
use serde_json::json;

fn tokens() -> Tokens {
    HashMap::from([
        ("A".into(), ("game".into(), Outcome::Yes)),
        ("B".into(), ("game".into(), Outcome::No)),
    ])
}

#[tokio::test]
async fn supervised_socket_pings_then_surfaces_a_lost_change_before_any_stale_book() {
    use crate::{MarketFeed, PolymarketWsFeed};
    use futures_util::{SinkExt, StreamExt};
    use std::time::Duration;
    use tokio::net::TcpListener;
    use tokio_tungstenite::{accept_async, tungstenite::Message};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (connection, _) = listener.accept().await.unwrap();
        let mut socket = accept_async(connection).await.unwrap();
        let _subscription = socket.next().await.unwrap().unwrap();
        let ping = socket.next().await.unwrap().unwrap();
        assert_eq!(ping.into_text().unwrap().as_str(), "PING");
        for message in [
            "PONG".to_owned(),
            snapshot("A").to_string(),
            batch(&[change("A", 1, "0.48", "10", "BUY")]),
            batch(&[change("A", 3, "0.50", "10", "BUY")]),
        ] {
            socket.send(Message::Text(message.into())).await.unwrap();
        }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut feed = PolymarketWsFeed::connect(&format!("ws://{address}"), tokens())
            .await
            .unwrap()
            .supervised(Some(Duration::ZERO));
        feed.heartbeat = tokio::time::Instant::now();
        let first = feed.next_event().await.unwrap().unwrap();
        assert_eq!(book(&first).best_bid().unwrap().size, 1.0);
        assert!(!feed.awaiting_pong);
        let next = feed.next_event().await.unwrap().unwrap();
        assert_eq!(book(&next).best_bid().unwrap().size, 10.0);
        assert!(matches!(
            feed.next_event().await,
            Err(FeedError::InvalidPayload(_))
        ));
        assert!(feed.books.0.is_empty());
        server.await.unwrap();
    })
    .await
    .unwrap();
}

fn snapshot(id: &str) -> Value {
    json!({"event_type":"book", "asset_id":id, "market":"condition",
        "timestamp":"1797609900000", "epoch":"first", "seq":0,
        "bids":[{"price":"0.4","size":"1"},{"price":"0.3","size":"2"}],
        "asks":[{"price":"0.6","size":"3"},{"price":"0.7","size":"4"}]})
}

fn change(id: &str, seq: u64, price: &str, size: &str, side: &str) -> Value {
    json!({"asset_id":id,"seq":seq,"epoch":"first","price":price,"size":size,"side":side})
}

fn batch(changes: &[Value]) -> String {
    json!({"event_type":"price_change","market":"condition","timestamp":1797609900001i64,
        "price_changes":changes})
    .to_string()
}

fn book(event: &FeedEvent) -> &OrderBook {
    let FeedEvent::OrderBookSnapshot(book) = event else {
        panic!("expected depth")
    };
    book
}

#[test]
fn mirrors_are_independent_and_each_batch_publishes_only_the_final_depth() {
    let mut books = StreamBooks::default();
    books
        .parse(
            &json!([snapshot("A"), snapshot("B")]).to_string(),
            &tokens(),
        )
        .unwrap();
    let changes = batch(&[
        change("A", 1, "0.4", "5", "BUY"),
        change("B", 1, "0.6", "5", "SELL"),
        change("A", 2, "0.6", "0", "SELL"),
        change("B", 2, "0.4", "0", "BUY"),
        change("unknown", 42, "0.3", "4", "SELL"),
    ]);
    let updates = books.parse(&changes, &tokens()).unwrap();
    assert_eq!(updates.len(), 2);
    let yes = book(&updates[0]);
    assert_eq!(yes.outcome, Outcome::Yes);
    assert_eq!(yes.timestamp_ms, 1797609900001);
    assert_eq!(yes.bids.len(), 2);
    assert_eq!(yes.best_bid().unwrap().size, 5.0);
    assert_eq!(yes.best_ask().unwrap().price.value(), 0.7);
    let no = book(&updates[1]);
    assert_eq!(no.outcome, Outcome::No);
    assert_eq!(no.best_ask().unwrap().size, 5.0);
    assert_eq!(no.best_bid().unwrap().price.value(), 0.3);
    assert!(books.parse(&changes, &tokens()).unwrap().is_empty());
    assert!(books
        .parse(&snapshot("A").to_string(), &tokens())
        .unwrap()
        .is_empty());
}

#[test]
fn rejects_bad_batches_and_requires_a_new_seed_after_losing_continuity() {
    let valid = change("A", 1, "0.49", "3", "BUY");
    let next = change("A", 2, "0.5", "4", "BUY");
    let mut new_epoch = next.clone();
    new_epoch["epoch"] = json!("another");
    let mut missing_cursor = next.clone();
    missing_cursor.as_object_mut().unwrap().remove("seq");
    missing_cursor.as_object_mut().unwrap().remove("epoch");
    let mut inconsistent = next;
    inconsistent["best_bid"] = json!("0.4");
    for problem in [
        new_epoch,
        missing_cursor,
        inconsistent,
        change("A", 3, "0.5", "3", "BUY"),
        change("A", 2, "0.7", "3", "BUY"),
        change("A", 2, "0.5", "-2", "SELL"),
        change("A", 2, "0.5", "NaN", "SELL"),
        change("A", 2, "0.5", "1", "MISSING"),
    ] {
        let mut books = StreamBooks::default();
        books.parse(&snapshot("A").to_string(), &tokens()).unwrap();
        assert!(books
            .parse(&batch(&[valid.clone(), problem]), &tokens())
            .is_err());
        let clean = batch(std::slice::from_ref(&valid));
        assert!(books.parse(&clean, &tokens()).unwrap().is_empty());
        books.parse(&snapshot("A").to_string(), &tokens()).unwrap();
        assert_eq!(books.parse(&clean, &tokens()).unwrap().len(), 1);
    }
}

#[test]
fn accepts_a_legacy_snapshot_then_anchors_sequence_at_the_first_numbered_change() {
    let mut books = StreamBooks::default();
    let mut seed = snapshot("A");
    let mut legacy = change("A", 1, "0.41", "2", "BUY");
    for item in [&mut seed, &mut legacy] {
        item.as_object_mut().unwrap().remove("seq");
        item.as_object_mut().unwrap().remove("epoch");
    }
    books.parse(&seed.to_string(), &tokens()).unwrap();
    assert_eq!(books.parse(&batch(&[legacy]), &tokens()).unwrap().len(), 1);
    let next = batch(&[change("A", 99, "0.43", "4", "BUY")]);
    assert_eq!(books.parse(&next, &tokens()).unwrap().len(), 1);
    assert!(books.parse(&next, &tokens()).unwrap().is_empty());
}
