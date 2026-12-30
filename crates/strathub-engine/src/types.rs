use crate::metrics::ProcessMetrics;
use crate::webhooks::WebhookConfig;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use strathub_core::{Fill, ParamGridAxis, ParamSpec, Position, SettlementRecord, StrategyParams};

/// Trading mode indicator (v3 executes strictly in zero-risk paper mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TradingMode {
    Paper,
}

/// Runtime configuration for a headless `strathub-engine` instance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineConfig {
    pub initial_cash_usd: f64,
    pub max_exposure_usd: f64,
    pub max_drawdown_pct: f64,
    pub dataset_dir: PathBuf,
    pub webhook: Option<WebhookConfig>,
    pub risk_limits: RiskLimits,
    pub risk_limits_enabled: bool,
}

/// Fail-closed limits applied before paper execution; defaults are intentionally small.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RiskLimits {
    pub max_order_notional_usd: f64,
    pub max_strategy_exposure_usd: f64,
    pub max_daily_loss_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_market_exposure_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_event_exposure_usd: Option<f64>,
    pub max_quote_age_ms: u64,
}

impl Default for RiskLimits {
    fn default() -> Self {
        Self {
            max_order_notional_usd: 100.0,
            max_strategy_exposure_usd: 1_000.0,
            max_daily_loss_usd: 100.0,
            max_market_exposure_usd: None,
            max_event_exposure_usd: None,
            max_quote_age_ms: 5_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadinessCheck {
    pub name: String,
    pub passed: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DemoReadiness {
    pub ready_for_demo: bool,
    pub trading_mode: TradingMode,
    pub checks: Vec<ReadinessCheck>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            initial_cash_usd: 10_000.0,
            max_exposure_usd: 5_000.0,
            max_drawdown_pct: 0.25,
            dataset_dir: PathBuf::from("data/samples"),
            webhook: None,
            risk_limits: RiskLimits::default(),
            risk_limits_enabled: true,
        }
    }
}

/// Metadata & isolated parameters describing one registered strategy.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StrategySummary {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    #[serde(default)]
    pub shadow_only: bool,
    #[serde(default)]
    pub routing_hold: Option<RoutingHold>,
    pub params: StrategyParams,
    pub param_schema: Vec<ParamSpec>,
}

/// A paper strategy continues evaluating while its orders are blocked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingHold {
    pub since_ms: i64,
    pub reason: String,
    pub requires_review: bool,
}

/// Timestamped engine diagnostic log entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub timestamp_ms: i64,
    pub level: String,
    pub message: String,
}

/// Auditable result of one paper execution attempt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecutionReport {
    pub feed_event_index: u64,
    pub strategy_id: String,
    pub venue: strathub_core::Venue,
    pub market_id: String,
    pub outcome: strathub_core::Outcome,
    pub side: strathub_core::OrderSide,
    pub requested_quantity: f64,
    pub filled_quantity: f64,
    pub vwap_price: Option<f64>,
    pub status: String,
    pub rejection_reason: Option<String>,
    pub quote_age_ms: u64,
    pub quote_timestamp_ms: Option<i64>,
    #[serde(default)]
    pub complementary_book: bool,
    #[serde(default)]
    pub intent_reason: String,
    pub latency_ms: u64,
    pub exposure_after_usd: f64,
}

/// A dashboard fill with the net change to realized ledger PnL.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaperFill {
    #[serde(flatten)]
    pub fill: Fill,
    #[serde(default)]
    pub realized_pnl_usd: Option<f64>,
}

/// Net ledger PnL attributed to a strategy and an optional sports league.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PnlBreakdown {
    pub strategy_id: String,
    pub sport: Option<strathub_feeds::Sport>,
    pub pnl_usd: f64,
}

/// Full point-in-time state snapshot returned over REST and dashboard bootstrap.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineSnapshot {
    pub version: String,
    pub mode: TradingMode,
    pub running: bool,
    pub kill_switch_halted: bool,
    pub kill_switch_reason: Option<String>,
    pub events_processed: u64,
    pub cash_usd: f64,
    pub equity_usd: f64,
    pub total_pnl_usd: f64,
    pub pnl_timestamp_ms: Option<i64>,
    #[serde(default)]
    pub pnl_breakdown: Vec<PnlBreakdown>,
    pub realized_pnl_usd: f64,
    pub unrealized_pnl_usd: f64,
    pub total_exposure_usd: f64,
    pub max_exposure_usd: f64,
    pub total_fees_usd: f64,
    pub shadow_session: Option<ShadowSessionStatus>,
    pub strategies: Vec<StrategySummary>,
    pub positions: Vec<Position>,
    pub recent_fills: Vec<PaperFill>,
    pub recent_logs: Vec<LogEntry>,
    pub recent_execution_reports: Vec<ExecutionReport>,
    pub metrics: ProcessMetrics,
}

/// Progress and final accounting summary for a live paper shadow session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShadowSessionStatus {
    pub started_at_ms: i64,
    pub duration_ms: u64,
    pub status: String,
    #[serde(default)]
    pub restart_warmup: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    pub feed_events: u64,
    pub execution_delay_ms: u64,
    pub max_quote_age_ms: u64,
    pub slippage_bps: f64,
    pub stale_opportunities: u64,
    pub estimated_slippage_cost_usd: f64,
    pub completed_at_ms: Option<i64>,
    pub final_total_pnl_usd: Option<f64>,
    pub final_realized_pnl_usd: Option<f64>,
    pub final_unrealized_pnl_usd: Option<f64>,
    pub total_fees_usd: Option<f64>,
}

/// Real-time event broadcast to WebSocket subscribers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineEvent {
    EngineState {
        running: bool,
        mode: TradingMode,
        kill_switch_halted: bool,
        kill_switch_reason: Option<String>,
    },
    StrategyStatus {
        strategy: StrategySummary,
    },
    PositionUpdate {
        position: Position,
    },
    Fill {
        fill: PaperFill,
    },
    Settlement {
        record: SettlementRecord,
    },
    PnlUpdate {
        timestamp_ms: i64,
        feed_event_index: u64,
        breakdown: Vec<PnlBreakdown>,
        equity_usd: f64,
        total_pnl_usd: f64,
        realized_pnl_usd: f64,
        unrealized_pnl_usd: f64,
        exposure_usd: f64,
    },
    Metrics {
        metrics: ProcessMetrics,
    },
    Log {
        entry: LogEntry,
    },
    ShadowSession {
        session: ShadowSessionStatus,
    },
    ExecutionReport {
        report: ExecutionReport,
    },
}

/// Request payload for on-demand real backtest execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BacktestJobRequest {
    pub dataset: String,
    pub strategy_id: String,
    pub kalshi_market: Option<String>,
    pub poly_market: Option<String>,
    pub params: Option<BTreeMap<String, f64>>,
}

/// Request payload for on-demand parallel walk-forward optimization.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OptimizeJobRequest {
    pub dataset: String,
    pub strategy_id: String,
    pub kalshi_market: Option<String>,
    pub poly_market: Option<String>,
    pub grids: Vec<ParamGridAxis>,
    pub train_ratio: Option<f64>,
}
