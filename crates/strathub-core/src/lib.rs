//! Core domain models, simulation, strategy traits, and backtesting for StratHub v3.

pub mod backtest;
pub mod error;
pub mod fees;
pub mod ledger;
pub mod optimizer;
pub mod simulator;
pub mod strategies;
pub mod strategy;
pub mod types;

pub use backtest::{
    BacktestConfig, BacktestEngine, BacktestEvent, BacktestMetrics, BacktestReport, EquityPoint,
};

pub use error::CoreError;
pub use fees::{FeeSchedule, LiquidityRole};
pub use ledger::{AccountLedger, Position, PositionKey, SettlementEvent, SettlementRecord};
pub use optimizer::{
    OptimizationCandidate, OptimizationConfig, OptimizationReport, ParamGridAxis,
    ParameterOptimizer,
};
pub use simulator::ExecutionSimulator;
pub use strategies::{CrossVenueArbStrategy, MeanReversionMmStrategy};
pub use strategy::{DrawdownKillSwitch, ParamSpec, Strategy, StrategyContext, StrategyParams};
pub use types::{
    Fill, FillSlice, OrderBook, OrderIntent, OrderSide, Outcome, Price, PriceLevel, Venue,
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Static metadata identifying a StratHub workspace crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrateInfo {
    pub name: &'static str,
    pub version: &'static str,
}

/// Returns metadata for `strathub-core`.
pub fn crate_info() -> CrateInfo {
    CrateInfo {
        name: env!("CARGO_PKG_NAME"),
        version: VERSION,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_v3() {
        assert!(VERSION.starts_with("3."));
    }

    #[test]
    fn crate_info_matches_package_metadata() {
        let info = crate_info();
        assert_eq!(info.name, "strathub-core");
        assert_eq!(info.version, VERSION);
    }
}
