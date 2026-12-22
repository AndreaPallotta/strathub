use crate::shadow_bundle::{read_manifest, read_summary, replay, timeline, Event, Markets};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use strathub_core::{
    ExecutionSimulator, Fill, OrderBook, OrderIntent, OrderSide, Outcome, PositionKey, Price, Venue,
};
use strathub_engine::{runtime::consume_executed_depth, shadow_control::ShadowControl};
use strathub_feeds::FeedEvent;

type ReplayResult<T> = Result<T, Box<dyn std::error::Error>>;
type Instrument = (Venue, String, Outcome);
const EPS: f64 = 1e-9;

#[derive(Serialize)]
struct Exit {
    position: PositionKey,
    signaled_at_ms: i64,
    filled_at_ms: i64,
    contracts: f64,
    exit_vwap: Price,
    modeled_net_profit_usd: f64,
}

struct Pending {
    signaled_at_ms: i64,
    min_profit_usd: f64,
}

#[derive(Default, Serialize)]
struct ResultByStrategy {
    net_pnl_usd: f64,
    realized_pnl_usd: f64,
    open_contracts: f64,
}

fn strategy_totals(simulator: &ExecutionSimulator, strategy: &str) -> ResultByStrategy {
    let mut totals = ResultByStrategy::default();
    for p in simulator.ledger().positions_for_strategy(strategy) {
        totals.realized_pnl_usd += p.realized_pnl_usd;
        totals.net_pnl_usd += p.realized_pnl_usd + p.unrealized_pnl();
        totals.open_contracts += p.quantity;
    }
    totals
}

fn book_for(
    books: &BTreeMap<Instrument, OrderBook>,
    key: &Instrument,
) -> Option<(OrderBook, bool)> {
    if let Some(book) = books.get(key) {
        return Some((book.clone(), false));
    }
    if key.0 == Venue::Kalshi {
        return books
            .get(&(key.0, key.1.clone(), key.2.complement()))
            .map(|book| (book.complement_book(), true));
    }
    None
}

fn consume_book(books: &mut BTreeMap<Instrument, OrderBook>, fill: &Fill) {
    let mut key = (fill.venue, fill.market_id.clone(), fill.outcome);
    if fill.venue == Venue::Kalshi && !books.contains_key(&key) {
        key.2 = key.2.complement();
    }
    if let Some(book) = books.get_mut(&key) {
        consume_executed_depth(book, fill, key.2 != fill.outcome);
    }
}

pub(crate) fn compare(path: &Path, strategy: &str, profit_usd: f64) -> ReplayResult<String> {
    if !profit_usd.is_finite() || profit_usd <= 0.0 {
        return Err("position profit threshold must be positive and finite".into());
    }
    replay(path)?;
    let manifest = read_manifest(path)?;
    let summary = read_summary(path)?.ok_or("bundle summary is missing")?;
    let engine = manifest.engine()?;
    if !engine.strategies().iter().any(|item| item.id == strategy) {
        return Err(format!("strategy {strategy} is absent from the bundle").into());
    }
    let mut sim = engine.fork_paper_simulator();
    let mut baseline = sim.clone();
    let mark_complements = matches!(
        manifest.markets,
        Markets::Nfl {
            fair_value: true,
            ..
        } | Markets::Sports {
            fair_value: true,
            ..
        } | Markets::Sports { in_game: true, .. },
    );
    let mut books = BTreeMap::new();
    let mut pending = BTreeMap::<PositionKey, Pending>::new();
    let mut closed = BTreeSet::new();
    let mut entry_fees = BTreeMap::<PositionKey, f64>::new();
    let mut exits = Vec::new();
    let mut suppressed_fills = 0;
    let mut restart = None;
    let mut running = true;
    let mut enabled = true;
    let mut observe_only = false;
    let mut halted = false;

    for entry in timeline(path)? {
        let entry = entry?;
        let now = entry.received_at_ms;
        let (market, fills) = match entry.event {
            Event::Market { event, fills, .. } if running => (event, fills),
            Event::MarketsUpdated { .. } | Event::Restart => {
                if matches!(entry.event, Event::Restart) {
                    restart = Some(now);
                }
                books.clear();
                pending.clear();
                continue;
            }
            Event::Control { control } => {
                match control {
                    ShadowControl::Running { running: value } => running = value,
                    ShadowControl::Toggle { id, enabled: value } if id == strategy => {
                        enabled = value
                    }
                    ShadowControl::ObserveOnly {
                        id,
                        observe_only: value,
                    } if id == strategy => observe_only = value,
                    ShadowControl::KillSwitch { halted: value, .. } => halted = value,
                    _ => {}
                }
                pending.clear();
                continue;
            }
            _ => continue,
        };
        match &market {
            FeedEvent::Settlement(event) => {
                baseline.settle_market(event)?;
                sim.settle_market(event)?;
            }
            FeedEvent::OrderBookSnapshot(book) => {
                if restart.is_some_and(|cutoff| book.timestamp_ms < cutoff) {
                    continue;
                }
                books.insert(
                    (book.venue, book.market_id.clone(), book.outcome),
                    book.clone(),
                );
                for model in [&mut baseline, &mut sim] {
                    model.update_mark(book);
                    if mark_complements && book.venue == Venue::Kalshi {
                        model.update_mark(&book.complement_book());
                    }
                }
            }
            FeedEvent::TradeTick(_) => {}
        }
        for fill in fills {
            baseline.apply_recorded_fill(&fill)?;
            let key =
                PositionKey::new(&fill.strategy_id, fill.venue, &fill.market_id, fill.outcome);
            if closed.contains(&key) {
                suppressed_fills += 1;
                continue;
            }
            if key.strategy_id == strategy {
                let fees = entry_fees.entry(key.clone()).or_default();
                match fill.side {
                    OrderSide::Buy => *fees += fill.fee_usd,
                    OrderSide::Sell => {
                        let qty = sim
                            .ledger()
                            .position(&key)
                            .map_or(0.0, |position| position.quantity);
                        *fees *= if qty > EPS {
                            ((qty - fill.filled_quantity) / qty).max(0.0)
                        } else {
                            0.0
                        };
                    }
                }
                pending.remove(&key);
            }
            sim.apply_recorded_fill(&fill)?;
            if manifest.shared_execution_depth {
                consume_book(&mut books, &fill);
            }
        }

        if !enabled || observe_only || halted {
            continue;
        }
        let FeedEvent::OrderBookSnapshot(tick) = market else {
            continue;
        };
        let positions: Vec<_> = sim
            .ledger()
            .positions_for_strategy(strategy)
            .into_iter()
            .filter(|p| {
                p.quantity > EPS && p.key.venue == tick.venue && p.key.market_id == tick.market_id
            })
            .cloned()
            .collect();
        for position in positions {
            let key = position.key;
            let instrument = (key.venue, key.market_id.clone(), key.outcome);
            let Some((mut book, complementary)) = book_for(&books, &instrument) else {
                continue;
            };
            if book.timestamp_ms != tick.timestamp_ms
                || (key.outcome != tick.outcome && !complementary)
            {
                continue;
            }
            let age = u64::try_from(now.saturating_sub(book.timestamp_ms)).ok();
            if !age.is_some_and(|age| {
                age.saturating_add(manifest.delay_ms) <= manifest.max_quote_age_ms
            }) {
                pending.remove(&key);
                continue;
            }
            for level in &mut book.bids {
                level.price =
                    Price::new(level.price.value() * (1.0 - manifest.slippage_bps / 10_000.0))?;
            }
            let intent = OrderIntent::new(
                strategy,
                key.venue,
                &key.market_id,
                key.outcome,
                OrderSide::Sell,
                position.quantity,
                None,
                "position profit replay",
            )?;
            let mut candidate = sim.clone();
            if book.bids.is_empty() {
                pending.remove(&key);
                continue;
            }
            let Some(fill) = candidate.execute(&intent, &book)? else {
                continue;
            };
            let net_profit = fill.notional_usd()
                - fill.fee_usd
                - position.cost_basis_usd
                - entry_fees.get(&key).copied().unwrap_or(0.0);
            if fill.filled_quantity + EPS < position.quantity || net_profit + EPS < profit_usd {
                pending.remove(&key);
                continue;
            }
            if pending.get(&key).is_some_and(|signal| {
                now.saturating_sub(signal.signaled_at_ms) as u64 > manifest.max_quote_age_ms
            }) {
                pending.remove(&key);
            }
            let Some(signal) = pending.get(&key) else {
                pending.insert(
                    key,
                    Pending {
                        signaled_at_ms: now,
                        min_profit_usd: net_profit,
                    },
                );
                continue;
            };
            if u64::try_from(now.saturating_sub(signal.signaled_at_ms)).unwrap_or_default()
                < manifest.delay_ms
            {
                continue;
            }
            if net_profit + EPS >= signal.min_profit_usd {
                exits.push(Exit {
                    position: key.clone(),
                    signaled_at_ms: signal.signaled_at_ms,
                    filled_at_ms: now,
                    contracts: fill.filled_quantity,
                    exit_vwap: fill.vwap_price,
                    modeled_net_profit_usd: net_profit,
                });
                closed.insert(key.clone());
                sim = candidate;
                if manifest.shared_execution_depth {
                    consume_book(&mut books, &fill);
                }
            }
            pending.remove(&key);
        }
    }
    let ledger = baseline.ledger();
    if (ledger.equity_usd() - ledger.initial_cash_usd() - summary.total_pnl_usd).abs() > 1e-8 {
        return Err("position replay baseline did not reconcile".into());
    }
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "schema_version": 1,
        "run_id": manifest.run_id,
        "strategy_id": strategy,
        "modeled_position_profit_threshold_usd": profit_usd,
        "recorded": strategy_totals(&baseline, strategy),
        "counterfactual": strategy_totals(&sim, strategy),
        "exits": exits,
        "later_fills_suppressed_for_exited_positions": suppressed_fills,
        "models_new_entries_after_exit": false,
        "venue_orders_sent": false,
    }))?)
}
