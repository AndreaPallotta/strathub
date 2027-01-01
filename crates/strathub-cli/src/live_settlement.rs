use crate::shadow_inputs::{FeedInput, FeedMessage};
use std::collections::{BTreeSet, HashMap};
use std::time::Duration;
use strathub_core::{Outcome, SettlementEvent, Venue};
use strathub_engine::EngineHandle;
use strathub_feeds::{FeedEvent, KalshiClient, PolymarketClient};
use tokio::sync::mpsc;

pub(crate) async fn poll(
    engine: EngineHandle,
    tokens: HashMap<String, (String, Outcome)>,
    sender: mpsc::Sender<FeedMessage>,
) {
    let (Ok(kalshi), Ok(polymarket)) = (KalshiClient::new(), PolymarketClient::new()) else {
        eprintln!("Could not initialize public settlement polling");
        return;
    };
    let mut timer = tokio::time::interval(Duration::from_secs(60));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut published = BTreeSet::new();
    let mut unavailable = BTreeSet::new();
    loop {
        timer.tick().await;
        let open_markets: BTreeSet<_> = engine
            .snapshot()
            .positions
            .into_iter()
            .filter(|position| position.quantity > 1e-9)
            .map(|position| (position.key.venue, position.key.market_id))
            .collect();
        for key in open_markets {
            if published.contains(&key) {
                continue;
            }
            let (venue, market_id) = &key;
            let result = match venue {
                Venue::Kalshi => kalshi.fetch_final_outcome(market_id).await,
                Venue::Polymarket => {
                    let token_for = |outcome| {
                        tokens.iter().find_map(|(token, (market, side))| {
                            (market == market_id && *side == outcome).then_some(token)
                        })
                    };
                    let (Some(yes), Some(no)) = (token_for(Outcome::Yes), token_for(Outcome::No))
                    else {
                        continue;
                    };
                    polymarket.fetch_final_outcome(market_id, yes, no).await
                }
            };
            match result {
                Ok(outcome) => {
                    unavailable.remove(&key);
                    if let Some(winning_outcome) = outcome {
                        let now = chrono::Utc::now().timestamp_millis();
                        let event = FeedEvent::Settlement(SettlementEvent {
                            venue: *venue,
                            market_id: market_id.clone(),
                            winning_outcome,
                            timestamp_ms: now,
                        });
                        if sender.send((now, FeedInput::Market(event))).await.is_err() {
                            return;
                        }
                        published.insert(key);
                    }
                }
                Err(_) if unavailable.insert(key.clone()) => {
                    eprintln!("Settlement data unavailable for {venue:?} {market_id}. Will retry.");
                }
                Err(_) => {}
            }
        }
    }
}
