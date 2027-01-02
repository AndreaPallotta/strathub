use crate::error::CoreError;
use crate::types::{Fill, OrderSide, Outcome, Price, Venue};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const EPS: f64 = 1e-9;

/// Unique key isolating positions by strategy, venue, market, and binary outcome.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PositionKey {
    pub strategy_id: String,
    pub venue: Venue,
    pub market_id: String,
    pub outcome: Outcome,
}

impl PositionKey {
    pub fn new(
        strategy_id: impl Into<String>,
        venue: Venue,
        market_id: impl Into<String>,
        outcome: Outcome,
    ) -> Self {
        Self {
            strategy_id: strategy_id.into(),
            venue,
            market_id: market_id.into(),
            outcome,
        }
    }
}

/// Long-only binary prediction-market contract position for a single strategy/outcome.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Position {
    pub key: PositionKey,
    pub quantity: f64,
    pub avg_entry_price: f64,
    pub cost_basis_usd: f64,
    pub realized_pnl_usd: f64,
    pub fees_paid_usd: f64,
    pub mark_price: Option<Price>,
}

impl Position {
    fn flat(key: PositionKey) -> Self {
        Self {
            key,
            quantity: 0.0,
            avg_entry_price: 0.0,
            cost_basis_usd: 0.0,
            realized_pnl_usd: 0.0,
            fees_paid_usd: 0.0,
            mark_price: None,
        }
    }

    /// Current mark-to-market value of held contracts.
    pub fn market_value(&self) -> f64 {
        if self.quantity <= EPS {
            return 0.0;
        }
        let mark = self.mark_price.map_or(self.avg_entry_price, Price::value);
        self.quantity * mark
    }

    /// Unrealized PnL against the latest mark price (defaults to entry cost when unmarked).
    pub fn unrealized_pnl(&self) -> f64 {
        if self.quantity <= EPS {
            return 0.0;
        }
        self.market_value() - self.cost_basis_usd
    }
}

/// Market resolution event settling `Yes` and `No` contracts to `$1.00` or `$0.00`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettlementEvent {
    pub venue: Venue,
    pub market_id: String,
    pub winning_outcome: Outcome,
    pub timestamp_ms: i64,
}

/// Audit record emitted for each position settled during market expiration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettlementRecord {
    pub strategy_id: String,
    pub venue: Venue,
    pub market_id: String,
    pub outcome: Outcome,
    pub quantity_settled: f64,
    pub payout_per_contract: Price,
    pub gross_payout_usd: f64,
    pub released_exposure_usd: f64,
    pub realized_pnl_delta_usd: f64,
}

/// Cash, exposure, fee, and per-strategy position ledger with leak-free exposure release.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountLedger {
    initial_cash_usd: f64,
    cash_usd: f64,
    max_exposure_usd: f64,
    total_exposure_usd: f64,
    total_fees_usd: f64,
    positions: BTreeMap<PositionKey, Position>,
    settled_markets: BTreeSet<(Venue, String)>,
}

impl AccountLedger {
    /// Creates a new ledger with validated cash and gross exposure limits.
    pub fn new(initial_cash_usd: f64, max_exposure_usd: f64) -> Result<Self, CoreError> {
        if !initial_cash_usd.is_finite() || initial_cash_usd < 0.0 {
            return Err(CoreError::InvalidBudget(initial_cash_usd));
        }
        if !max_exposure_usd.is_finite() || max_exposure_usd < 0.0 {
            return Err(CoreError::InvalidBudget(max_exposure_usd));
        }
        Ok(Self {
            initial_cash_usd,
            cash_usd: initial_cash_usd,
            max_exposure_usd,
            total_exposure_usd: 0.0,
            total_fees_usd: 0.0,
            positions: BTreeMap::new(),
            settled_markets: BTreeSet::new(),
        })
    }

    pub fn initial_cash_usd(&self) -> f64 {
        self.initial_cash_usd
    }

    pub fn cash_usd(&self) -> f64 {
        self.cash_usd
    }

    pub fn max_exposure_usd(&self) -> f64 {
        self.max_exposure_usd
    }

    pub fn total_exposure_usd(&self) -> f64 {
        self.total_exposure_usd
    }

    pub fn available_exposure_usd(&self) -> f64 {
        (self.max_exposure_usd - self.total_exposure_usd).max(0.0)
    }

    pub fn total_fees_usd(&self) -> f64 {
        self.total_fees_usd
    }

    pub fn total_realized_pnl_usd(&self) -> f64 {
        self.positions.values().map(|p| p.realized_pnl_usd).sum()
    }

    pub fn total_unrealized_pnl_usd(&self) -> f64 {
        self.positions.values().map(Position::unrealized_pnl).sum()
    }

    pub fn equity_usd(&self) -> f64 {
        let positions_value: f64 = self.positions.values().map(Position::market_value).sum();
        self.cash_usd + positions_value
    }

    pub fn is_market_settled(&self, venue: Venue, market_id: &str) -> bool {
        self.settled_markets
            .contains(&(venue, market_id.to_string()))
    }

    pub fn position(&self, key: &PositionKey) -> Option<&Position> {
        self.positions.get(key)
    }

    pub fn positions_for_strategy(&self, strategy_id: &str) -> Vec<&Position> {
        self.positions
            .values()
            .filter(|p| p.key.strategy_id == strategy_id)
            .collect()
    }

    pub fn all_positions(&self) -> Vec<&Position> {
        self.positions.values().collect()
    }

    pub fn strategy_exposure_usd(&self, strategy_id: &str) -> f64 {
        self.positions
            .values()
            .filter(|p| p.key.strategy_id == strategy_id)
            .map(|p| p.cost_basis_usd)
            .sum()
    }

    pub fn strategy_realized_pnl_usd(&self, strategy_id: &str) -> f64 {
        self.positions
            .values()
            .filter(|p| p.key.strategy_id == strategy_id)
            .map(|p| p.realized_pnl_usd)
            .sum()
    }

    pub fn strategy_unrealized_pnl_usd(&self, strategy_id: &str) -> f64 {
        self.positions
            .values()
            .filter(|p| p.key.strategy_id == strategy_id)
            .map(Position::unrealized_pnl)
            .sum()
    }

    /// Updates mark price on every strategy position matching `(venue, market_id, outcome)`.
    pub fn update_mark(&mut self, venue: Venue, market_id: &str, outcome: Outcome, mark: Price) {
        for pos in self.positions.values_mut() {
            if pos.key.venue == venue
                && pos.key.market_id == market_id
                && pos.key.outcome == outcome
            {
                pos.mark_price = Some(mark);
            }
        }
    }

    /// Applies a validated execution fill atomically, releasing exact cost basis on closes.
    pub fn apply_fill(&mut self, fill: &Fill) -> Result<(), CoreError> {
        if self.is_market_settled(fill.venue, &fill.market_id) {
            return Err(CoreError::MarketAlreadySettled {
                venue: fill.venue,
                market_id: fill.market_id.clone(),
            });
        }
        if !fill.filled_quantity.is_finite() || fill.filled_quantity <= 0.0 {
            return Err(CoreError::InvalidQuantity(fill.filled_quantity));
        }

        let key = PositionKey::new(
            fill.strategy_id.clone(),
            fill.venue,
            fill.market_id.clone(),
            fill.outcome,
        );
        let fee = fill.fee_usd.max(0.0);

        match fill.side {
            OrderSide::Buy => {
                let cost = fill.notional_usd();
                if self.total_exposure_usd + cost > self.max_exposure_usd + EPS {
                    return Err(CoreError::InsufficientExposureBudget {
                        requested: cost,
                        available: self.available_exposure_usd(),
                    });
                }
                let total_debit = cost + fee;
                if self.cash_usd + EPS < total_debit {
                    return Err(CoreError::InsufficientCash {
                        requested: total_debit,
                        available: self.cash_usd,
                    });
                }

                let pos = self
                    .positions
                    .entry(key.clone())
                    .or_insert_with(|| Position::flat(key));
                pos.cost_basis_usd += cost;
                pos.quantity += fill.filled_quantity;
                pos.avg_entry_price = pos.cost_basis_usd / pos.quantity;
                pos.fees_paid_usd += fee;
                pos.realized_pnl_usd -= fee;
                pos.mark_price.get_or_insert(fill.vwap_price);

                self.cash_usd -= total_debit;
                self.total_exposure_usd += cost;
                self.total_fees_usd += fee;
            }
            OrderSide::Sell => {
                let held = self.positions.get(&key).map_or(0.0, |p| p.quantity);
                if held + EPS < fill.filled_quantity {
                    return Err(CoreError::InsufficientPosition {
                        strategy_id: fill.strategy_id.clone(),
                        market_id: fill.market_id.clone(),
                        outcome: fill.outcome,
                        requested: fill.filled_quantity,
                        held,
                    });
                }

                let pos = self.positions.get_mut(&key).expect("position verified");
                let proceeds = fill.notional_usd();
                let is_full_close = (pos.quantity - fill.filled_quantity).abs() <= EPS;

                // Capture pre-reset cost basis BEFORE zeroing position fields (fixes v2 leak).
                let entry_cost_released = if is_full_close {
                    pos.cost_basis_usd
                } else {
                    (pos.avg_entry_price * fill.filled_quantity).min(pos.cost_basis_usd)
                };

                pos.realized_pnl_usd += proceeds - entry_cost_released - fee;
                pos.fees_paid_usd += fee;

                if is_full_close {
                    pos.quantity = 0.0;
                    pos.avg_entry_price = 0.0;
                    pos.cost_basis_usd = 0.0;
                } else {
                    pos.quantity -= fill.filled_quantity;
                    pos.cost_basis_usd = (pos.cost_basis_usd - entry_cost_released).max(0.0);
                    pos.avg_entry_price = pos.cost_basis_usd / pos.quantity;
                }

                self.cash_usd += proceeds - fee;
                self.total_exposure_usd = (self.total_exposure_usd - entry_cost_released).max(0.0);
                self.total_fees_usd += fee;
            }
        }
        Ok(())
    }

    /// Resolves a binary market across all strategies and releases all associated exposure.
    pub fn settle_market(
        &mut self,
        event: &SettlementEvent,
    ) -> Result<Vec<SettlementRecord>, CoreError> {
        let market_key = (event.venue, event.market_id.clone());
        if self.settled_markets.contains(&market_key) {
            return Err(CoreError::MarketAlreadySettled {
                venue: event.venue,
                market_id: event.market_id.clone(),
            });
        }
        self.settled_markets.insert(market_key);

        let mut records = Vec::new();
        for pos in self.positions.values_mut() {
            if pos.key.venue != event.venue || pos.key.market_id != event.market_id {
                continue;
            }
            let payout_price = pos.key.outcome.settlement_price(event.winning_outcome);
            pos.mark_price = Some(payout_price);

            if pos.quantity <= EPS {
                continue;
            }

            // Capture pre-reset cost basis before flattening settled position.
            let qty = pos.quantity;
            let released_exposure = pos.cost_basis_usd;
            let gross_payout = qty * payout_price.value();
            let pnl_delta = gross_payout - released_exposure;

            pos.realized_pnl_usd += pnl_delta;
            pos.quantity = 0.0;
            pos.avg_entry_price = 0.0;
            pos.cost_basis_usd = 0.0;

            self.cash_usd += gross_payout;
            self.total_exposure_usd = (self.total_exposure_usd - released_exposure).max(0.0);

            records.push(SettlementRecord {
                strategy_id: pos.key.strategy_id.clone(),
                venue: pos.key.venue,
                market_id: pos.key.market_id.clone(),
                outcome: pos.key.outcome,
                quantity_settled: qty,
                payout_per_contract: payout_price,
                gross_payout_usd: gross_payout,
                released_exposure_usd: released_exposure,
                realized_pnl_delta_usd: pnl_delta,
            });
        }

        Ok(records)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Fill, OrderSide, Price};

    #[test]
    fn cloned_settlement_recovery_does_not_credit_twice() {
        let mut ledger = AccountLedger::new(100.0, 50.0).unwrap();
        ledger
            .apply_fill(&Fill {
                strategy_id: "fixture".into(),
                venue: Venue::Kalshi,
                market_id: "market".into(),
                outcome: Outcome::Yes,
                side: OrderSide::Buy,
                requested_quantity: 4.0,
                filled_quantity: 4.0,
                vwap_price: Price::new(0.4).unwrap(),
                fee_usd: 0.1,
                slices: Vec::new(),
                timestamp_ms: 1,
            })
            .unwrap();
        let settlement = SettlementEvent {
            venue: Venue::Kalshi,
            market_id: "market".into(),
            winning_outcome: Outcome::Yes,
            timestamp_ms: 2,
        };
        let settled = ledger.settle_market(&settlement).unwrap();
        assert_eq!(settled.len(), 1);
        let credited_cash = ledger.cash_usd();
        assert_eq!(ledger.total_exposure_usd(), 0.0);

        let mut recovered = ledger.clone();
        assert_eq!(recovered.cash_usd(), credited_cash);
        assert!(matches!(
            recovered.settle_market(&settlement),
            Err(CoreError::MarketAlreadySettled { .. })
        ));
        assert_eq!(recovered.cash_usd(), credited_cash);
        assert_eq!(recovered.total_exposure_usd(), 0.0);
    }
}
