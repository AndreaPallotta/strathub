use crate::shadow_bundle::{
    read_manifest, read_summary, recover_run, timeline, Event, Manifest, Markets,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
use strathub_core::{
    ExecutionSimulator, Fill, OrderBook, OrderIntent, OrderSide, Outcome, Price, SettlementEvent,
    Venue,
};
use strathub_engine::{
    runtime::consume_executed_depth, shadow_control::ShadowControl, ExecutionReport,
};
use strathub_feeds::{FeedEvent, OutcomeSemantics, SportsMarketPair};

type BenchmarkResult<T> = Result<T, Box<dyn std::error::Error>>;
type Instrument = (Venue, String, Outcome);
const QUANTITY: f64 = 5.0;
const STRATEGY: &str = "sports_cross_venue_benchmark";
const EPS: f64 = 1e-9;

#[derive(Clone)]
enum Pending {
    Entry {
        outcome: Outcome,
        signal_ms: i64,
    },
    Hedge {
        first: Fill,
        first_ms: i64,
        hedged: f64,
        hedge_cost_usd: f64,
    },
}

#[derive(Default, Serialize)]
struct Results {
    qualified_signals: u64,
    first_legs: u64,
    rejected_first_legs: u64,
    expired_entry_signals: u64,
    partial_first_legs: u64,
    hedge_fills: u64,
    rejected_hedge_attempts: u64,
    partial_hedge_fills: u64,
    competing_fills_consumed: u64,
    competing_fills_without_matching_book: u64,
    completed_pairs: u64,
    unhedged_positions: u64,
    unhedged_contracts: f64,
    unhedged_entry_cost_usd: f64,
    completed_pair_edge_usd: f64,
}

struct Benchmark {
    simulator: ExecutionSimulator,
    books: BTreeMap<Instrument, OrderBook>,
    pending: BTreeMap<String, Pending>,
    touched: BTreeSet<String>,
    settled: BTreeSet<(Venue, String)>,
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
        let market = pair.market_id(venue)?;
        let mut book = self
            .books
            .get(&(venue, market.to_owned(), outcome))
            .cloned()
            .or_else(|| {
                if venue == Venue::Kalshi {
                    self.books
                        .get(&(venue, market.to_owned(), outcome.complement()))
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

    fn buy(sim: &mut ExecutionSimulator, book: &OrderBook, quantity: f64) -> Option<Fill> {
        let intent = OrderIntent::new(
            STRATEGY,
            book.venue,
            &book.market_id,
            book.outcome,
            OrderSide::Buy,
            quantity,
            None,
            "recorded cross-venue paper leg",
        )
        .ok()?;
        sim.execute(&intent, book).ok().flatten()
    }

    fn preview(
        &self,
        pair: &SportsMarketPair,
        outcome: Outcome,
        now: i64,
        require_full_first_leg: bool,
    ) -> Option<(ExecutionSimulator, Fill, f64)> {
        let kalshi = self.quote(pair, Venue::Kalshi, outcome, now)?;
        let poly = self.quote(pair, Venue::Polymarket, outcome.complement(), now)?;
        let mut first_sim = self.simulator.clone();
        let first = Self::buy(&mut first_sim, &kalshi, QUANTITY)?;
        if require_full_first_leg && first.filled_quantity + EPS < QUANTITY {
            return None;
        }
        let quantity = first.filled_quantity;
        let second = Self::buy(&mut first_sim.clone(), &poly, quantity)?;
        let edge = quantity - cost(&first) - cost(&second);
        (second.filled_quantity + EPS >= quantity
            && edge >= self.minimum_edge_usd * quantity / QUANTITY)
            .then_some((first_sim, first, edge))
    }

    fn publish_book(&mut self, book: &OrderBook) {
        self.books.insert(
            (book.venue, book.market_id.clone(), book.outcome),
            book.clone(),
        );
        self.simulator.update_mark(book);
        if book.venue == Venue::Kalshi {
            self.simulator.update_mark(&book.complement_book());
        }
    }

    fn consume_competing_depth(
        &mut self,
        fills: &[Fill],
        reports: Option<&[ExecutionReport]>,
    ) -> BenchmarkResult<()> {
        let mut reported_fills = reports
            .into_iter()
            .flatten()
            .filter(|report| report.filled_quantity > 0.0);
        let mut matched = 0;
        for (fill, report) in fills.iter().zip(reported_fills.by_ref()) {
            if fill.strategy_id != report.strategy_id
                || fill.venue != report.venue
                || fill.market_id != report.market_id
                || fill.outcome != report.outcome
                || fill.side != report.side
                || fill.filled_quantity != report.filled_quantity
            {
                return Err("recorded competing fill did not match its routing report".into());
            }
            matched += 1;
            let source_outcome = if report.complementary_book {
                fill.outcome.complement()
            } else {
                fill.outcome
            };
            let key = (fill.venue, fill.market_id.clone(), source_outcome);
            if let Some(book) = self
                .books
                .get_mut(&key)
                .filter(|book| Some(book.timestamp_ms) == report.quote_timestamp_ms)
            {
                consume_executed_depth(book, fill, report.complementary_book);
                self.report.competing_fills_consumed += 1;
            } else {
                self.report.competing_fills_without_matching_book += 1;
            }
        }
        if matched != fills.len() || reported_fills.next().is_some() {
            return Err("competing fills need matching execution reports".into());
        }
        Ok(())
    }

    fn consume_benchmark_depth(&mut self, fill: &Fill) {
        let mut key = (fill.venue, fill.market_id.clone(), fill.outcome);
        let complementary = fill.venue == Venue::Kalshi && !self.books.contains_key(&key);
        if complementary {
            key.2 = fill.outcome.complement();
        }
        if let Some(book) = self.books.get_mut(&key) {
            consume_executed_depth(book, fill, complementary);
        }
    }

    fn advance(&mut self, book: &OrderBook, pairs: &[SportsMarketPair], now: i64) {
        let mut candidates = pairs.iter().filter(|pair| {
            pair.outcome_semantics == OutcomeSemantics::TwoWayMatchWinner
                && pair.polymarket.is_some()
                && pair.market_id(book.venue) == Some(book.market_id.as_str())
                && pair
                    .venue_markets()
                    .all(|(venue, market)| !self.settled.contains(&(venue, market.to_owned())))
        });
        let (Some(pair), None) = (candidates.next(), candidates.next()) else {
            return;
        };
        let key = pair_key(pair);
        if let Some(state) = self.pending.get(&key).cloned() {
            match state {
                Pending::Entry { outcome, signal_ms }
                    if book.venue == Venue::Kalshi && elapsed(now, signal_ms) >= self.delay_ms =>
                {
                    self.pending.remove(&key);
                    let attempt = (elapsed(now, signal_ms) <= self.max_age_ms)
                        .then(|| self.preview(pair, outcome, now, false))
                        .flatten();
                    if let Some((next, first, _)) = attempt {
                        self.simulator = next;
                        self.consume_benchmark_depth(&first);
                        self.report.first_legs += 1;
                        self.report.partial_first_legs +=
                            u64::from(first.filled_quantity + EPS < QUANTITY);
                        self.touched.insert(key.clone());
                        self.pending.insert(
                            key,
                            Pending::Hedge {
                                first,
                                first_ms: now,
                                hedged: 0.0,
                                hedge_cost_usd: 0.0,
                            },
                        );
                    } else {
                        self.report.rejected_first_legs += 1;
                    }
                }
                Pending::Hedge {
                    first,
                    first_ms,
                    hedged,
                    hedge_cost_usd,
                } => {
                    if elapsed(now, first_ms) > self.max_age_ms {
                        self.pending.remove(&key);
                        self.record_unmatched(&first, hedged);
                    } else if book.venue == Venue::Polymarket
                        && book.outcome == first.outcome.complement()
                        && elapsed(now, first_ms) >= self.delay_ms
                    {
                        self.try_hedge(
                            key,
                            pair,
                            book.outcome,
                            now,
                            Pending::Hedge {
                                first,
                                first_ms,
                                hedged,
                                hedge_cost_usd,
                            },
                        );
                    }
                }
                _ => {}
            }
        } else if !self.touched.contains(&key) {
            let best = [Outcome::Yes, Outcome::No]
                .into_iter()
                .filter_map(|outcome| {
                    self.preview(pair, outcome, now, true)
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

    fn try_hedge(
        &mut self,
        key: String,
        pair: &SportsMarketPair,
        outcome: Outcome,
        now: i64,
        pending: Pending,
    ) {
        let Pending::Hedge {
            first,
            first_ms,
            hedged,
            hedge_cost_usd,
        } = pending
        else {
            return;
        };
        let remaining = first.filled_quantity - hedged;
        let Some(second) = self
            .quote(pair, Venue::Polymarket, outcome, now)
            .and_then(|quote| Self::buy(&mut self.simulator, &quote, remaining))
        else {
            self.report.rejected_hedge_attempts += 1;
            return;
        };
        self.consume_benchmark_depth(&second);
        self.report.hedge_fills += 1;
        let hedged = hedged + second.filled_quantity;
        let hedge_cost_usd = hedge_cost_usd + cost(&second);
        if first.filled_quantity - hedged <= EPS {
            self.pending.remove(&key);
            self.report.completed_pairs += 1;
            self.report.completed_pair_edge_usd +=
                first.filled_quantity - cost(&first) - hedge_cost_usd;
        } else {
            self.report.partial_hedge_fills += 1;
            self.pending.insert(
                key,
                Pending::Hedge {
                    first,
                    first_ms,
                    hedged,
                    hedge_cost_usd,
                },
            );
        }
    }

    fn record_unmatched(&mut self, first: &Fill, hedged: f64) {
        let remaining = first.filled_quantity - hedged;
        self.report.unhedged_positions += 1;
        self.report.unhedged_contracts += remaining;
        self.report.unhedged_entry_cost_usd += cost(first) * remaining / first.filled_quantity;
    }

    fn settle(
        &mut self,
        event: &SettlementEvent,
        pairs: &[SportsMarketPair],
    ) -> BenchmarkResult<()> {
        self.settled.insert((event.venue, event.market_id.clone()));
        for pair in pairs
            .iter()
            .filter(|pair| pair.market_id(event.venue) == Some(&event.market_id))
        {
            if let Some(order) = self.pending.remove(&pair_key(pair)) {
                self.expire(order);
            }
        }
        self.simulator.settle_market(event)?;
        Ok(())
    }

    fn expire(&mut self, order: Pending) {
        match order {
            Pending::Entry { .. } => self.report.expired_entry_signals += 1,
            Pending::Hedge { first, hedged, .. } => self.record_unmatched(&first, hedged),
        }
    }

    fn reset(&mut self) {
        self.books.clear();
        for order in std::mem::take(&mut self.pending).into_values() {
            self.expire(order);
        }
    }
}

fn pair_key(pair: &SportsMarketPair) -> String {
    format!("{:?}:{}", pair.sport, pair.event_key)
}

fn elapsed(now: i64, before: i64) -> u64 {
    u64::try_from(now.saturating_sub(before)).unwrap_or_default()
}

fn cost(fill: &Fill) -> f64 {
    fill.notional_usd() + fill.fee_usd
}

pub(crate) fn benchmark(
    path: &Path,
    comparison_paths: &[PathBuf],
    minimum_edge_usd: f64,
    share_recorded_depth: bool,
) -> BenchmarkResult<String> {
    if !minimum_edge_usd.is_finite() || minimum_edge_usd <= 0.0 {
        return Err("minimum edge must be positive and finite".into());
    }
    let reference = read_manifest(path)?;
    let assumptions = assumptions(&reference);
    let mut report = benchmark_run(path, &reference, minimum_edge_usd, share_recorded_depth)?;
    if !comparison_paths.is_empty() {
        let mut comparisons = BTreeMap::new();
        for path in comparison_paths {
            let manifest = read_manifest(path)?;
            if manifest.run_id == reference.run_id || comparisons.contains_key(&manifest.run_id) {
                return Err(format!("duplicate benchmark run {}", manifest.run_id).into());
            }
            if assumptions != self::assumptions(&manifest) {
                return Err(
                    format!("execution assumptions differ for run {}", manifest.run_id).into(),
                );
            }
            let outcome = benchmark_run(path, &manifest, minimum_edge_usd, share_recorded_depth)?;
            comparisons.insert(manifest.run_id, outcome);
        }
        report["comparison_runs"] = json!(comparisons);
    }
    Ok(serde_json::to_string_pretty(&report)?)
}

fn assumptions(manifest: &Manifest) -> Value {
    json!({
        "engine_version": manifest.engine_version,
        "git_revision": manifest.git_revision,
        "delay_ms": manifest.delay_ms,
        "polymarket_depth_sample_ms": manifest.polymarket_depth_sample_ms,
        "max_quote_age_ms": manifest.max_quote_age_ms,
        "slippage_bps": manifest.slippage_bps,
        "initial_cash_usd": manifest.initial_cash_usd,
        "max_exposure_usd": manifest.max_exposure_usd,
        "recorded_shared_depth": manifest.shared_execution_depth,
        "risk_limits": manifest.risk_limits,
        "max_drawdown_pct": manifest.max_drawdown_pct,
    })
}

fn benchmark_run(
    path: &Path,
    manifest: &Manifest,
    minimum_edge_usd: f64,
    share_recorded_depth: bool,
) -> BenchmarkResult<Value> {
    let summary = read_summary(path)?.ok_or("benchmark requires an ended bundle with summary")?;
    if share_recorded_depth && !manifest.shared_execution_depth {
        return Err("recorded competition requires a capture with shared depth enabled".into());
    }
    let account: Value = serde_json::from_str(&recover_run(path)?)?;
    let mut pairs = match &manifest.markets {
        Markets::Sports { pairs, .. } | Markets::Nfl { pairs, .. } => pairs.clone(),
        Markets::Manual { .. } => return Err("benchmark requires a recorded sports bundle".into()),
    };
    let mut model = Benchmark {
        simulator: manifest.engine()?.fork_paper_simulator(),
        books: BTreeMap::new(),
        pending: BTreeMap::new(),
        touched: BTreeSet::new(),
        settled: BTreeSet::new(),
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
            Event::Gap { source } if source == crate::shadow_bundle::POLYMARKET_RESET => {
                // Every candidate here needs both venues and a continuous pair.
                model.reset();
            }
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
            Event::Market {
                event,
                fills,
                execution_reports,
                ..
            } => match event {
                FeedEvent::OrderBookSnapshot(book) => {
                    let eligible = running
                        && !halted
                        && restart_at_ms.is_none_or(|restart| book.timestamp_ms >= restart);
                    if eligible {
                        model.publish_book(&book);
                    }
                    if share_recorded_depth {
                        model.consume_competing_depth(&fills, execution_reports.as_deref())?;
                    }
                    if eligible {
                        model.advance(&book, &pairs, entry.received_at_ms);
                    }
                }
                FeedEvent::Settlement(event) => {
                    model.settle(&event, &pairs)?;
                }
                FeedEvent::TradeTick(_) if share_recorded_depth => {
                    model.consume_competing_depth(&fills, execution_reports.as_deref())?;
                }
                _ => {}
            },
            _ => {}
        }
    }
    model.reset();
    let positions: Vec<strathub_core::Position> =
        serde_json::from_value(account["positions"].clone())?;
    let mean_reversion = positions
        .iter()
        .filter(|p| p.key.strategy_id == "mean_reversion_mm");
    let account = model.simulator.ledger();
    Ok(json!({
        "schema_version": 1,
        "run_id": manifest.run_id,
        "session_status": summary.status,
        "execution_assumptions": assumptions(manifest),
        "minimum_edge_usd_at_full_size": minimum_edge_usd,
        "recorded_demand_priority": share_recorded_depth,
        "full_first_leg_required_at_signal": true,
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
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use strathub_core::PriceLevel;

    fn on_book(model: &mut Benchmark, book: &OrderBook, pairs: &[SportsMarketPair], now: i64) {
        model.publish_book(book);
        model.advance(book, pairs, now);
    }

    #[test]
    fn benchmark_reports_filled_and_unmatched_legs() {
        let pair: SportsMarketPair = serde_json::from_value(serde_json::json!({
            "event_key":"game", "kickoff_ms":0, "away_team":"NE", "home_team":"KC",
            "kalshi_yes_team":"KC", "kalshi_market_id":"kalshi", "polymarket_market_id":"poly",
            "polymarket_yes_token_id":"1", "polymarket_no_token_id":"2"
        }))
        .unwrap();
        let quote = |venue, id, outcome, timestamp_ms, size| {
            OrderBook::new(
                venue,
                id,
                outcome,
                timestamp_ms,
                vec![PriceLevel::new(Price::new(0.28).unwrap(), size).unwrap()],
                vec![PriceLevel::new(Price::new(0.30).unwrap(), size).unwrap()],
            )
            .unwrap()
        };
        for (first_size, hedge_size) in [(10.0, 0.0), (10.0, 2.0), (3.0, 10.0)] {
            let mut model = Benchmark {
                simulator: ExecutionSimulator::new(100.0, 50.0).unwrap(),
                books: BTreeMap::new(),
                pending: BTreeMap::new(),
                touched: BTreeSet::new(),
                settled: BTreeSet::new(),
                report: Results::default(),
                delay_ms: 250,
                max_age_ms: 5_000,
                slippage_bps: 50.0,
                minimum_edge_usd: 0.10,
            };
            let pairs = std::slice::from_ref(&pair);
            on_book(
                &mut model,
                &quote(Venue::Kalshi, "kalshi", Outcome::Yes, 1_000, 10.0),
                pairs,
                1_000,
            );
            on_book(
                &mut model,
                &quote(Venue::Polymarket, "poly", Outcome::No, 1_001, 10.0),
                pairs,
                1_001,
            );
            on_book(
                &mut model,
                &quote(Venue::Kalshi, "kalshi", Outcome::Yes, 1_300, first_size),
                pairs,
                1_300,
            );
            assert_eq!(model.report.first_legs, 1);
            assert_eq!(
                model.report.partial_first_legs,
                u64::from(first_size < QUANTITY)
            );
            if hedge_size > 0.0 {
                let book = quote(
                    Venue::Polymarket,
                    "poly",
                    Outcome::No,
                    1_600,
                    hedge_size + 1.0,
                );
                model.publish_book(&book);
                let mut recorded_sim = model.simulator.clone();
                let mut competing = Benchmark::buy(&mut recorded_sim, &book, 1.0).unwrap();
                competing.strategy_id = "recorded_strategy".to_string();
                let report = ExecutionReport {
                    feed_event_index: 4,
                    strategy_id: competing.strategy_id.clone(),
                    venue: book.venue,
                    market_id: book.market_id.clone(),
                    outcome: book.outcome,
                    side: OrderSide::Buy,
                    requested_quantity: 1.0,
                    filled_quantity: 1.0,
                    vwap_price: Some(0.30),
                    status: "filled".into(),
                    rejection_reason: None,
                    quote_age_ms: 0,
                    quote_timestamp_ms: Some(book.timestamp_ms),
                    complementary_book: false,
                    intent_reason: String::new(),
                    latency_ms: 0,
                    exposure_after_usd: 0.30,
                };
                model
                    .consume_competing_depth(&[competing], Some(&[report]))
                    .unwrap();
                model.advance(&book, pairs, 1_600);
                assert_eq!(model.report.competing_fills_consumed, 1);
            }
            model.reset();
            let unmatched = (QUANTITY.min(first_size) - hedge_size).max(0.0);
            assert_eq!(
                model.report.partial_hedge_fills,
                u64::from(hedge_size == 2.0)
            );
            assert_eq!(model.report.completed_pairs, u64::from(unmatched == 0.0));
            assert_eq!(model.report.unhedged_contracts, unmatched);
            assert_eq!(model.report.unhedged_positions, u64::from(unmatched > 0.0));
        }
    }
}
