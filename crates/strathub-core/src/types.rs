use crate::error::CoreError;
use serde::{Deserialize, Serialize};

/// Supported prediction-market venues.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Venue {
    Kalshi,
    Polymarket,
}

impl Venue {
    /// Returns the lowercase canonical venue identifier.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Kalshi => "kalshi",
            Self::Polymarket => "polymarket",
        }
    }
}

/// Binary contract outcome side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Yes,
    No,
}

impl Outcome {
    /// Returns the opposing binary outcome.
    pub fn complement(self) -> Self {
        match self {
            Self::Yes => Self::No,
            Self::No => Self::Yes,
        }
    }

    /// Returns `$1.00` when this outcome matches `winning`, otherwise `$0.00`.
    pub fn settlement_price(self, winning: Outcome) -> Price {
        if self == winning {
            Price::ONE
        } else {
            Price::ZERO
        }
    }
}

/// Order direction on a binary outcome contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderSide {
    Buy,
    Sell,
}

/// Validated binary prediction-market contract price in `[$0.00, $1.00]`.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct Price(f64);

impl Price {
    pub const ZERO: Self = Self(0.0);
    pub const ONE: Self = Self(1.0);

    /// Validates that `value` is finite and lies in `[0.0, 1.0]`.
    pub fn new(value: f64) -> Result<Self, CoreError> {
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Err(CoreError::InvalidPrice(value));
        }
        Ok(Self(value))
    }

    /// Creates a price from integer cents (`0..=100`).
    pub fn from_cents(cents: u8) -> Result<Self, CoreError> {
        if cents > 100 {
            return Err(CoreError::InvalidPrice(f64::from(cents) / 100.0));
        }
        Ok(Self(f64::from(cents) / 100.0))
    }

    /// Returns the raw dollar price in `[0.0, 1.0]`.
    pub fn value(self) -> f64 {
        self.0
    }

    /// Returns the complementary binary price `1.0 - self`.
    pub fn complement(self) -> Self {
        Self((1.0 - self.0).clamp(0.0, 1.0))
    }
}

impl TryFrom<f64> for Price {
    type Error = CoreError;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<Price> for f64 {
    fn from(price: Price) -> Self {
        price.0
    }
}

/// Single price/size level inside an orderbook.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PriceLevel {
    pub price: Price,
    pub size: f64,
}

impl PriceLevel {
    /// Creates a validated price level with finite positive size.
    pub fn new(price: Price, size: f64) -> Result<Self, CoreError> {
        if !size.is_finite() || size <= 0.0 {
            return Err(CoreError::InvalidQuantity(size));
        }
        Ok(Self { price, size })
    }
}

/// Normalized snapshot of an orderbook for one venue, market, and outcome.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrderBook {
    pub venue: Venue,
    pub market_id: String,
    pub outcome: Outcome,
    pub timestamp_ms: i64,
    /// Bids sorted descending by price (best bid first).
    pub bids: Vec<PriceLevel>,
    /// Asks sorted ascending by price (best ask first).
    pub asks: Vec<PriceLevel>,
}

impl OrderBook {
    /// Builds a validated, sorted orderbook snapshot and rejects crossed books.
    pub fn new(
        venue: Venue,
        market_id: impl Into<String>,
        outcome: Outcome,
        timestamp_ms: i64,
        mut bids: Vec<PriceLevel>,
        mut asks: Vec<PriceLevel>,
    ) -> Result<Self, CoreError> {
        let market_id = market_id.into();
        for level in bids.iter().chain(asks.iter()) {
            if !level.size.is_finite() || level.size <= 0.0 {
                return Err(CoreError::InvalidQuantity(level.size));
            }
        }
        bids.sort_by(|a, b| b.price.value().total_cmp(&a.price.value()));
        asks.sort_by(|a, b| a.price.value().total_cmp(&b.price.value()));

        if let (Some(best_bid), Some(best_ask)) = (bids.first(), asks.first()) {
            if best_bid.price.value() > best_ask.price.value() + 1e-12 {
                return Err(CoreError::CrossedOrderBook {
                    market_id,
                    best_bid: best_bid.price.value(),
                    best_ask: best_ask.price.value(),
                });
            }
        }

        Ok(Self {
            venue,
            market_id,
            outcome,
            timestamp_ms,
            bids,
            asks,
        })
    }

    pub fn best_bid(&self) -> Option<&PriceLevel> {
        self.bids.first()
    }

    pub fn best_ask(&self) -> Option<&PriceLevel> {
        self.asks.first()
    }

    pub fn mid_price(&self) -> Option<Price> {
        let bid = self.best_bid()?.price.value();
        let ask = self.best_ask()?.price.value();
        Price::new((bid + ask) / 2.0).ok()
    }

    pub fn spread(&self) -> Option<f64> {
        let bid = self.best_bid()?.price.value();
        let ask = self.best_ask()?.price.value();
        Some((ask - bid).max(0.0))
    }

    /// Derives the implied orderbook for the complementary binary outcome.
    ///
    /// A bid at `p` for YES is equivalent to an ask at `1 - p` for NO, and vice versa.
    pub fn complement_book(&self) -> Self {
        let mut bids: Vec<PriceLevel> = self
            .asks
            .iter()
            .map(|l| PriceLevel {
                price: l.price.complement(),
                size: l.size,
            })
            .collect();
        let mut asks: Vec<PriceLevel> = self
            .bids
            .iter()
            .map(|l| PriceLevel {
                price: l.price.complement(),
                size: l.size,
            })
            .collect();
        bids.sort_by(|a, b| b.price.value().total_cmp(&a.price.value()));
        asks.sort_by(|a, b| a.price.value().total_cmp(&b.price.value()));
        Self {
            venue: self.venue,
            market_id: self.market_id.clone(),
            outcome: self.outcome.complement(),
            timestamp_ms: self.timestamp_ms,
            bids,
            asks,
        }
    }
}

/// Strategy order instruction submitted to the execution simulator or engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrderIntent {
    pub strategy_id: String,
    pub venue: Venue,
    pub market_id: String,
    pub outcome: Outcome,
    pub side: OrderSide,
    pub quantity: f64,
    pub limit_price: Option<Price>,
    pub reason: String,
}

impl OrderIntent {
    /// Creates a validated order intent with finite positive quantity.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        strategy_id: impl Into<String>,
        venue: Venue,
        market_id: impl Into<String>,
        outcome: Outcome,
        side: OrderSide,
        quantity: f64,
        limit_price: Option<Price>,
        reason: impl Into<String>,
    ) -> Result<Self, CoreError> {
        if !quantity.is_finite() || quantity <= 0.0 {
            return Err(CoreError::InvalidQuantity(quantity));
        }
        Ok(Self {
            strategy_id: strategy_id.into(),
            venue,
            market_id: market_id.into(),
            outcome,
            side,
            quantity,
            limit_price,
            reason: reason.into(),
        })
    }
}

/// Executed fill portion consumed at a single orderbook price level.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FillSlice {
    pub price: Price,
    pub quantity: f64,
}

/// Aggregated execution fill returned by the simulator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fill {
    pub strategy_id: String,
    pub venue: Venue,
    pub market_id: String,
    pub outcome: Outcome,
    pub side: OrderSide,
    pub requested_quantity: f64,
    pub filled_quantity: f64,
    pub vwap_price: Price,
    pub fee_usd: f64,
    pub slices: Vec<FillSlice>,
    pub timestamp_ms: i64,
}

impl Fill {
    /// Gross notional dollar value (`filled_quantity * vwap_price`).
    pub fn notional_usd(&self) -> f64 {
        self.filled_quantity * self.vwap_price.value()
    }

    /// Returns `true` when less than the requested quantity was filled.
    pub fn is_partial(&self) -> bool {
        self.filled_quantity + 1e-9 < self.requested_quantity
    }
}
