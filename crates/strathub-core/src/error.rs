use crate::types::{OrderSide, Outcome, Venue};

/// Errors produced by StratHub core validation, execution, and accounting operations.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum CoreError {
    #[error("invalid binary contract price {0}: must be finite and within [0.0, 1.0]")]
    InvalidPrice(f64),

    #[error("invalid quantity {0}: must be finite and greater than 0")]
    InvalidQuantity(f64),

    #[error("invalid budget {0}: must be finite and non-negative")]
    InvalidBudget(f64),

    #[error("invalid fee rate {0}: must be finite and non-negative")]
    InvalidFeeRate(f64),

    #[error("crossed orderbook for {market_id}: best bid {best_bid} > best ask {best_ask}")]
    CrossedOrderBook {
        market_id: String,
        best_bid: f64,
        best_ask: f64,
    },

    #[error("empty {side:?} liquidity for {market_id} ({outcome:?})")]
    EmptyOrderBook {
        market_id: String,
        outcome: Outcome,
        side: OrderSide,
    },

    #[error("orderbook mismatch: intent expects '{expected_market}', got '{actual_market}'")]
    OrderBookMismatch {
        expected_market: String,
        actual_market: String,
    },

    #[error("insufficient exposure budget: requested ${requested:.4}, available ${available:.4}")]
    InsufficientExposureBudget { requested: f64, available: f64 },

    #[error("insufficient cash: requested ${requested:.4}, available ${available:.4}")]
    InsufficientCash { requested: f64, available: f64 },

    #[error(
        "insufficient position for strategy '{strategy_id}' in {market_id} ({outcome:?}): requested {requested}, held {held}"
    )]
    InsufficientPosition {
        strategy_id: String,
        market_id: String,
        outcome: Outcome,
        requested: f64,
        held: f64,
    },

    #[error("market {market_id} on {venue:?} is already settled")]
    MarketAlreadySettled { venue: Venue, market_id: String },

    #[error("invalid strategy parameter '{name}' ({value}): {reason}")]
    InvalidParam {
        name: String,
        value: f64,
        reason: String,
    },

    #[error("I/O error: {0}")]
    Io(String),

    #[error("serialization error: {0}")]
    Serialization(String),
}
