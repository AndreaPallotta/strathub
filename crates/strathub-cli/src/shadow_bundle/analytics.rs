use super::{
    completed_summary, read_manifest, replay_timeline, timeline, BundleResult, Event, Markets,
};
use serde::Serialize;
use std::{collections::BTreeMap, path::Path};
use strathub_core::{
    AccountLedger, ExecutionSimulator, Fill, OrderSide, Outcome, PositionKey, Venue,
};
use strathub_engine::types::ExecutionReport;
use strathub_feeds::{FeedEvent, SportsMarketPair};

#[derive(Default, Serialize)]
struct Execution {
    market_entries_with_reports: u64,
    market_entries_missing_reports: u64,
    decisions_by_status: BTreeMap<String, u64>,
    risk_blocks_by_limit: BTreeMap<&'static str, u64>,
    attempted_execution: u64,
    orders_with_fills: u64,
    partial_fills: u64,
    rejected: u64,
    quote_samples: u64,
    quote_age_total_ms: u128,
    processing_time_total_ms: u128,
}

impl Execution {
    fn observe(&mut self, reports: Option<Vec<ExecutionReport>>) {
        let Some(reports) = reports else {
            self.market_entries_missing_reports += 1;
            return;
        };
        self.market_entries_with_reports += 1;
        for report in reports {
            let status = report.status.as_str();
            if matches!(status, "filled" | "partial_fill" | "rejected" | "no_fill") {
                self.attempted_execution += 1;
                self.processing_time_total_ms += u128::from(report.latency_ms);
            }
            if report.quote_timestamp_ms.is_some() {
                self.quote_samples += 1;
                self.quote_age_total_ms += u128::from(report.quote_age_ms);
            }
            if matches!(status, "filled" | "partial_fill") {
                self.orders_with_fills += 1;
            }
            if status == "partial_fill" {
                self.partial_fills += 1;
            }
            if status == "rejected" {
                self.rejected += 1;
            }
            if let Some(reason) = &report.rejection_reason {
                let limit = if reason.starts_with("worst-case order notional") {
                    Some("order_notional")
                } else if reason.starts_with("daily loss plus worst-case order loss") {
                    Some("daily_loss")
                } else if reason.starts_with("strategy exposure would exceed") {
                    Some("strategy_exposure")
                } else if reason.starts_with("market exposure") {
                    Some("market_exposure")
                } else if reason.starts_with("event exposure") {
                    Some("event_exposure")
                } else if reason.starts_with("insufficient exposure budget") {
                    Some("global_exposure")
                } else if reason.starts_with("insufficient cash") {
                    Some("cash")
                } else if reason.starts_with("quote age ") {
                    Some("quote_age")
                } else {
                    None
                };
                if let Some(limit) = limit {
                    *self.risk_blocks_by_limit.entry(limit).or_default() += 1;
                }
            }
            *self.decisions_by_status.entry(report.status).or_default() += 1;
        }
    }
}

#[derive(Default)]
struct ClosedTrades {
    count: u64,
    profitable: u64,
    gains_usd: f64,
    losses_usd: f64,
    entry_fees: BTreeMap<PositionKey, f64>,
}

impl ClosedTrades {
    fn record(&mut self, pnl: f64) {
        self.count += 1;
        if pnl > 1e-9 {
            self.profitable += 1;
            self.gains_usd += pnl;
        } else if pnl < -1e-9 {
            self.losses_usd -= pnl;
        }
    }

    fn fill(&mut self, simulator: &mut ExecutionSimulator, fill: &Fill) -> BundleResult<()> {
        let key = PositionKey::new(&fill.strategy_id, fill.venue, &fill.market_id, fill.outcome);
        let before = simulator.ledger().position(&key).cloned();
        simulator.apply_recorded_fill(fill)?;
        if fill.side == OrderSide::Buy {
            *self.entry_fees.entry(key).or_default() += fill.fee_usd;
        } else if let Some(before) = before {
            let Some(after) = simulator.ledger().position(&key) else {
                return Err("recorded sale has no remaining ledger record".into());
            };
            let outstanding_fee = self.entry_fees.entry(key.clone()).or_default();
            let released_fee = if after.quantity <= 1e-9 {
                self.entry_fees.remove(&key).unwrap_or_default()
            } else {
                let amount = *outstanding_fee * fill.filled_quantity / before.quantity;
                *outstanding_fee -= amount;
                amount
            };
            self.record(after.realized_pnl_usd - before.realized_pnl_usd - released_fee);
        }
        Ok(())
    }
}

#[derive(Default, Serialize)]
struct Exposure {
    deployed_usd: f64,
    yes_payout_usd: f64,
    no_payout_usd: f64,
    settlement_pnl_floor_usd: f64,
}

type MarketKey = (Venue, String);
type EventMap = BTreeMap<MarketKey, Option<String>>;

fn map_markets(events: &mut EventMap, pairs: &[SportsMarketPair]) {
    for pair in pairs {
        for (venue, market) in pair.venue_markets() {
            events
                .entry((venue, market.to_owned()))
                .and_modify(|known| {
                    if known.as_deref() != Some(&pair.event_key) {
                        *known = None;
                    }
                })
                .or_insert_with(|| Some(pair.event_key.clone()));
        }
    }
}

fn exposures(ledger: &AccountLedger) -> (BTreeMap<MarketKey, Exposure>, BTreeMap<String, f64>) {
    let mut markets: BTreeMap<_, Exposure> = BTreeMap::new();
    let mut strategies = BTreeMap::new();
    for position in ledger.all_positions() {
        if position.quantity <= 1e-9 {
            continue;
        }
        let market = markets
            .entry((position.key.venue, position.key.market_id.clone()))
            .or_default();
        market.deployed_usd += position.cost_basis_usd;
        match position.key.outcome {
            Outcome::Yes => market.yes_payout_usd += position.quantity,
            Outcome::No => market.no_payout_usd += position.quantity,
        }
        *strategies
            .entry(position.key.strategy_id.clone())
            .or_default() += position.cost_basis_usd;
    }
    for market in markets.values_mut() {
        market.settlement_pnl_floor_usd =
            market.yes_payout_usd.min(market.no_payout_usd) - market.deployed_usd;
    }
    (markets, strategies)
}

fn ratio(value: f64, base: f64) -> Option<f64> {
    (base > 1e-9).then_some(value / base)
}

pub(super) fn export(path: &Path) -> BundleResult<String> {
    let manifest = read_manifest(path)?;
    let summary = completed_summary(path)?;
    let recovered = replay_timeline(path, &manifest, true)?;
    if recovered.final_summary(&summary)? != summary {
        return Err("replay summary differs from recording".into());
    }
    let shadow = recovered
        .engine
        .snapshot()
        .shadow_session
        .ok_or("missing shadow session")?;
    let mut simulator =
        ExecutionSimulator::new(manifest.initial_cash_usd, manifest.max_exposure_usd)?;
    let mut execution = Execution::default();
    let mut closed = ClosedTrades::default();
    let mut event_map = EventMap::new();
    match &manifest.markets {
        Markets::Nfl { pairs, .. } | Markets::Sports { pairs, .. } => {
            map_markets(&mut event_map, pairs)
        }
        Markets::Manual { .. } => {}
    }
    let (mut peak_deployed, mut peak_at_risk, mut peak_equity, mut drawdown, mut drawdown_fraction) = (
        0.0_f64,
        0.0_f64,
        manifest.initial_cash_usd,
        0.0_f64,
        0.0_f64,
    );
    let (mut utc_day, mut day_start_equity, mut peak_daily_loss) =
        (None, manifest.initial_cash_usd, 0.0_f64);
    let mut filled_quantity = 0.0;
    for line in timeline(path)? {
        let entry = line?;
        match entry.event {
            Event::MarketsUpdated { pairs } => map_markets(&mut event_map, &pairs),
            Event::Market {
                event,
                fills,
                execution_reports,
                pnl_usd,
                ..
            } => {
                execution.observe(execution_reports);
                match event {
                    FeedEvent::OrderBookSnapshot(book) => {
                        simulator.update_mark(&book);
                        let day = entry.received_at_ms.div_euclid(86_400_000);
                        if utc_day != Some(day) {
                            utc_day = Some(day);
                            day_start_equity = simulator.ledger().equity_usd();
                        }
                    }
                    FeedEvent::Settlement(event) => {
                        for record in simulator.settle_market(&event)? {
                            let key = PositionKey::new(
                                &record.strategy_id,
                                record.venue,
                                &record.market_id,
                                record.outcome,
                            );
                            let entry_fee = closed.entry_fees.remove(&key).unwrap_or_default();
                            closed.record(record.realized_pnl_delta_usd - entry_fee);
                        }
                    }
                    FeedEvent::TradeTick(_) => {}
                }
                for fill in fills {
                    filled_quantity += fill.filled_quantity;
                    closed.fill(&mut simulator, &fill)?;
                    let ledger = simulator.ledger();
                    peak_deployed = peak_deployed.max(ledger.total_exposure_usd());
                    let at_risk = exposures(ledger)
                        .0
                        .values()
                        .map(|market| (-market.settlement_pnl_floor_usd).max(0.0))
                        .sum();
                    peak_at_risk = peak_at_risk.max(at_risk);
                }
                let equity = manifest.initial_cash_usd + pnl_usd;
                peak_equity = peak_equity.max(equity);
                drawdown = drawdown.max(peak_equity - equity);
                drawdown_fraction =
                    drawdown_fraction.max(ratio(peak_equity - equity, peak_equity).unwrap_or(0.0));
                if utc_day.is_some() {
                    peak_daily_loss = peak_daily_loss.max(day_start_equity - equity);
                }
            }
            _ => {}
        }
    }
    let ledger = simulator.ledger();
    if (ledger.total_fees_usd() - summary.fees_usd).abs() > 1e-8
        || (ledger.total_realized_pnl_usd() - summary.realized_pnl_usd).abs() > 1e-8
    {
        return Err("recorded position accounting differs from verified summary".into());
    }
    let (markets, strategies) = exposures(ledger);
    let mut events = BTreeMap::<_, (f64, f64)>::new();
    let mut unmapped_deployed = 0.0;
    let mut capital_at_risk = 0.0;
    let mut settlement_floor = 0.0;
    let limits = manifest.risk_limits.as_ref();
    let market_limit = limits.and_then(|limits| limits.max_market_exposure_usd);
    let event_limit = limits.and_then(|limits| limits.max_event_exposure_usd);
    let market_rows: Vec<_> = markets
        .into_iter()
        .map(|((venue, market_id), market)| {
            let event_id = event_map
                .get(&(venue, market_id.clone()))
                .and_then(Option::as_ref);
            if let Some(event) = event_id {
                let (deployed, floor) = events.entry(event).or_default();
                *deployed += market.deployed_usd;
                *floor += market.settlement_pnl_floor_usd;
            } else {
                unmapped_deployed += market.deployed_usd;
            }
            capital_at_risk += (-market.settlement_pnl_floor_usd).max(0.0);
            settlement_floor += market.settlement_pnl_floor_usd;
            serde_json::json!({
                "venue": venue, "market_id": market_id, "event_id": event_id, "exposure": market,
                "utilization": market_limit.and_then(|limit| ratio(market.deployed_usd, limit)),
            })
        })
        .collect();
    let event_rows: Vec<_> = events
        .into_iter()
        .map(|(event, (deployed, floor))| {
            serde_json::json!({
                "event_id": event, "deployed_usd": deployed, "settlement_pnl_floor_usd": floor,
                "utilization": event_limit.and_then(|limit| ratio(deployed, limit)),
            })
        })
        .collect();
    let complete_reports =
        execution.market_entries_missing_reports == 0 && execution.market_entries_with_reports > 0;
    let complete_execution_metric =
        |value, count| complete_reports.then(|| ratio(value, count)).flatten();
    let strategy_rows: Vec<_> = strategies.into_iter().map(|(strategy_id, deployed)| {
        serde_json::json!({
            "strategy_id": strategy_id, "deployed_usd": deployed,
            "utilization": limits.and_then(|limit| ratio(deployed, limit.max_strategy_exposure_usd)),
        })
    }).collect();

    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "schema_version": 1, "run_id": manifest.run_id, "mode": "paper",
        "session_status": summary.status, "replay_verified": true,
        "recording_coverage":recovered.coverage.report(Some(summary.finished_at_ms)),
        "performance": {
            "net_pnl_usd": summary.total_pnl_usd, "realized_pnl_usd": summary.realized_pnl_usd,
            "unrealized_pnl_usd": summary.unrealized_pnl_usd,
            "gross_pnl_usd": summary.total_pnl_usd + summary.fees_usd, "fees_usd": summary.fees_usd,
            "max_drawdown_usd": drawdown, "max_drawdown_fraction": drawdown_fraction,
            "return_on_peak_deployed": ratio(summary.total_pnl_usd, peak_deployed),
            "closed_trade_count": closed.count,
            "win_rate": ratio(closed.profitable as f64, closed.count as f64),
            "mean_closed_trade_pnl_usd": ratio(closed.gains_usd - closed.losses_usd, closed.count as f64),
            "profit_factor": ratio(closed.gains_usd, closed.losses_usd),
        },
        "risk": {
            "deployed_usd": ledger.total_exposure_usd(), "peak_deployed_usd": peak_deployed,
            "capital_at_risk_usd": capital_at_risk, "peak_capital_at_risk_usd": peak_at_risk,
            "open_settlement_pnl_floor_usd": settlement_floor, "unmapped_event_exposure_usd": unmapped_deployed,
            "by_market": market_rows, "by_event": event_rows, "by_strategy": strategy_rows,
            "limits": limits, "global_exposure_limit_usd": manifest.max_exposure_usd,
            "global_exposure_utilization": ratio(ledger.total_exposure_usd(), manifest.max_exposure_usd),
            "peak_global_exposure_utilization": ratio(peak_deployed, manifest.max_exposure_usd),
            "peak_daily_loss_utilization": limits.and_then(|limit| ratio(peak_daily_loss, limit.max_daily_loss_usd)),
            "peak_drawdown_limit_utilization": ratio(drawdown_fraction, manifest.max_drawdown_pct),
        },
        "execution": {
            "recorded_counts": execution, "attempt_coverage_complete": complete_reports,
            "fill_rate": complete_execution_metric(execution.orders_with_fills as f64, execution.attempted_execution as f64),
            "partial_fill_rate": complete_execution_metric(execution.partial_fills as f64, execution.attempted_execution as f64),
            "mean_quote_age_ms": complete_execution_metric(execution.quote_age_total_ms as f64, execution.quote_samples as f64),
            "mean_local_processing_ms": complete_execution_metric(execution.processing_time_total_ms as f64, execution.attempted_execution as f64),
            "estimated_adverse_execution_cost_usd": shadow.estimated_slippage_cost_usd,
            "estimated_adverse_cost_per_contract_usd": ratio(shadow.estimated_slippage_cost_usd, filled_quantity),
            "cancel_rate": null,
        },
    }))?)
}
