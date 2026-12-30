use strathub_core::Venue;

/// Errors produced by market-data feed clients, parsers, and pair mappings.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum FeedError {
    #[error("HTTP transport error: {0}")]
    Http(String),

    #[error("Kalshi demo order submission lost its connection or timed out")]
    DemoSubmissionTransport,

    #[error("sportsbook usage credits exhausted")]
    SportsbookQuotaExhausted,

    #[error("WebSocket error: {0}")]
    WebSocket(String),

    #[error("JSON parse error: {0}")]
    Json(String),

    #[error(transparent)]
    Core(#[from] strathub_core::CoreError),

    #[error("rate limited by {venue:?}; retry after {retry_after_ms}ms")]
    RateLimited { venue: Venue, retry_after_ms: u64 },

    #[error("unexpected HTTP status {status} from {venue:?}: {body}")]
    HttpStatus {
        venue: Venue,
        status: u16,
        body: String,
    },

    #[error("stale market data for {market_id}: age {age_ms}ms exceeds max {max_age_ms}ms")]
    StaleData {
        market_id: String,
        age_ms: i64,
        max_age_ms: i64,
    },

    #[error("invalid market payload: {0}")]
    InvalidPayload(String),

    #[error("market data schema drift: {0}")]
    SchemaDrift(String),

    #[error("pair mapping not found for '{0}'")]
    PairNotFound(String),

    #[error("I/O error: {0}")]
    Io(String),
}
