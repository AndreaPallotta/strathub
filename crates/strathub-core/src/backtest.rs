use crate::error::CoreError;
use crate::fees::FeeSchedule;
use crate::ledger::{SettlementEvent, SettlementRecord};
use crate::simulator::ExecutionSimulator;
use crate::strategy::{DrawdownKillSwitch, Strategy, StrategyContext, StrategyParams};
use crate::types::{Fill, OrderBook, OrderSide, Outcome, Venue};
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

/// Chronological market event consumed by [`BacktestEngine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BacktestEvent {
    OrderBookSnapshot(OrderBook),
    Settlement(SettlementEvent),
}

/// Risk, capital, and fee configuration for a deterministic backtest run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BacktestConfig {
    pub initial_cash_usd: f64,
    pub max_exposure_usd: f64,
    pub max_drawdown_pct: f64,
    pub fee_kalshi: FeeSchedule,
    pub fee_polymarket: FeeSchedule,
}

impl Default for BacktestConfig {
    fn default() -> Self {
        Self {
            initial_cash_usd: 10_000.0,
            max_exposure_usd: 5_000.0,
            max_drawdown_pct: 0.25,
            fee_kalshi: FeeSchedule::kalshi_default(),
            fee_polymarket: FeeSchedule::polymarket_default(),
        }
    }
}

/// Equity, PnL, and drawdown snapshot recorded after each backtest event.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EquityPoint {
    pub timestamp_ms: i64,
    pub equity_usd: f64,
    pub pnl_usd: f64,
    pub drawdown_pct: f64,
}

/// Real performance statistics computed from simulated fills and equity curve.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BacktestMetrics {
    pub total_pnl_usd: f64,
    pub realized_pnl_usd: f64,
    pub unrealized_pnl_usd: f64,
    pub total_fees_usd: f64,
    pub total_trades: usize,
    pub closing_events: usize,
    pub win_rate: f64,
    pub profit_factor: f64,
    pub max_drawdown_pct: f64,
    pub sharpe_ratio: f64,
}

/// Full event-driven backtest output including series, fills, settlements, and metrics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BacktestReport {
    pub strategy_id: String,
    pub strategy_name: String,
    pub params: StrategyParams,
    pub events_processed: usize,
    pub kill_switch_triggered: bool,
    pub metrics: BacktestMetrics,
    pub fills: Vec<Fill>,
    pub settlements: Vec<SettlementRecord>,
    pub equity_curve: Vec<EquityPoint>,
    pub trade_pnls: Vec<f64>,
}

impl BacktestReport {
    /// Saves the report as JSON or gzip-compressed JSON (`.gz`), returning `(raw_bytes, written_bytes)`.
    pub fn save_artifact(&self, path: impl AsRef<Path>) -> Result<(usize, usize), CoreError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| CoreError::Io(e.to_string()))?;
            }
        }
        let raw = serde_json::to_vec(self).map_err(|e| CoreError::Serialization(e.to_string()))?;
        let raw_len = raw.len();
        let file = File::create(path).map_err(|e| CoreError::Io(e.to_string()))?;
        let mut writer = BufWriter::new(file);
        let written_len = if path.extension().is_some_and(|ext| ext == "gz") {
            let mut enc = GzEncoder::new(writer, Compression::default());
            enc.write_all(&raw)
                .map_err(|e| CoreError::Io(e.to_string()))?;
            let mut inner = enc.finish().map_err(|e| CoreError::Io(e.to_string()))?;
            inner.flush().map_err(|e| CoreError::Io(e.to_string()))?;
            fs::metadata(path)
                .map_err(|e| CoreError::Io(e.to_string()))?
                .len() as usize
        } else {
            writer
                .write_all(&raw)
                .map_err(|e| CoreError::Io(e.to_string()))?;
            writer.flush().map_err(|e| CoreError::Io(e.to_string()))?;
            raw_len
        };
        Ok((raw_len, written_len))
    }

    /// Loads a saved plain JSON or `.gz` backtest artifact.
    pub fn load_artifact(path: impl AsRef<Path>) -> Result<Self, CoreError> {
        let path = path.as_ref();
        let file = File::open(path).map_err(|e| CoreError::Io(e.to_string()))?;
        let mut bytes = Vec::new();
        if path.extension().is_some_and(|ext| ext == "gz") {
            let mut dec = GzDecoder::new(BufReader::new(file));
            dec.read_to_end(&mut bytes)
                .map_err(|e| CoreError::Io(e.to_string()))?;
        } else {
            let mut reader = BufReader::new(file);
            reader
                .read_to_end(&mut bytes)
                .map_err(|e| CoreError::Io(e.to_string()))?;
        }
        serde_json::from_slice(&bytes).map_err(|e| CoreError::Serialization(e.to_string()))
    }
}

/// Deterministic event-driven backtesting engine (zero hardcoded series or synthetic returns).
#[derive(Debug, Clone)]
pub struct BacktestEngine {
    config: BacktestConfig,
}

impl BacktestEngine {
    pub fn new(config: BacktestConfig) -> Self {
        Self { config }
    }

    /// Replays `events` through `strategy` and [`ExecutionSimulator`] to produce real metrics.
    pub fn run(
        &self,
        strategy: &mut dyn Strategy,
        events: &[BacktestEvent],
    ) -> Result<BacktestReport, CoreError> {
        let mut sim =
            ExecutionSimulator::new(self.config.initial_cash_usd, self.config.max_exposure_usd)?
                .with_venue_fee(Venue::Kalshi, self.config.fee_kalshi)
                .with_venue_fee(Venue::Polymarket, self.config.fee_polymarket);

        let mut kill_switch =
            DrawdownKillSwitch::new(self.config.initial_cash_usd, self.config.max_drawdown_pct)?;
        let mut latest_books: BTreeMap<(Venue, String, Outcome), OrderBook> = BTreeMap::new();
        let mut fills = Vec::new();
        let mut settlements = Vec::new();
        let mut equity_curve = Vec::with_capacity(events.len());
        let mut trade_pnls = Vec::new();
        let mut max_dd = 0.0_f64;

        strategy.on_start();

        for event in events {
            let ts = match event {
                BacktestEvent::OrderBookSnapshot(book) => {
                    let key = (book.venue, book.market_id.clone(), book.outcome);
                    latest_books.insert(key, book.clone());
                    sim.update_mark(book);

                    let ctx = StrategyContext {
                        ledger: sim.ledger(),
                        now_ms: book.timestamp_ms,
                        kill_switch_triggered: kill_switch.is_halted(),
                        fee_kalshi: self.config.fee_kalshi,
                        fee_polymarket: self.config.fee_polymarket,
                    };
                    let raw_intents = strategy.on_tick(&ctx, book);
                    let intents = kill_switch.filter_intents(raw_intents);

                    for intent in intents {
                        let target_book = latest_books
                            .get(&(intent.venue, intent.market_id.clone(), intent.outcome))
                            .cloned()
                            .or_else(|| {
                                latest_books
                                    .get(&(
                                        intent.venue,
                                        intent.market_id.clone(),
                                        intent.outcome.complement(),
                                    ))
                                    .map(OrderBook::complement_book)
                            });
                        let Some(exec_book) = target_book else {
                            continue;
                        };
                        let realized_before = sim.ledger().total_realized_pnl_usd();
                        if let Ok(Some(fill)) = sim.execute(&intent, &exec_book) {
                            if intent.side == OrderSide::Sell {
                                let delta = sim.ledger().total_realized_pnl_usd() - realized_before;
                                trade_pnls.push(delta);
                            }
                            strategy.on_fill(&fill);
                            fills.push(fill);
                        }
                    }
                    book.timestamp_ms
                }
                BacktestEvent::Settlement(ev) => {
                    let recs = sim.settle_market(ev)?;
                    for rec in recs {
                        trade_pnls.push(rec.realized_pnl_delta_usd);
                        strategy.on_settle(&rec);
                        settlements.push(rec);
                    }
                    ev.timestamp_ms
                }
            };

            let equity = sim.ledger().equity_usd();
            kill_switch.observe_equity(equity);
            let dd = kill_switch.current_drawdown_pct(equity);
            if dd > max_dd {
                max_dd = dd;
            }
            equity_curve.push(EquityPoint {
                timestamp_ms: ts,
                equity_usd: equity,
                pnl_usd: equity - self.config.initial_cash_usd,
                drawdown_pct: dd,
            });
        }

        let metrics = compute_metrics(
            self.config.initial_cash_usd,
            sim.ledger().total_realized_pnl_usd(),
            sim.ledger().total_unrealized_pnl_usd(),
            sim.ledger().total_fees_usd(),
            fills.len(),
            &trade_pnls,
            &equity_curve,
            max_dd,
        );

        Ok(BacktestReport {
            strategy_id: strategy.id().to_string(),
            strategy_name: strategy.name().to_string(),
            params: strategy.params().clone(),
            events_processed: events.len(),
            kill_switch_triggered: kill_switch.is_halted(),
            metrics,
            fills,
            settlements,
            equity_curve,
            trade_pnls,
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_metrics(
    initial_cash_usd: f64,
    realized_pnl_usd: f64,
    unrealized_pnl_usd: f64,
    total_fees_usd: f64,
    total_trades: usize,
    trade_pnls: &[f64],
    equity_curve: &[EquityPoint],
    max_drawdown_pct: f64,
) -> BacktestMetrics {
    let closing_events = trade_pnls.len();
    let wins = trade_pnls.iter().filter(|&&p| p > 0.0).count();
    let win_rate = if closing_events == 0 {
        0.0
    } else {
        wins as f64 / closing_events as f64
    };
    let gross_profit: f64 = trade_pnls.iter().filter(|&&p| p > 0.0).sum();
    let gross_loss: f64 = trade_pnls
        .iter()
        .filter(|&&p| p < 0.0)
        .map(|p| p.abs())
        .sum();
    let profit_factor = if gross_loss > 1e-12 {
        gross_profit / gross_loss
    } else if gross_profit > 1e-12 {
        99.0
    } else {
        0.0
    };

    let returns: Vec<f64> = equity_curve
        .windows(2)
        .filter_map(|w| {
            let prev = w[0].equity_usd;
            if prev.abs() > 1e-12 {
                Some((w[1].equity_usd - prev) / prev)
            } else {
                None
            }
        })
        .collect();
    let sharpe_ratio = if returns.len() >= 2 {
        let n = returns.len() as f64;
        let mean = returns.iter().sum::<f64>() / n;
        let var = returns.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / (n - 1.0);
        let std = var.sqrt();
        if std > 1e-12 {
            (mean / std) * n.sqrt()
        } else {
            0.0
        }
    } else {
        0.0
    };

    let total_pnl_usd = equity_curve
        .last()
        .map_or(0.0, |p| p.equity_usd - initial_cash_usd);

    BacktestMetrics {
        total_pnl_usd,
        realized_pnl_usd,
        unrealized_pnl_usd,
        total_fees_usd,
        total_trades,
        closing_events,
        win_rate,
        profit_factor,
        max_drawdown_pct,
        sharpe_ratio,
    }
}
