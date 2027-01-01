use crate::shadow_bundle::{read_manifest, read_summary, replay, timeline, Entry, Event, Markets};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::Path;
use strathub_core::{
    ExecutionSimulator, Fill, OrderBook, OrderIntent, OrderSide, Outcome, Price, Venue,
};
use strathub_engine::runtime::consume_executed_depth;
use strathub_feeds::FeedEvent;

type Instrument = (Venue, String, Outcome);

#[derive(Clone, Copy, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ComparePolicy {
    Hold,
    EdgeTriggered {
        profit_threshold_usd: f64,
    },
    Cutoff {
        seconds_before_end: u64,
        timestamp_ms: i64,
    },
}

#[derive(Serialize)]
pub(crate) struct ComparisonReport {
    pub schema_version: u32,
    pub run_id: String,
    pub session_finished_at_ms: i64,
    pub same_recorded_inputs_until_exit: bool,
    pub entries_suppressed_after_exit: bool,
    pub venue_orders_sent: bool,
    pub assumptions: ComparisonAssumptions,
    pub policies: Vec<PolicyResult>,
}

#[derive(Serialize)]
pub(crate) struct ComparisonAssumptions {
    execution_delay_ms: u64,
    max_quote_age_ms: u64,
    slippage_bps: f64,
}

#[derive(Serialize)]
pub(crate) struct PolicyResult {
    policy: ComparePolicy,
    exit_triggered: bool,
    exit_time_ms: Option<i64>,
    closed_contracts: f64,
    final_pnl_usd: f64,
    realized_pnl_usd: f64,
    unrealized_pnl_usd: f64,
    exit_proceeds_usd: f64,
    net_exit_proceeds_usd: f64,
    exit_fees_usd: f64,
    total_fees_usd: f64,
    slippage_cost_usd: f64,
    unsold_contracts: f64,
    unsold_mark_value_usd: f64,
}

struct PolicyRun {
    policy: ComparePolicy,
    simulator: ExecutionSimulator,
    entries_enabled: bool,
    exit_time_ms: Option<i64>,
    previous_close_pnl: Option<f64>,
    exit_contracts: f64,
    exit_proceeds_usd: f64,
    exit_fees_usd: f64,
    exit_slippage_usd: f64,
}

struct ExitExecution {
    contracts: f64,
    proceeds_usd: f64,
    fees_usd: f64,
    slippage_usd: f64,
}

pub(crate) fn compare(
    path: &Path,
    edge_profit_usd: f64,
    cutoff_seconds_before_end: u64,
) -> Result<ComparisonReport, Box<dyn std::error::Error>> {
    if !edge_profit_usd.is_finite() {
        return Err("edge profit threshold must be finite".into());
    }
    // Validate that the bundle replays before comparing policies on its captured inputs.
    replay(path)?;
    let manifest = read_manifest(path)?;
    let summary = read_summary(path)?.ok_or("bundle is incomplete: summary.json is missing")?;
    let cutoff_ms = summary.finished_at_ms.saturating_sub(
        i64::try_from(cutoff_seconds_before_end.saturating_mul(1_000)).unwrap_or(i64::MAX),
    );
    let simulator = manifest.engine()?.fork_paper_simulator();
    let mark_complements = matches!(
        &manifest.markets,
        Markets::Nfl {
            fair_value: true,
            ..
        } | Markets::Sports {
            fair_value: true,
            ..
        } | Markets::Sports { in_game: true, .. }
    );
    let mut policies = vec![
        PolicyRun::new(ComparePolicy::Hold, simulator.clone()),
        PolicyRun::new(
            ComparePolicy::EdgeTriggered {
                profit_threshold_usd: edge_profit_usd,
            },
            simulator.clone(),
        ),
        PolicyRun::new(
            ComparePolicy::Cutoff {
                seconds_before_end: cutoff_seconds_before_end,
                timestamp_ms: cutoff_ms,
            },
            simulator.clone(),
        ),
    ];
    let mut execution_books = BTreeMap::new();
    let mut restart_at_ms = None;
    let mut running = true;

    for entry in timeline(path)? {
        let Entry {
            received_at_ms,
            event,
            ..
        } = entry?;
        match event {
            Event::Control {
                control:
                    strathub_engine::shadow_control::ShadowControl::Running { running: new_state },
            } => {
                running = new_state;
            }
            Event::MarketsUpdated { .. } => execution_books.clear(),
            Event::Gap { source } if source == crate::shadow_bundle::POLYMARKET_RESET => {
                execution_books.retain(|(venue, _, _), _| *venue != Venue::Polymarket);
            }
            Event::Restart => {
                execution_books.clear();
                restart_at_ms = Some(received_at_ms);
            }
            Event::Market { event, fills, .. } => {
                if !running
                    || matches!(&event, FeedEvent::OrderBookSnapshot(book)
                    if restart_at_ms.is_some_and(|restart| book.timestamp_ms < restart))
                {
                    continue;
                }
                update_books_and_marks(
                    &event,
                    &mut execution_books,
                    &mut policies,
                    mark_complements,
                );
                for policy in &mut policies {
                    let cutoff_due = matches!(
                        policy.policy,
                        ComparePolicy::Cutoff { timestamp_ms, .. }
                            if received_at_ms >= timestamp_ms
                    );
                    match &event {
                        FeedEvent::Settlement(settlement) => {
                            policy.simulator.settle_market(settlement)?;
                        }
                        _ if policy.entries_enabled && !cutoff_due => {
                            for fill in &fills {
                                policy.simulator.apply_recorded_fill(fill)?;
                            }
                        }
                        _ => {}
                    }
                    if cutoff_due && policy.entries_enabled {
                        let execution = execute_close(
                            &mut policy.simulator,
                            &execution_books,
                            received_at_ms,
                            manifest.delay_ms,
                            manifest.max_quote_age_ms,
                            manifest.slippage_bps,
                        )?;
                        policy.record_exit(received_at_ms, execution);
                    }
                }
                if manifest.shared_execution_depth {
                    for fill in &fills {
                        consume_recorded_depth(&mut execution_books, fill);
                    }
                }
            }
            Event::Exit { sample } => {
                for policy in &mut policies {
                    let should_exit = match policy.policy {
                        ComparePolicy::Hold => false,
                        ComparePolicy::EdgeTriggered {
                            profit_threshold_usd,
                        } => {
                            let current = sample.full_close_pnl_usd;
                            let has_inventory = policy
                                .simulator
                                .ledger()
                                .all_positions()
                                .iter()
                                .any(|position| position.quantity > 1e-9);
                            let crossed_up = current.is_some_and(|pnl| {
                                pnl > profit_threshold_usd
                                    && policy
                                        .previous_close_pnl
                                        .is_none_or(|previous| previous <= profit_threshold_usd)
                            });
                            policy.previous_close_pnl = current;
                            has_inventory && crossed_up
                        }
                        ComparePolicy::Cutoff { timestamp_ms, .. } => {
                            sample.timestamp_ms >= timestamp_ms
                        }
                    };
                    if should_exit && policy.entries_enabled {
                        let execution = execute_close(
                            &mut policy.simulator,
                            &execution_books,
                            sample.timestamp_ms,
                            manifest.delay_ms,
                            manifest.max_quote_age_ms,
                            manifest.slippage_bps,
                        )?;
                        policy.record_exit(sample.timestamp_ms, execution);
                    }
                }
            }
            _ => {}
        }
    }

    for policy in &mut policies {
        if matches!(policy.policy, ComparePolicy::Cutoff { .. }) && policy.entries_enabled {
            let execution = execute_close(
                &mut policy.simulator,
                &execution_books,
                summary.finished_at_ms,
                manifest.delay_ms,
                manifest.max_quote_age_ms,
                manifest.slippage_bps,
            )?;
            policy.record_exit(summary.finished_at_ms, execution);
        }
    }

    let hold = policies[0].simulator.ledger();
    let hold_pnl = hold.equity_usd() - hold.initial_cash_usd();
    if (hold_pnl - summary.total_pnl_usd).abs() > 1e-8
        || (hold.total_fees_usd() - summary.fees_usd).abs() > 1e-8
    {
        return Err("recorded hold accounting differs from the original run".into());
    }

    let results = policies
        .iter()
        .map(|policy| {
            let ledger = policy.simulator.ledger();
            let positions = ledger.all_positions();
            let unsold_contracts: f64 = positions.iter().map(|position| position.quantity).sum();
            let unsold_mark_value: f64 = positions
                .iter()
                .map(|position| position.market_value())
                .sum();
            PolicyResult {
                policy: policy.policy,
                exit_triggered: policy.exit_time_ms.is_some(),
                exit_time_ms: policy.exit_time_ms,
                closed_contracts: policy.exit_contracts,
                final_pnl_usd: ledger.equity_usd() - ledger.initial_cash_usd(),
                realized_pnl_usd: ledger.total_realized_pnl_usd(),
                unrealized_pnl_usd: ledger.total_unrealized_pnl_usd(),
                exit_proceeds_usd: policy.exit_proceeds_usd,
                net_exit_proceeds_usd: policy.exit_proceeds_usd - policy.exit_fees_usd,
                exit_fees_usd: policy.exit_fees_usd,
                total_fees_usd: ledger.total_fees_usd(),
                slippage_cost_usd: policy.exit_slippage_usd,
                unsold_contracts,
                unsold_mark_value_usd: unsold_mark_value,
            }
        })
        .collect();
    Ok(ComparisonReport {
        schema_version: 1,
        run_id: manifest.run_id,
        session_finished_at_ms: summary.finished_at_ms,
        same_recorded_inputs_until_exit: true,
        entries_suppressed_after_exit: true,
        venue_orders_sent: false,
        assumptions: ComparisonAssumptions {
            execution_delay_ms: manifest.delay_ms,
            max_quote_age_ms: manifest.max_quote_age_ms,
            slippage_bps: manifest.slippage_bps,
        },
        policies: results,
    })
}

impl PolicyRun {
    fn new(policy: ComparePolicy, simulator: ExecutionSimulator) -> Self {
        Self {
            policy,
            simulator,
            entries_enabled: true,
            exit_time_ms: None,
            previous_close_pnl: None,
            exit_contracts: 0.0,
            exit_proceeds_usd: 0.0,
            exit_fees_usd: 0.0,
            exit_slippage_usd: 0.0,
        }
    }

    fn record_exit(&mut self, timestamp_ms: i64, execution: ExitExecution) {
        self.exit_time_ms = Some(timestamp_ms);
        self.exit_contracts += execution.contracts;
        self.exit_proceeds_usd += execution.proceeds_usd;
        self.exit_fees_usd += execution.fees_usd;
        self.exit_slippage_usd += execution.slippage_usd;
        self.entries_enabled = false;
    }
}

fn update_books_and_marks(
    event: &FeedEvent,
    execution_books: &mut BTreeMap<Instrument, OrderBook>,
    policies: &mut [PolicyRun],
    mark_complements: bool,
) {
    if let FeedEvent::OrderBookSnapshot(book) = event {
        execution_books.insert(
            (book.venue, book.market_id.clone(), book.outcome),
            book.clone(),
        );
        let complement =
            (mark_complements && book.venue == Venue::Kalshi).then(|| book.complement_book());
        for policy in policies {
            policy.simulator.update_mark(book);
            if let Some(complement) = &complement {
                policy.simulator.update_mark(complement);
            }
        }
    }
}

fn consume_recorded_depth(books: &mut BTreeMap<Instrument, OrderBook>, fill: &Fill) {
    let mut key = (fill.venue, fill.market_id.clone(), fill.outcome);
    if !books.contains_key(&key) {
        key.2 = fill.outcome.complement();
    }
    if let Some(book) = books.get_mut(&key) {
        consume_executed_depth(book, fill, key.2 != fill.outcome);
    }
}

fn execute_close(
    simulator: &mut ExecutionSimulator,
    latest_books: &BTreeMap<Instrument, OrderBook>,
    timestamp_ms: i64,
    execution_delay_ms: u64,
    max_quote_age_ms: u64,
    slippage_bps: f64,
) -> Result<ExitExecution, Box<dyn std::error::Error>> {
    let positions = simulator
        .ledger()
        .all_positions()
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();
    let slippage_multiplier = (1.0 - slippage_bps / 10_000.0).clamp(0.0, 1.0);
    let mut raw_books = latest_books.clone();
    for ((venue, market, outcome), book) in latest_books {
        if *venue == Venue::Kalshi {
            raw_books
                .entry((*venue, market.clone(), outcome.complement()))
                .or_insert_with(|| book.complement_book());
        }
    }
    let mut execution_books = raw_books.clone();
    for book in execution_books.values_mut() {
        for level in &mut book.bids {
            level.price = Price::new(level.price.value() * slippage_multiplier)?;
        }
    }
    let mut result = ExitExecution {
        contracts: 0.0,
        proceeds_usd: 0.0,
        fees_usd: 0.0,
        slippage_usd: 0.0,
    };
    for position in positions {
        if position.quantity <= 1e-9 {
            continue;
        }
        let key = (
            position.key.venue,
            position.key.market_id.clone(),
            position.key.outcome,
        );
        let Some(book) = execution_books.get_mut(&key) else {
            continue;
        };
        let fresh = timestamp_ms
            .checked_sub(book.timestamp_ms)
            .and_then(|age| u64::try_from(age).ok())
            .is_some_and(|age| age.saturating_add(execution_delay_ms) <= max_quote_age_ms);
        if !fresh || book.bids.is_empty() {
            continue;
        }
        let raw_book = raw_books.get(&key).ok_or("exit book disappeared")?;
        let intent = OrderIntent::new(
            position.key.strategy_id,
            position.key.venue,
            position.key.market_id,
            position.key.outcome,
            OrderSide::Sell,
            position.quantity,
            None,
            "counterfactual paper exit",
        )?;
        if let Some(fill) = simulator.execute(&intent, book)? {
            let mut remaining = fill.filled_quantity;
            let mut raw_proceeds = 0.0;
            for level in &raw_book.bids {
                let quantity = level.size.min(remaining);
                raw_proceeds += level.price.value() * quantity;
                remaining -= quantity;
                if remaining <= 1e-9 {
                    break;
                }
            }
            result.slippage_usd += (raw_proceeds - fill.notional_usd()).max(0.0);
            result.contracts += fill.filled_quantity;
            result.proceeds_usd += fill.notional_usd();
            result.fees_usd += fill.fee_usd;
            consume_executed_depth(book, &fill, false);
        }
    }
    Ok(result)
}
