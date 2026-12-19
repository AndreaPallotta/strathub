use crate::error::CoreError;
use crate::types::Price;
use serde::{Deserialize, Serialize};

/// Whether a fill provides (maker) or removes (taker) orderbook liquidity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiquidityRole {
    Maker,
    Taker,
}

/// Configurable venue fee model for binary prediction-market contracts.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FeeSchedule {
    Zero,
    FlatBps {
        maker_bps: f64,
        taker_bps: f64,
    },
    /// Kalshi-style variance-scaled binary contract fee: `rate * qty * p * (1 - p)`.
    BinaryVariance {
        maker_rate: f64,
        taker_rate: f64,
        round_up_cent: bool,
    },
}

impl FeeSchedule {
    /// Default Kalshi taker/maker fee curve (0.07 taker / 0.0175 maker, rounded up to cent).
    pub fn kalshi_default() -> Self {
        Self::BinaryVariance {
            maker_rate: 0.0175,
            taker_rate: 0.07,
            round_up_cent: true,
        }
    }

    /// Default Polymarket CLOB public fee schedule (0 bps maker/taker on standard markets).
    pub fn polymarket_default() -> Self {
        Self::FlatBps {
            maker_bps: 0.0,
            taker_bps: 0.0,
        }
    }

    /// Creates a validated flat basis-points fee schedule.
    pub fn flat_bps(maker_bps: f64, taker_bps: f64) -> Result<Self, CoreError> {
        if !maker_bps.is_finite() || maker_bps < 0.0 {
            return Err(CoreError::InvalidFeeRate(maker_bps));
        }
        if !taker_bps.is_finite() || taker_bps < 0.0 {
            return Err(CoreError::InvalidFeeRate(taker_bps));
        }
        Ok(Self::FlatBps {
            maker_bps,
            taker_bps,
        })
    }

    /// Creates a validated variance-scaled binary fee schedule.
    pub fn binary_variance(
        maker_rate: f64,
        taker_rate: f64,
        round_up_cent: bool,
    ) -> Result<Self, CoreError> {
        if !maker_rate.is_finite() || maker_rate < 0.0 {
            return Err(CoreError::InvalidFeeRate(maker_rate));
        }
        if !taker_rate.is_finite() || taker_rate < 0.0 {
            return Err(CoreError::InvalidFeeRate(taker_rate));
        }
        Ok(Self::BinaryVariance {
            maker_rate,
            taker_rate,
            round_up_cent,
        })
    }

    /// Computes the USD fee for filling `quantity` contracts at `price`.
    pub fn calculate_fee(&self, role: LiquidityRole, price: Price, quantity: f64) -> f64 {
        if !quantity.is_finite() || quantity <= 0.0 {
            return 0.0;
        }
        match *self {
            Self::Zero => 0.0,
            Self::FlatBps {
                maker_bps,
                taker_bps,
            } => {
                let bps = match role {
                    LiquidityRole::Maker => maker_bps,
                    LiquidityRole::Taker => taker_bps,
                };
                (quantity * price.value() * bps / 10_000.0).max(0.0)
            }
            Self::BinaryVariance {
                maker_rate,
                taker_rate,
                round_up_cent,
            } => {
                let rate = match role {
                    LiquidityRole::Maker => maker_rate,
                    LiquidityRole::Taker => taker_rate,
                };
                let p = price.value();
                let raw = rate * quantity * p * (1.0 - p);
                if round_up_cent {
                    if raw <= 1e-12 {
                        0.0
                    } else {
                        (raw * 100.0 - 1e-12).ceil() / 100.0
                    }
                } else {
                    raw.max(0.0)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kalshi_default_taker_and_maker_fees_at_various_prices() {
        let sched = FeeSchedule::kalshi_default();
        let p50 = Price::from_cents(50).unwrap();
        let p10 = Price::from_cents(10).unwrap();
        let p90 = Price::from_cents(90).unwrap();
        let p0 = Price::ZERO;
        let p100 = Price::ONE;

        // 0.07 * 100 * 0.5 * 0.5 = 1.75
        assert!((sched.calculate_fee(LiquidityRole::Taker, p50, 100.0) - 1.75).abs() < 1e-9);
        // 0.0175 * 100 * 0.5 * 0.5 = 0.4375 -> rounds up to 0.44
        assert!((sched.calculate_fee(LiquidityRole::Maker, p50, 100.0) - 0.44).abs() < 1e-9);
        // Symmetry: p=0.10 and p=0.90 produce identical fee: 0.07 * 10 * 0.1 * 0.9 = 0.063 -> 0.07
        assert!((sched.calculate_fee(LiquidityRole::Taker, p10, 10.0) - 0.07).abs() < 1e-9);
        assert!((sched.calculate_fee(LiquidityRole::Taker, p90, 10.0) - 0.07).abs() < 1e-9);
        // Boundary probabilities incur zero variance fee
        assert_eq!(sched.calculate_fee(LiquidityRole::Taker, p0, 100.0), 0.0);
        assert_eq!(sched.calculate_fee(LiquidityRole::Taker, p100, 100.0), 0.0);
    }

    #[test]
    fn binary_variance_without_cent_rounding() {
        let sched = FeeSchedule::binary_variance(0.0175, 0.07, false).unwrap();
        let p50 = Price::from_cents(50).unwrap();
        let fee = sched.calculate_fee(LiquidityRole::Maker, p50, 100.0);
        assert!((fee - 0.4375).abs() < 1e-12);
    }

    #[test]
    fn flat_bps_and_polymarket_default() {
        let poly = FeeSchedule::polymarket_default();
        let p60 = Price::from_cents(60).unwrap();
        assert_eq!(poly.calculate_fee(LiquidityRole::Taker, p60, 50.0), 0.0);
        assert_eq!(
            FeeSchedule::Zero.calculate_fee(LiquidityRole::Taker, p60, 50.0),
            0.0
        );

        let custom = FeeSchedule::flat_bps(10.0, 25.0).unwrap();
        // notional = 100 * 0.60 = 60.0; maker 10bps = 0.06, taker 25bps = 0.15
        assert!((custom.calculate_fee(LiquidityRole::Maker, p60, 100.0) - 0.06).abs() < 1e-12);
        assert!((custom.calculate_fee(LiquidityRole::Taker, p60, 100.0) - 0.15).abs() < 1e-12);
    }

    #[test]
    fn rejects_negative_or_non_finite_rates_and_zero_qty() {
        assert_eq!(
            FeeSchedule::flat_bps(-1.0, 10.0),
            Err(CoreError::InvalidFeeRate(-1.0))
        );
        assert!(matches!(
            FeeSchedule::flat_bps(1.0, f64::NAN),
            Err(CoreError::InvalidFeeRate(r)) if r.is_nan()
        ));
        assert_eq!(
            FeeSchedule::binary_variance(-0.01, 0.07, true),
            Err(CoreError::InvalidFeeRate(-0.01))
        );
        assert_eq!(
            FeeSchedule::binary_variance(0.01, f64::INFINITY, true),
            Err(CoreError::InvalidFeeRate(f64::INFINITY))
        );

        let sched = FeeSchedule::kalshi_default();
        assert_eq!(
            sched.calculate_fee(LiquidityRole::Taker, Price::from_cents(50).unwrap(), 0.0),
            0.0
        );
        assert_eq!(
            sched.calculate_fee(LiquidityRole::Taker, Price::from_cents(50).unwrap(), -5.0),
            0.0
        );
    }
}
