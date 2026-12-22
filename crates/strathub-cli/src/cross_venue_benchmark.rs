use crate::shadow_bundle::{read_manifest, recover_run, replay, timeline, Event, Markets};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use strathub_core::{
    ExecutionSimulator, Fill, OrderBook, OrderIntent, OrderSide, Outcome, Price, Venue,
};
use strathub_engine::shadow_control::ShadowControl;
use strathub_feeds::{FeedEvent, OutcomeSemantics, SportsMarketPair};

type BenchmarkResult<T> = Result<T, Box<dyn std::error::Error>>;
type Instrument = (Venue, String, Outcome);
const QUANTITY: f64 = 5.0;
const STRATEGY: &str = "sports_cross_venue_benchmark";
const EPS: f64 = 1e-9;

#[derive(Clone)]
enum Pending {
    Entry { outcome: Outcome, signal_ms: i64 },
    Hedge { first: Fill, first_ms: i64 },
}

#[derive(Default, Serialize)]
struct Results {
    qualified_signals: u64,
    first_legs: u64,
    completed_pairs: u64,
    unhedged_positions: u64,
    completed_pair_edge_usd: f64,
}

struct Benchmark {
    simulator: ExecutionSimulator,
    books: BTreeMap<Instrument, OrderBook>,
    pending: BTreeMap<String, Pending>,
    touched: BTreeSet<String>,
    report: Results,
    delay_ms: u64,
    max_age_ms: u64,
    slippage_bps: f64,
    minimum_edge_usd: f64,
}

impl Benchmark {
    fn quote(
        &self,
        pair: &SportsMarketPair,
        venue: Venue,
        outcome: Outcome,
        now: i64,
    ) -> Option<OrderBook> {
        let market = match venue {
            Venue::Kalshi => &pair.kalshi_market_id,
            Venue::Polymarket => &pair.polymarket_market_id,
        };
        let mut book = self
            .books
            .get(&(venue, market.clone(), outcome))
            .cloned()
            .or_else(|| {
                if venue == Venue::Kalshi {
                    self.books
                        .get(&(venue, market.clone(), outcome.complement()))
                        .map(OrderBook::complement_book)
                } else {
                    None
                }
            })?;
        let age = u64::try_from(now.saturating_sub(book.timestamp_ms)).ok()?;
        if age.saturating_add(self.delay_ms) > self.max_age_ms || book.asks.is_empty() {
            return None;
        }
        for level in &mut book.asks {
            level.price =
                Price::new((level.price.value() * (1.0 + self.slippage_bps / 10_000.0)).min(1.0))
                    .ok()?;
        }
        Some(book)
    }

    fn buy(sim: &mut ExecutionSimulator, book: &OrderBook) -> Option<Fill> {
        let intent = OrderIntent::new(
            STRATEGY,
            book.venue,
            &book.market_id,
            book.outcome,
            OrderSide::Buy,
            QUANTITY,
            None,
            "recorded cross-venue paper leg",
        )
        .ok()?;
        if book.asks.iter().map(|level| level.size).sum::<f64>() + EPS < QUANTITY {
            return None;
        }
        sim.execute(&intent, book).ok().flatten()
    }

    fn preview(
        &self,
        pair: &SportsMarketPair,
        outcome: Outcome,
        now: i64,
    ) -> Option<(ExecutionSimulator, Fill, f64)> {
        let kalshi = self.quote(pair, Venue::Kalshi, outcome, now)?;
        let poly = self.quote(pair, Venue::Polymarket, outcome.complement(), now)?;
        let mut first_sim = self.simulator.clone();
        let first = Self::buy(&mut first_sim, &kalshi)?;
        let second = Self::buy(&mut first_sim.clone(), &poly)?;
        let edge = QUANTITY - cost(&first) - cost(&second);
        (edge >= self.minimum_edge_usd).then_some((first_sim, first, edge))
    }

    fn on_book(&mut self, book: &OrderBook, pairs: &[SportsMarketPair], now: i64) {
        self.books.insert(
            (book.venue, book.market_id.clone(), book.outcome),
            book.clone(),
        );
        self.simulator.update_mark(book);
        if book.venue == Venue::Kalshi {
            self.simulator.update_mark(&book.complement_book());
        }
        let Some(pair) = pairs.iter().find(|pair| {
            pair.outcome_semantics == OutcomeSemantics::TwoWayMatchWinner
                && match book.venue {
                    Venue::Kalshi => pair.kalshi_market_id == book.market_id,
                    Venue::Polymarket => pair.polymarket_market_id == book.market_id,
                }
        }) else {
            return;
        };
        let key = format!("{:?}:{}", pair.sport, pair.event_key);
        if let Some(state) = self.pending.get(&key).cloned() {
            match state {
                Pending::Entry { outcome, signal_ms }
                    if book.venue == Venue::Kalshi && elapsed(now, signal_ms) >= self.delay_ms =>
                {
                    self.pending.remove(&key);
                    if elapsed(now, signal_ms) <= self.max_age_ms {
                        if let Some((next, first, _)) = self.preview(pair, outcome, now) {
                            self.simulator = next;
                            self.report.first_legs += 1;
                            self.touched.insert(key.clone());
                            self.pending.insert(
                                key,
                                Pending::Hedge {
                                    first,
                                    first_ms: now,
                                },
                            );
                        }
                    }
                }
                Pending::Hedge { first, first_ms } => {
                    if elapsed(now, first_ms) > self.max_age_ms {
                        self.pending.remove(&key);
                        self.report.unhedged_positions += 1;
                    } else if book.venue == Venue::Polymarket
                        && book.outcome == first.outcome.complement()
                        && elapsed(now, first_ms) >= self.delay_ms
                    {
                        if let Some(quote) = self.quote(pair, book.venue, book.outcome, now) {
                            let mut next = self.simulator.clone();
                            if let Some(second) = Self::buy(&mut next, &quote) {
                                self.simulator = next;
                                self.report.completed_pairs += 1;
                                self.report.completed_pair_edge_usd +=
                                    QUANTITY - cost(&first) - cost(&second);
                                self.pending.remove(&key);
                            }
                        }
                    }
                }
                _ => {}
            }
        } else if !self.touched.contains(&key) {
            let best = [Outcome::Yes, Outcome::No]
                .into_iter()
                .filter_map(|outcome| {
                    self.preview(pair, outcome, now)
                        .map(|(_, _, edge)| (outcome, edge))
                })
                .max_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((outcome, _)) = best {
                self.report.qualified_signals += 1;
                self.pending.insert(
                    key,
                    Pending::Entry {
                        outcome,
                        signal_ms: now,
                    },
                );
            }
        }
    }

    fn reset(&mut self) {
        self.books.clear();
        self.report.unhedged_positions += self
            .pending
            .values()
            .filter(|order| matches!(order, Pending::Hedge { .. }))
            .count() as u64;
        self.pending.clear();
    }
}

fn elapsed(now: i64, before: i64) -> u64 {
    u64::try_from(now.saturating_sub(before)).unwrap_or_default()
}

fn cost(fill: &Fill) -> f64 {
    fill.notional_usd() + fill.fee_usd
}

pub(crate) fn benchmark(path: &Path, minimum_edge_usd: f64) -> BenchmarkResult<String> {
    if !minimum_edge_usd.is_finite() || minimum_edge_usd <= 0.0 {
        return Err("minimum edge must be positive and finite".into());
    }
    replay(path)?;
    let manifest = read_manifest(path)?;
    let mut pairs = match &manifest.markets {
        Markets::Sports { pairs, .. } | Markets::Nfl { pairs, .. } => pairs.clone(),
        Markets::Manual { .. } => return Err("benchmark requires a recorded sports bundle".into()),
    };
    let mut model = Benchmark {
        simulator: manifest.engine()?.fork_paper_simulator(),
        books: BTreeMap::new(),
        pending: BTreeMap::new(),
        touched: BTreeSet::new(),
        report: Results::default(),
        delay_ms: manifest.delay_ms,
        max_age_ms: manifest.max_quote_age_ms,
        slippage_bps: manifest.slippage_bps,
        minimum_edge_usd,
    };
    let mut restart_at_ms = None;
    let mut running = true;
    let mut halted = false;
    for entry in timeline(path)? {
        let entry = entry?;
        match entry.event {
            Event::MarketsUpdated { pairs: next } => {
                model.reset();
                pairs = next;
            }
            Event::Restart => {
                model.reset();
                restart_at_ms = Some(entry.received_at_ms);
            }
            Event::Control {
                control: ShadowControl::Running { running: value },
            } => {
                running = value;
                model.reset();
            }
            Event::Control {
                control: ShadowControl::KillSwitch { halted: value, .. },
            } => {
                halted = value;
                model.reset();
            }
            Event::Market { event, .. } => match event {
                FeedEvent::OrderBookSnapshot(book)
                    if running
                        && !halted
                        && restart_at_ms.is_none_or(|restart| book.timestamp_ms >= restart) =>
                {
                    model.on_book(&book, &pairs, entry.received_at_ms);
                }
                FeedEvent::Settlement(event) => {
                    model.simulator.settle_market(&event)?;
                }
                _ => {}
            },
            _ => {}
        }
    }
    model.reset();
    let account: serde_json::Value = serde_json::from_str(&recover_run(path)?)?;
    let positions: Vec<strathub_core::Position> =
        serde_json::from_value(account["positions"].clone())?;
    let mean_reversion = positions
        .iter()
        .filter(|p| p.key.strategy_id == "mean_reversion_mm");
    let account = model.simulator.ledger();
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "schema_version": 1,
        "run_id": manifest.run_id,
        "benchmark": model.report,
        "counterfactual_net_pnl_usd": account.equity_usd() - account.initial_cash_usd(),
        "counterfactual_realized_pnl_usd": account.total_realized_pnl_usd(),
        "counterfactual_exposure_usd": account.total_exposure_usd(),
        "recorded_mean_reversion_net_pnl_usd": mean_reversion.clone().map(|p| p.realized_pnl_usd + p.unrealized_pnl()).sum::<f64>(),
        "recorded_mean_reversion_open_contracts": mean_reversion.map(|p| p.quantity).sum::<f64>(),
        "one_attempt_per_game_after_first_fill": true,
        "second_leg_can_fill_at_a_worse_price": true,
        "uses_only_recorded_settlements": true,
        "venue_orders_sent": false,
    }))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use strathub_core::PriceLevel;

    #[test]
    fn benchmark_reports_filled_and_unmatched_legs() {
        let pair: SportsMarketPair = serde_json::from_value(serde_json::json!({
            "event_key":"game", "kickoff_ms":0, "away_team":"NE", "home_team":"KC",
            "kalshi_yes_team":"KC", "kalshi_market_id":"kalshi", "polymarket_market_id":"poly",
            "polymarket_yes_token_id":"1", "polymarket_no_token_id":"2"
        }))
        .unwrap();
        let quote = |venue, id, outcome, timestamp_ms| {
            OrderBook::new(
                venue,
                id,
                outcome,
                timestamp_ms,
                vec![PriceLevel::new(Price::new(0.28).unwrap(), 10.0).unwrap()],
                vec![PriceLevel::new(Price::new(0.30).unwrap(), 10.0).unwrap()],
            )
            .unwrap()
        };
        for finish_hedge in [false, true] {
            let mut model = Benchmark {
                simulator: ExecutionSimulator::new(100.0, 50.0).unwrap(),
                books: BTreeMap::new(),
                pending: BTreeMap::new(),
                touched: BTreeSet::new(),
                report: Results::default(),
                delay_ms: 250,
                max_age_ms: 5_000,
                slippage_bps: 50.0,
                minimum_edge_usd: 0.10,
            };
            let pairs = std::slice::from_ref(&pair);
            model.on_book(
                &quote(Venue::Kalshi, "kalshi", Outcome::Yes, 1_000),
                pairs,
                1_000,
            );
            model.on_book(
                &quote(Venue::Polymarket, "poly", Outcome::No, 1_001),
                pairs,
                1_001,
            );
            model.on_book(
                &quote(Venue::Kalshi, "kalshi", Outcome::Yes, 1_300),
                pairs,
                1_300,
            );
            assert_eq!(model.report.first_legs, 1);
            if finish_hedge {
                model.on_book(
                    &quote(Venue::Polymarket, "poly", Outcome::No, 1_600),
                    pairs,
                    1_600,
                );
                assert!(model.report.completed_pair_edge_usd > 0.0);
            }
            model.reset();
            assert_eq!(model.report.completed_pairs, u64::from(finish_hedge));
            assert_eq!(model.report.unhedged_positions, u64::from(!finish_hedge));
        }
    }
}
