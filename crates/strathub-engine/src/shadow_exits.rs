//! Counterfactual paper exits. These estimates never change the simulator's ledger.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use strathub_core::{ExecutionSimulator, LiquidityRole, OrderBook, Outcome, Price, Venue};

const EPS: f64 = 1e-9;
pub(crate) const MAX_SAMPLES: usize = 17_280; // 24 hours at one sample per five seconds.
pub(crate) const COMPARISON_MS: i64 = 5 * 60 * 1_000;
pub(crate) const COMPARISON_TOLERANCE_MS: i64 = 10_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShadowExitSample {
    pub timestamp_ms: i64,
    /// Session profit or loss after estimated exit fees, available only for a full close.
    pub full_close_pnl_usd: Option<f64>,
    pub mark_to_market_pnl_usd: f64,
    pub closeable_contracts: f64,
    pub unclosed_contracts: f64,
    pub proceeds_usd: f64,
    pub exit_fees_usd: f64,
}

#[derive(Debug, Serialize)]
pub struct ShadowExitComparison {
    pub latest: ShadowExitSample,
    pub five_minutes_ago: Option<ShadowExitSample>,
}

pub(crate) fn estimate(
    simulator: &ExecutionSimulator,
    books: &BTreeMap<(Venue, String, Outcome), OrderBook>,
    timestamp_ms: i64,
    execution_delay_ms: u64,
    max_quote_age_ms: u64,
    slippage_bps: f64,
) -> ShadowExitSample {
    let ledger = simulator.ledger();
    let mut inventory = BTreeMap::new();
    for position in ledger.all_positions() {
        if position.quantity > EPS {
            let instrument = (
                position.key.venue,
                position.key.market_id.clone(),
                position.key.outcome,
            );
            *inventory.entry(instrument).or_insert(0.0) += position.quantity;
        }
    }

    let mut sample = ShadowExitSample {
        timestamp_ms,
        full_close_pnl_usd: None,
        mark_to_market_pnl_usd: ledger.equity_usd() - ledger.initial_cash_usd(),
        closeable_contracts: 0.0,
        unclosed_contracts: 0.0,
        proceeds_usd: 0.0,
        exit_fees_usd: 0.0,
    };
    let price_multiplier = (1.0 - slippage_bps / 10_000.0).clamp(0.0, 1.0);

    // Combine contracts for the same instrument so strategies share the same visible bid depth.
    for (instrument, quantity) in inventory {
        let (venue, market, outcome) = &instrument;
        let fallback = if *venue == Venue::Kalshi && !books.contains_key(&instrument) {
            books
                .get(&(*venue, market.clone(), outcome.complement()))
                .map(OrderBook::complement_book)
        } else {
            None
        };
        let book = books.get(&instrument).or(fallback.as_ref());
        let fresh = book.filter(|book| {
            timestamp_ms
                .checked_sub(book.timestamp_ms)
                .and_then(|age| u64::try_from(age).ok())
                .is_some_and(|age| age.saturating_add(execution_delay_ms) <= max_quote_age_ms)
        });
        let mut remaining = quantity;
        if let Some(book) = fresh {
            let fees = simulator.fee_schedule(*venue);
            for bid in &book.bids {
                if remaining <= EPS {
                    break;
                }
                let contracts = remaining.min(bid.size);
                let Ok(price) = Price::new(bid.price.value() * price_multiplier) else {
                    continue;
                };
                sample.closeable_contracts += contracts;
                sample.proceeds_usd += contracts * price.value();
                sample.exit_fees_usd += fees.calculate_fee(LiquidityRole::Taker, price, contracts);
                remaining -= contracts;
            }
        }
        sample.unclosed_contracts += remaining;
    }

    if sample.unclosed_contracts <= EPS {
        sample.unclosed_contracts = 0.0;
        sample.full_close_pnl_usd = Some(
            ledger.cash_usd() + sample.proceeds_usd
                - sample.exit_fees_usd
                - ledger.initial_cash_usd(),
        );
    }
    sample
}

#[cfg(test)]
mod tests {
    use super::*;
    use strathub_core::{FeeSchedule, OrderIntent, OrderSide, PriceLevel};

    fn book(timestamp_ms: i64, bids: &[(f64, f64)]) -> OrderBook {
        let levels = bids
            .iter()
            .map(|&(price, size)| PriceLevel::new(Price::new(price).unwrap(), size).unwrap())
            .collect();
        OrderBook::new(
            Venue::Kalshi,
            "game",
            Outcome::Yes,
            timestamp_ms,
            levels,
            vec![PriceLevel::new(Price::new(0.7).unwrap(), 100.0).unwrap()],
        )
        .unwrap()
    }

    #[test]
    fn exit_estimates_share_depth_and_preserve_the_paper_portfolio() {
        let mut simulator = ExecutionSimulator::new(100.0, 100.0)
            .unwrap()
            .with_venue_fee(Venue::Kalshi, FeeSchedule::flat_bps(0.0, 100.0).unwrap());
        let entry_book = book(1_000, &[]);
        for id in ["first", "second"] {
            let order = OrderIntent::new(
                id,
                Venue::Kalshi,
                "game",
                Outcome::Yes,
                OrderSide::Buy,
                5.0,
                None,
                "test entry",
            )
            .unwrap();
            simulator.execute(&order, &entry_book).unwrap().unwrap();
        }
        let instrument = (Venue::Kalshi, "game".to_string(), Outcome::Yes);
        let mut books =
            BTreeMap::from([(instrument.clone(), book(1_000, &[(0.6, 4.0), (0.5, 3.0)]))]);
        let cash = simulator.ledger().cash_usd();

        let partial = estimate(&simulator, &books, 1_100, 100, 500, 100.0);
        assert_eq!(partial.closeable_contracts, 7.0);
        assert_eq!(partial.unclosed_contracts, 3.0);
        assert!(partial.full_close_pnl_usd.is_none());
        assert!((partial.proceeds_usd - 3.861).abs() < EPS);
        assert!((partial.exit_fees_usd - 0.03861).abs() < EPS);

        books.insert(instrument, book(1_000, &[(0.6, 4.0), (0.5, 6.0)]));
        let complete = estimate(&simulator, &books, 1_100, 100, 500, 100.0);
        assert_eq!(complete.unclosed_contracts, 0.0);
        assert!(
            (complete.full_close_pnl_usd.unwrap() - (cash - 100.0 + 5.346 - 0.05346)).abs() < EPS
        );

        let stale = estimate(&simulator, &books, 1_450, 100, 500, 100.0);
        assert_eq!(stale.closeable_contracts, 0.0);
        assert_eq!(stale.unclosed_contracts, 10.0);
        assert!(stale.full_close_pnl_usd.is_none());
        assert_eq!(simulator.ledger().cash_usd(), cash);
        assert_eq!(
            simulator
                .ledger()
                .all_positions()
                .iter()
                .map(|p| p.quantity)
                .sum::<f64>(),
            10.0
        );
    }
}
