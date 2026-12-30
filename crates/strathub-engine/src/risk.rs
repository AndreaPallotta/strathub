use crate::types::{DemoReadiness, EngineConfig, ReadinessCheck, RiskLimits, TradingMode};
use strathub_core::{OrderBook, OrderIntent, OrderSide};

pub(crate) fn validate_limits(limits: &RiskLimits) -> Result<(), String> {
    for (name, value) in [
        ("max_order_notional_usd", limits.max_order_notional_usd),
        (
            "max_strategy_exposure_usd",
            limits.max_strategy_exposure_usd,
        ),
        ("max_daily_loss_usd", limits.max_daily_loss_usd),
    ] {
        if !value.is_finite() || value <= 0.0 {
            return Err(format!("{name} must be finite and greater than zero"));
        }
    }
    for (name, cap) in [
        ("max_market_exposure_usd", limits.max_market_exposure_usd),
        ("max_event_exposure_usd", limits.max_event_exposure_usd),
    ] {
        if cap.is_some_and(|value| !value.is_finite() || value <= 0.0) {
            return Err(format!("{name} must be finite and greater than zero"));
        }
    }
    if limits.max_quote_age_ms == 0 {
        return Err("max_quote_age_ms must be greater than zero".into());
    }
    Ok(())
}

pub(crate) fn order_rejection(
    intent: &OrderIntent,
    book: &OrderBook,
    limits: &RiskLimits,
    now_ms: i64,
    daily_loss_usd: f64,
    strategy_exposure_usd: f64,
) -> Option<String> {
    if intent.venue != book.venue
        || intent.market_id != book.market_id
        || intent.outcome != book.outcome
    {
        return Some("intent instrument does not match the execution book".into());
    }
    let age = now_ms.saturating_sub(book.timestamp_ms);
    if age < 0 || age as u64 > limits.max_quote_age_ms {
        return Some(format!(
            "quote age {age}ms exceeds {}ms limit",
            limits.max_quote_age_ms
        ));
    }
    let level = match intent.side {
        OrderSide::Buy => book.best_ask(),
        OrderSide::Sell => book.best_bid(),
    };
    let Some(level) = level else {
        return Some("required top-of-book level is missing".into());
    };
    let worst_price = intent.limit_price.map_or_else(
        || {
            if intent.side == OrderSide::Buy {
                1.0
            } else {
                level.price.value()
            }
        },
        |limit| limit.value(),
    );
    let notional = intent.quantity * worst_price;
    if !notional.is_finite() || notional > limits.max_order_notional_usd {
        return Some(format!(
            "worst-case order notional ${notional:.2} exceeds ${:.2} limit",
            limits.max_order_notional_usd
        ));
    }
    if intent.side == OrderSide::Buy && daily_loss_usd + notional > limits.max_daily_loss_usd {
        return Some(format!(
            "daily loss plus worst-case order loss would exceed ${:.2} limit",
            limits.max_daily_loss_usd
        ));
    }
    if intent.side == OrderSide::Buy
        && strategy_exposure_usd + notional > limits.max_strategy_exposure_usd
    {
        return Some(format!(
            "strategy exposure would exceed ${:.2} limit",
            limits.max_strategy_exposure_usd
        ));
    }
    None
}

pub(crate) fn scoped_rejection(
    intent: &OrderIntent,
    limits: &RiskLimits,
    market_exposure_usd: f64,
    event_exposure_usd: Option<f64>,
) -> Option<String> {
    if intent.side != OrderSide::Buy {
        return None;
    }
    let notional = intent.quantity * intent.limit_price.map_or(1.0, |price| price.value());
    if let Some(limit) = limits.max_market_exposure_usd {
        if market_exposure_usd + notional > limit {
            return Some(format!("market exposure would exceed ${limit:.2} limit"));
        }
    }
    if let Some(limit) = limits.max_event_exposure_usd {
        match event_exposure_usd {
            None => return Some("event exposure requires a verified event mapping".into()),
            Some(exposure) if exposure + notional > limit => {
                return Some(format!("event exposure would exceed ${limit:.2} limit"));
            }
            Some(_) => {}
        }
    }
    None
}

pub(crate) fn demo_readiness(config: &EngineConfig) -> DemoReadiness {
    let limits_valid = config.risk_limits_enabled && validate_limits(&config.risk_limits).is_ok();
    let checks = vec![
        ReadinessCheck {
            name: "paper_mode_default".into(),
            passed: true,
            detail: "Engine mode is paper; no venue order submission path is enabled.".into(),
        },
        ReadinessCheck {
            name: "risk_limits_valid".into(),
            passed: limits_valid,
            detail: if !config.risk_limits_enabled {
                "Additional risk limits are disabled for this replay bundle.".into()
            } else {
                validate_limits(&config.risk_limits)
                    .err()
                    .unwrap_or_else(|| {
                        "Order, strategy exposure, daily loss, and quote age limits are configured."
                            .into()
                    })
            },
        },
        ReadinessCheck {
            name: "demo_adapter_available".into(),
            passed: false,
            detail: "No demo venue adapter is implemented.".into(),
        },
        ReadinessCheck {
            name: "restart_reconciliation".into(),
            passed: false,
            detail: "Orders and positions are in-memory; restart reconciliation is unavailable."
                .into(),
        },
    ];
    DemoReadiness {
        ready_for_demo: checks.iter().all(|check| check.passed),
        trading_mode: TradingMode::Paper,
        checks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use strathub_core::{Outcome, Price, PriceLevel, Venue};

    fn intent(quantity: f64) -> OrderIntent {
        OrderIntent::new(
            "test",
            Venue::Kalshi,
            "MKT",
            Outcome::Yes,
            OrderSide::Buy,
            quantity,
            None,
            "test",
        )
        .unwrap()
    }

    fn book(timestamp_ms: i64) -> OrderBook {
        OrderBook::new(
            Venue::Kalshi,
            "MKT",
            Outcome::Yes,
            timestamp_ms,
            vec![PriceLevel::new(Price::new(0.4).unwrap(), 10.0).unwrap()],
            vec![PriceLevel::new(Price::new(0.5).unwrap(), 10.0).unwrap()],
        )
        .unwrap()
    }

    #[test]
    fn order_risk_limits_fail_closed_for_stale_quote_order_size_exposure_and_daily_loss() {
        let limits = RiskLimits::default();
        assert!(
            order_rejection(&intent(1.0), &book(0), &limits, 5_001, 0.0, 0.0)
                .unwrap()
                .contains("quote age")
        );
        assert!(
            order_rejection(&intent(300.0), &book(1_000), &limits, 1_000, 0.0, 0.0)
                .unwrap()
                .contains("order notional")
        );
        assert!(
            order_rejection(&intent(1.0), &book(1_000), &limits, 1_000, 0.0, 1_000.0)
                .unwrap()
                .contains("strategy exposure")
        );
        assert!(
            order_rejection(&intent(1.0), &book(1_000), &limits, 1_000, 100.0, 0.0)
                .unwrap()
                .contains("daily loss")
        );
        assert!(order_rejection(&intent(1.0), &book(1_000), &limits, 1_000, 0.0, 0.0).is_none());
    }

    #[test]
    fn invalid_risk_limits_are_rejected_at_startup() {
        let limits = RiskLimits {
            max_order_notional_usd: f64::NAN,
            ..RiskLimits::default()
        };
        assert!(validate_limits(&limits).is_err());
    }
}
