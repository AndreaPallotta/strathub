//! Public prediction-market feed adapters, recorder, and replay store for StratHub v3.

pub mod college;
pub mod error;
pub mod game_state;
pub mod kalshi;
pub mod kalshi_demo;
pub mod ncaa_soccer;
pub mod nfl_discovery;
pub mod paired;
pub mod pairs;
pub mod polymarket;
pub mod recorder;
pub mod replay;
pub mod retry;
pub mod sportsbook;
pub mod types;

pub use error::FeedError;
pub use game_state::{EspnScoreboard, GameState, GameStateProvider, GameStatus, Sport};
pub use kalshi::{
    parse_candlesticks_response, parse_markets_response, parse_orderbook_response,
    parse_trades_response, KalshiClient, KalshiPollingFeed, KALSHI_DEFAULT_BASE_URL,
};
pub use nfl_discovery::{
    pair_nfl_markets, pair_sports_markets, NflMarketPair, OutcomeSemantics, SettlementSemantics,
    SportsMarketPair,
};
pub use paired::PairedMarketFeed;
pub use pairs::{MarketPair, PairRegistry};
pub use polymarket::{
    build_clob_ws_subscribe_payload, parse_clob_orderbook, parse_clob_price_history,
    parse_clob_ws_message, parse_gamma_markets, PolymarketClient, PolymarketWsFeed,
    POLYMARKET_CLOB_URL, POLYMARKET_DATA_API_URL, POLYMARKET_GAMMA_URL, POLYMARKET_WS_URL,
};
pub use recorder::{
    candles_to_events, event_timestamp_ms, fetch_kalshi_history, fetch_paired_history,
    fetch_polymarket_history, fetch_polymarket_history_range, record_feed, DatasetWriter,
    RecordedEvent,
};
pub use replay::{load_recorded_events, to_backtest_events, ReplayFeed};
pub use retry::{get_text_with_retry, RetryPolicy};
pub use types::{check_staleness, CandlePoint, FeedEvent, MarketFeed, MarketMetadata, TradeTick};

use strathub_core::CrateInfo;

/// Prediction-market venues supported by StratHub v3 feeds.
pub const SUPPORTED_VENUES: [&str; 2] = ["kalshi", "polymarket"];

/// Returns metadata for `strathub-feeds`.
pub fn crate_info() -> CrateInfo {
    CrateInfo {
        name: env!("CARGO_PKG_NAME"),
        version: strathub_core::VERSION,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_info_matches_core_version() {
        let info = crate_info();
        assert_eq!(info.name, "strathub-feeds");
        assert_eq!(info.version, strathub_core::VERSION);
    }

    #[test]
    fn supported_venues_include_kalshi_and_polymarket() {
        assert!(SUPPORTED_VENUES.contains(&"kalshi"));
        assert!(SUPPORTED_VENUES.contains(&"polymarket"));
    }
}
