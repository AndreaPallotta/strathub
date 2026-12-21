use crate::error::CoreError;
use crate::fees::{FeeSchedule, LiquidityRole};
use crate::ledger::{AccountLedger, PositionKey, SettlementEvent, SettlementRecord};
use crate::types::{Fill, FillSlice, OrderBook, OrderIntent, OrderSide, Price, Venue};
use std::collections::BTreeMap;

const EPS: f64 = 1e-9;

/// Deterministic orderbook-depth execution simulator for binary prediction markets.
#[derive(Debug, Clone)]
pub struct ExecutionSimulator {
    ledger: AccountLedger,
    fee_schedules: BTreeMap<Venue, FeeSchedule>,
}

impl ExecutionSimulator {
    /// Creates a simulator with default Kalshi and Polymarket fee schedules.
    pub fn new(initial_cash_usd: f64, max_exposure_usd: f64) -> Result<Self, CoreError> {
        let mut fee_schedules = BTreeMap::new();
        fee_schedules.insert(Venue::Kalshi, FeeSchedule::kalshi_default());
        fee_schedules.insert(Venue::Polymarket, FeeSchedule::polymarket_default());
        Ok(Self {
            ledger: AccountLedger::new(initial_cash_usd, max_exposure_usd)?,
            fee_schedules,
        })
    }

    /// Overrides the fee schedule for a venue.
    pub fn with_venue_fee(mut self, venue: Venue, schedule: FeeSchedule) -> Self {
        self.fee_schedules.insert(venue, schedule);
        self
    }

    /// Changes the fee schedule used for subsequent fills.
    pub fn set_venue_fee(&mut self, venue: Venue, schedule: FeeSchedule) {
        self.fee_schedules.insert(venue, schedule);
    }

    /// Returns the configured fee schedule for `venue`.
    pub fn fee_schedule(&self, venue: Venue) -> FeeSchedule {
        self.fee_schedules
            .get(&venue)
            .copied()
            .unwrap_or(FeeSchedule::Zero)
    }

    /// Read-only reference to the underlying account ledger.
    pub fn ledger(&self) -> &AccountLedger {
        &self.ledger
    }

    /// Updates mark-to-market price from the orderbook mid, falling back to best bid or ask.
    pub fn update_mark(&mut self, book: &OrderBook) {
        let mark = book
            .mid_price()
            .or_else(|| book.best_bid().map(|l| l.price))
            .or_else(|| book.best_ask().map(|l| l.price));
        if let Some(price) = mark {
            self.ledger
                .update_mark(book.venue, &book.market_id, book.outcome, price);
        }
    }

    /// Applies a previously recorded fill to this simulator's ledger for deterministic replay.
    pub fn apply_recorded_fill(&mut self, fill: &Fill) -> Result<(), CoreError> {
        self.ledger.apply_fill(fill)
    }

    /// Walks orderbook depth to simulate a taker fill and applies it atomically to the ledger.
    ///
    /// Returns `Ok(None)` when liquidity exists but none satisfies `intent.limit_price`.
    pub fn execute(
        &mut self,
        intent: &OrderIntent,
        book: &OrderBook,
    ) -> Result<Option<Fill>, CoreError> {
        if self
            .ledger
            .is_market_settled(intent.venue, &intent.market_id)
        {
            return Err(CoreError::MarketAlreadySettled {
                venue: intent.venue,
                market_id: intent.market_id.clone(),
            });
        }
        if intent.venue != book.venue
            || intent.market_id != book.market_id
            || intent.outcome != book.outcome
        {
            return Err(CoreError::OrderBookMismatch {
                expected_market: format!(
                    "{:?}:{}:{:?}",
                    intent.venue, intent.market_id, intent.outcome
                ),
                actual_market: format!("{:?}:{}:{:?}", book.venue, book.market_id, book.outcome),
            });
        }
        if !intent.quantity.is_finite() || intent.quantity <= 0.0 {
            return Err(CoreError::InvalidQuantity(intent.quantity));
        }

        if intent.side == OrderSide::Sell {
            let key = PositionKey::new(
                intent.strategy_id.clone(),
                intent.venue,
                intent.market_id.clone(),
                intent.outcome,
            );
            let held = self.ledger.position(&key).map_or(0.0, |p| p.quantity);
            if held + EPS < intent.quantity {
                return Err(CoreError::InsufficientPosition {
                    strategy_id: intent.strategy_id.clone(),
                    market_id: intent.market_id.clone(),
                    outcome: intent.outcome,
                    requested: intent.quantity,
                    held,
                });
            }
        }

        let levels = match intent.side {
            OrderSide::Buy => &book.asks,
            OrderSide::Sell => &book.bids,
        };
        if levels.is_empty() {
            return Err(CoreError::EmptyOrderBook {
                market_id: book.market_id.clone(),
                outcome: book.outcome,
                side: intent.side,
            });
        }

        let fee_schedule = self.fee_schedule(intent.venue);
        let mut remaining = intent.quantity;
        let mut slices = Vec::new();
        let mut total_notional = 0.0;
        let mut total_fee = 0.0;

        for level in levels {
            if remaining <= EPS {
                break;
            }
            if let Some(limit) = intent.limit_price {
                let within_limit = match intent.side {
                    OrderSide::Buy => level.price.value() <= limit.value() + EPS,
                    OrderSide::Sell => level.price.value() + EPS >= limit.value(),
                };
                if !within_limit {
                    break;
                }
            }
            let qty = remaining.min(level.size);
            slices.push(FillSlice {
                price: level.price,
                quantity: qty,
            });
            total_notional += qty * level.price.value();
            total_fee += fee_schedule.calculate_fee(LiquidityRole::Taker, level.price, qty);
            remaining -= qty;
        }

        if slices.is_empty() {
            return Ok(None);
        }

        let filled_quantity = intent.quantity - remaining;
        let vwap_price = Price::new((total_notional / filled_quantity).clamp(0.0, 1.0))?;
        let fill = Fill {
            strategy_id: intent.strategy_id.clone(),
            venue: intent.venue,
            market_id: intent.market_id.clone(),
            outcome: intent.outcome,
            side: intent.side,
            requested_quantity: intent.quantity,
            filled_quantity,
            vwap_price,
            fee_usd: total_fee,
            slices,
            timestamp_ms: book.timestamp_ms,
        };

        self.ledger.apply_fill(&fill)?;
        Ok(Some(fill))
    }

    /// Settles all open positions on the resolved market across all strategies.
    pub fn settle_market(
        &mut self,
        event: &SettlementEvent,
    ) -> Result<Vec<SettlementRecord>, CoreError> {
        self.ledger.settle_market(event)
    }
}
