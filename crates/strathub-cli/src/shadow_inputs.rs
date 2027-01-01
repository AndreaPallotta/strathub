use crate::{live_settlement, poll_sports_scores, poll_sportsbook, BundleEvent, Markets};
use std::{collections::HashMap, time::Duration};
use strathub_core::Outcome;
use strathub_engine::EngineHandle;
use strathub_feeds::{
    game_state::Sport, sportsbook::SportsbookClient, FeedEvent, KalshiClient, KalshiPollingFeed,
    MarketFeed, PolymarketWsFeed, SportsMarketPair, POLYMARKET_WS_URL,
};
use tokio::{sync::mpsc, task::JoinSet};

pub(crate) enum FeedInput {
    Market(FeedEvent),
    PolymarketReset,
}

pub(crate) type FeedMessage = (i64, FeedInput);

pub(crate) struct ShadowInputs {
    pub feed: mpsc::Receiver<FeedMessage>,
    pub context: mpsc::Receiver<BundleEvent>,
    _tasks: JoinSet<()>,
}

impl ShadowInputs {
    pub fn start(
        manifest: &crate::shadow_bundle::Manifest,
        active: Vec<SportsMarketPair>,
        engine: EngineHandle,
        sportsbook: Option<&SportsbookClient>,
    ) -> Result<Self, String> {
        let sample = manifest
            .polymarket_depth_sample_ms
            .map(Duration::from_millis);
        if sample.is_some_and(|value| value > Duration::from_secs(1)) {
            return Err("Polymarket depth sampling must be between 0 and 1000 ms".into());
        }
        let (feed_tx, feed) = mpsc::channel(4);
        let (ctx_tx, context) = mpsc::channel(16);
        let mut tasks = JoinSet::new();
        let (tickers, tokens): (Vec<_>, HashMap<_, _>) = match &manifest.markets {
            Markets::Manual {
                kalshi,
                polymarket,
                yes_token,
                no_token,
            } => (
                vec![kalshi.clone()],
                HashMap::from([
                    (yes_token.clone(), (polymarket.clone(), Outcome::Yes)),
                    (no_token.clone(), (polymarket.clone(), Outcome::No)),
                ]),
            ),
            _ => (
                active
                    .iter()
                    .map(|pair| pair.kalshi_market_id.clone())
                    .collect(),
                active
                    .iter()
                    .filter_map(|pair| pair.polymarket.as_ref())
                    .flat_map(|pair| {
                        [
                            (
                                pair.polymarket_yes_token_id.clone(),
                                (pair.polymarket_market_id.clone(), Outcome::Yes),
                            ),
                            (
                                pair.polymarket_no_token_id.clone(),
                                (pair.polymarket_market_id.clone(), Outcome::No),
                            ),
                        ]
                    })
                    .collect(),
            ),
        };
        if !tickers.is_empty() {
            let kalshi = KalshiClient::new().map_err(|error| error.to_string())?;
            let kalshi = KalshiPollingFeed::new(
                kalshi,
                tickers,
                Duration::from_millis(manifest.kalshi_poll_interval_ms),
                None,
            );
            let kalshi_events = feed_tx.clone();
            let kalshi_context = ctx_tx.clone();
            tasks.spawn(async move {
                pump(kalshi, kalshi_events, Some(kalshi_context)).await;
            });
            tasks.spawn(live_settlement::poll(
                engine,
                tokens.clone(),
                feed_tx.clone(),
            ));
            if !tokens.is_empty() {
                let poly_context = ctx_tx.clone();
                tasks.spawn(async move {
                    let mut lost = false;
                    loop {
                        match tokio::time::timeout(
                            Duration::from_secs(10),
                            PolymarketWsFeed::connect(POLYMARKET_WS_URL, tokens.clone()),
                        )
                        .await
                        {
                            Ok(Ok(feed)) => {
                                if !pump(feed.supervised(sample), feed_tx.clone(), None).await {
                                    break;
                                }
                                lost = false;
                            }
                            _ => {
                                if !lost
                                    && poly_context
                                        .send(BundleEvent::Gap {
                                            source: "polymarket_connect".into(),
                                        })
                                        .await
                                        .is_err()
                                {
                                    break;
                                }
                                lost = true;
                            }
                        }
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                });
            }
        }
        if !active.is_empty() {
            if let Some(client) = sportsbook {
                let nfl_games = active
                    .iter()
                    .filter(|pair| pair.sport == Sport::Nfl)
                    .cloned()
                    .collect();
                tasks.spawn(poll_sportsbook(client.clone(), nfl_games, ctx_tx.clone()));
            }
            tasks.spawn(poll_sports_scores(ctx_tx, active));
        }
        Ok(Self {
            feed,
            context,
            _tasks: tasks,
        })
    }
}

/// Returns true if a caller should reconnect the source.
async fn pump(
    mut feed: impl MarketFeed,
    sender: mpsc::Sender<FeedMessage>,
    retry_in_place: Option<mpsc::Sender<BundleEvent>>,
) -> bool {
    let mut unavailable = false;
    loop {
        match feed.next_event().await {
            Ok(Some(event)) => {
                unavailable = false;
                if sender
                    .send((
                        chrono::Utc::now().timestamp_millis(),
                        FeedInput::Market(event),
                    ))
                    .await
                    .is_err()
                {
                    return false;
                }
            }
            Ok(None) => return true,
            Err(_) => {
                let Some(context) = &retry_in_place else {
                    // The reset must follow all earlier book events in this same
                    // FIFO. A separate context channel can overtake queued data.
                    return sender
                        .send((
                            chrono::Utc::now().timestamp_millis(),
                            FeedInput::PolymarketReset,
                        ))
                        .await
                        .is_ok();
                };
                if !unavailable
                    && context
                        .send(BundleEvent::Gap {
                            source: feed.name().into(),
                        })
                        .await
                        .is_err()
                {
                    return false;
                }
                unavailable = true;
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    }
}
