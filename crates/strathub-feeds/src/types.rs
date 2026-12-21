use crate::error::FeedError;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use strathub_core::{OrderBook, OrderSide, Outcome, Price, SettlementEvent, Venue};

/// Normalized market discovery and resolution metadata across venues.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarketMetadata {
    pub venue: Venue,
    pub market_id: String,
    pub title: String,
    /// Parent event title, when the venue exposes it (for example a sports matchup).
    #[serde(default)]
    pub event_title: Option<String>,
    /// Specific outcome proposition in a grouped multi-market event, when available.
    #[serde(default)]
    pub group_item_title: Option<String>,
    /// Venue settlement description, retained so adapters can reject mismatched rules.
    #[serde(default)]
    pub description: Option<String>,
    pub status: String,
    pub yes_token_id: Option<String>,
    pub no_token_id: Option<String>,
    /// Labels corresponding to `yes_token_id` and `no_token_id` for multi-outcome markets.
    #[serde(default)]
    pub outcome_labels: Vec<String>,
    #[serde(default)]
    pub game_start_ms: Option<i64>,
    pub close_time_ms: Option<i64>,
    pub settled_outcome: Option<Outcome>,
}

/// Normalized public trade print emitted by venue REST or WebSocket feeds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TradeTick {
    pub venue: Venue,
    pub market_id: String,
    pub outcome: Outcome,
    pub price: Price,
    pub size: f64,
    pub taker_side: Option<OrderSide>,
    pub timestamp_ms: i64,
}

/// Normalized historical price/candlestick bar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandlePoint {
    pub venue: Venue,
    pub market_id: String,
    pub timestamp_ms: i64,
    pub yes_bid_close: Option<Price>,
    pub yes_ask_close: Option<Price>,
    pub last_price: Option<Price>,
    pub volume: f64,
}

/// Unified event stream emitted by live and replay prediction-market feeds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FeedEvent {
    OrderBookSnapshot(OrderBook),
    TradeTick(TradeTick),
    Settlement(SettlementEvent),
}

/// Unified async prediction-market feed interface.
#[async_trait]
pub trait MarketFeed: Send {
    /// Human-readable identifier for this feed instance.
    fn name(&self) -> &str;

    /// Awaits the next normalized event, returning `Ok(None)` when the stream ends cleanly.
    async fn next_event(&mut self) -> Result<Option<FeedEvent>, FeedError>;
}

/// Rejects market snapshots whose timestamp lags `now_ms` by more than `max_age_ms`.
pub fn check_staleness(
    timestamp_ms: i64,
    now_ms: i64,
    max_age_ms: i64,
    market_id: &str,
) -> Result<(), FeedError> {
    let age_ms = now_ms.saturating_sub(timestamp_ms);
    if age_ms > max_age_ms {
        return Err(FeedError::StaleData {
            market_id: market_id.to_string(),
            age_ms,
            max_age_ms,
        });
    }
    Ok(())
}
