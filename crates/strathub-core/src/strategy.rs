use crate::error::CoreError;
use crate::fees::FeeSchedule;
use crate::ledger::{AccountLedger, PositionKey, SettlementRecord};
use crate::types::{Fill, OrderBook, OrderIntent, OrderSide, Outcome, Venue};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Schema definition for one numeric strategy parameter (used by validation and UI sliders).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamSpec {
    pub name: String,
    pub default_value: f64,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub description: String,
}

/// Isolated per-strategy numeric parameter map (no shared global state).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StrategyParams(BTreeMap<String, f64>);

impl StrategyParams {
    pub fn new() -> Self {
        Self(BTreeMap::new())
    }

    pub fn from_map(values: BTreeMap<String, f64>) -> Self {
        Self(values)
    }

    pub fn with_param(mut self, key: impl Into<String>, value: f64) -> Self {
        self.0.insert(key.into(), value);
        self
    }

    pub fn get(&self, key: &str, default: f64) -> f64 {
        self.0.get(key).copied().unwrap_or(default)
    }

    pub fn set(&mut self, key: impl Into<String>, value: f64) -> Result<(), CoreError> {
        let name = key.into();
        if !value.is_finite() {
            return Err(CoreError::InvalidParam {
                name,
                value,
                reason: "must be finite".to_string(),
            });
        }
        self.0.insert(name, value);
        Ok(())
    }

    pub fn as_map(&self) -> &BTreeMap<String, f64> {
        &self.0
    }

    /// Validates every parameter present in `schema` for finiteness and `[min, max]` bounds.
    pub fn validate_against(&self, schema: &[ParamSpec]) -> Result<(), CoreError> {
        for spec in schema {
            if let Some(&value) = self.0.get(&spec.name) {
                if !value.is_finite() {
                    return Err(CoreError::InvalidParam {
                        name: spec.name.clone(),
                        value,
                        reason: "must be finite".to_string(),
                    });
                }
                if value < spec.min || value > spec.max {
                    return Err(CoreError::InvalidParam {
                        name: spec.name.clone(),
                        value,
                        reason: format!("must be within [{}, {}]", spec.min, spec.max),
                    });
                }
            }
        }
        Ok(())
    }
}

/// Read-only execution context provided to a strategy on each market tick.
pub struct StrategyContext<'a> {
    pub ledger: &'a AccountLedger,
    pub now_ms: i64,
    pub kill_switch_triggered: bool,
    pub fee_kalshi: FeeSchedule,
    pub fee_polymarket: FeeSchedule,
}

impl<'a> StrategyContext<'a> {
    /// Returns the quantity held by `strategy_id` for the given contract.
    pub fn held_quantity(
        &self,
        strategy_id: &str,
        venue: Venue,
        market_id: &str,
        outcome: Outcome,
    ) -> f64 {
        let key = PositionKey::new(strategy_id, venue, market_id, outcome);
        self.ledger.position(&key).map_or(0.0, |p| p.quantity)
    }

    /// Returns total gross exposure currently held by `strategy_id`.
    pub fn strategy_exposure(&self, strategy_id: &str) -> f64 {
        self.ledger.strategy_exposure_usd(strategy_id)
    }

    /// Returns the active venue fee schedule.
    pub fn fee_for(&self, venue: Venue) -> FeeSchedule {
        match venue {
            Venue::Kalshi => self.fee_kalshi,
            Venue::Polymarket => self.fee_polymarket,
        }
    }
}

/// Native deterministic strategy lifecycle executed in backtests, optimizers, and live paper trading.
pub trait Strategy: Send {
    fn id(&self) -> &str;
    fn name(&self) -> &str;
    fn param_schema(&self) -> Vec<ParamSpec>;
    fn params(&self) -> &StrategyParams;
    fn update_params(&mut self, params: StrategyParams) -> Result<(), CoreError>;
    fn on_start(&mut self) {}
    /// Discards transient quote caches when a paper session reconnects.
    fn on_feed_reset(&mut self) {}
    /// Only markets with an unchanged event and outcome mapping are retained.
    fn on_market_rotation(&mut self, _retained: &[(Venue, &str)]) {
        self.on_feed_reset();
    }
    fn on_tick(&mut self, ctx: &StrategyContext<'_>, book: &OrderBook) -> Vec<OrderIntent>;
    fn on_fill(&mut self, _fill: &Fill) {}
    fn on_settle(&mut self, _record: &SettlementRecord) {}
}

/// Global drawdown guard that blocks new entry buys when equity falls past `max_drawdown_pct`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DrawdownKillSwitch {
    peak_equity_usd: f64,
    max_drawdown_pct: f64,
    halted: bool,
    reason: Option<String>,
}

impl DrawdownKillSwitch {
    /// Creates a kill switch with positive initial equity and drawdown limit in `(0.0, 1.0]`.
    pub fn new(initial_equity_usd: f64, max_drawdown_pct: f64) -> Result<Self, CoreError> {
        if !initial_equity_usd.is_finite() || initial_equity_usd <= 0.0 {
            return Err(CoreError::InvalidBudget(initial_equity_usd));
        }
        if !max_drawdown_pct.is_finite() || max_drawdown_pct <= 0.0 || max_drawdown_pct > 1.0 {
            return Err(CoreError::InvalidParam {
                name: "max_drawdown_pct".to_string(),
                value: max_drawdown_pct,
                reason: "must be within (0.0, 1.0]".to_string(),
            });
        }
        Ok(Self {
            peak_equity_usd: initial_equity_usd,
            max_drawdown_pct,
            halted: false,
            reason: None,
        })
    }

    /// Computes peak-to-trough drawdown fraction for `equity_usd`.
    pub fn current_drawdown_pct(&self, equity_usd: f64) -> f64 {
        if self.peak_equity_usd <= 0.0 || equity_usd >= self.peak_equity_usd {
            return 0.0;
        }
        ((self.peak_equity_usd - equity_usd) / self.peak_equity_usd).clamp(0.0, 1.0)
    }

    /// Updates peak equity and trips the switch if drawdown reaches `max_drawdown_pct`.
    pub fn observe_equity(&mut self, equity_usd: f64) -> bool {
        if equity_usd.is_finite() && equity_usd > self.peak_equity_usd {
            self.peak_equity_usd = equity_usd;
        }
        let dd = self.current_drawdown_pct(equity_usd);
        if !self.halted && dd + 1e-12 >= self.max_drawdown_pct {
            self.halted = true;
            self.reason = Some(format!(
                "max drawdown breached: {:.2}% >= {:.2}%",
                dd * 100.0,
                self.max_drawdown_pct * 100.0
            ));
        }
        self.halted
    }

    /// Manually halts new entry orders with an operator reason.
    pub fn trigger_manual(&mut self, reason: impl Into<String>) {
        self.halted = true;
        self.reason = Some(reason.into());
    }

    /// Clears the halt state and re-anchors peak equity at `current_equity_usd`.
    pub fn reset(&mut self, current_equity_usd: f64) {
        if current_equity_usd.is_finite() && current_equity_usd > 0.0 {
            self.peak_equity_usd = current_equity_usd;
        }
        self.halted = false;
        self.reason = None;
    }

    pub fn is_halted(&self) -> bool {
        self.halted
    }

    pub fn trigger_reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }

    /// Drops `Buy` entry intents when halted while preserving risk-reducing `Sell` exits.
    pub fn filter_intents(&self, intents: Vec<OrderIntent>) -> Vec<OrderIntent> {
        if !self.halted {
            return intents;
        }
        intents
            .into_iter()
            .filter(|intent| intent.side != OrderSide::Buy)
            .collect()
    }
}
