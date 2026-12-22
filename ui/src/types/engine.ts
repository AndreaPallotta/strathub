export type EngineConnectionStatus = 'disconnected' | 'connecting' | 'connected';

export type TradingMode = 'paper';

export interface ParamSpec {
  name: string;
  default_value: number;
  min: number;
  max: number;
  step: number;
  description: string;
}

export interface PnlBreakdown {
  strategy_id: string;
  sport: string | null;
  pnl_usd: number;
}

export interface PnlPoint {
  t: number;
  pnl: number;
  breakdown?: PnlBreakdown[];
}

export interface DrawdownPoint {
  t: number;
  drawdown_pct: number;
}

export interface TradeDistributionPoint {
  trade_num: number;
  pnl: number;
}

export interface Strategy {
  id: string;
  name: string;
  enabled: boolean;
  shadow_only?: boolean;
  routing_hold?: { reason: string; since_ms: number; requires_review: boolean } | null;
  params?: Record<string, number>;
  param_schema?: ParamSpec[];
}

export interface Position {
  instrument: string;
  size: number;
  avg_price: number;
  realized_pnl?: number;
  mark?: number;
  unrealized_pnl?: number;
  strategy_id?: string;
}

export interface Trade {
  id?: string;
  strategy_id: string;
  kalshi_ticker?: string;
  instrument?: string;
  ts?: number;
  side: string;
  size: number;
  price: number;
  reason?: string;
  pnl?: number;
}

export interface BacktestRun {
  id: string;
  strategy_id: string;
  dataset?: string;
  status: 'queued' | 'running' | 'done' | 'error';
  started_at?: number;
  finished_at?: number;
  total_pnl?: number;
  win_rate?: number;
  total_trades?: number;
  max_drawdown?: number;
  sharpe_ratio?: number;
  lookback_days?: number;
  pnl_series?: PnlPoint[];
  drawdown_series?: DrawdownPoint[];
  trade_distribution?: TradeDistributionPoint[];
}

export interface BacktestMetrics {
  total_pnl_usd: number;
  realized_pnl_usd: number;
  unrealized_pnl_usd: number;
  total_fees_usd: number;
  total_trades: number;
  closing_events: number;
  win_rate: number;
  profit_factor: number;
  max_drawdown_pct: number;
  sharpe_ratio: number;
}

export interface OptimizationCandidate {
  params: Record<string, number>;
  train_metrics: BacktestMetrics;
  validation_metrics: BacktestMetrics;
  overfitting_gap: number;
  score: number;
}

export interface OptimizationReport {
  train_events: number;
  validation_events: number;
  candidates_evaluated: number;
  ranked: OptimizationCandidate[];
}

export interface DaemonProcessMetrics {
  timestamp_ms: number;
  cpu_pct: number;
  memory_bytes: number;
  memory_mb: number;
  memory_gb: number;
  pid: number;
}

export interface DaemonPosition {
  key: {
    strategy_id: string;
    venue: string;
    market_id: string;
    outcome: string;
  };
  quantity: number;
  avg_entry_price: number;
  cost_basis_usd: number;
  realized_pnl_usd: number;
  fees_paid_usd: number;
  mark_price: number | null;
}

export interface DaemonFill {
  strategy_id: string;
  venue: string;
  market_id: string;
  outcome: string;
  side: string;
  requested_quantity: number;
  filled_quantity: number;
  vwap_price: number;
  fee_usd: number;
  realized_pnl_usd?: number | null;
  timestamp_ms: number;
}

export interface DaemonLogEntry {
  timestamp_ms: number;
  level: string;
  message: string;
}

export interface ShadowSessionStatus {
  started_at_ms: number;
  duration_ms: number;
  status: 'running' | 'completed' | 'interrupted' | 'feed_ended' | 'feed_error' | string;
  restart_warmup?: boolean;
  activity?: string;
  feed_events: number;
  execution_delay_ms: number;
  max_quote_age_ms: number;
  slippage_bps: number;
  stale_opportunities: number;
  estimated_slippage_cost_usd: number;
  completed_at_ms: number | null;
  final_total_pnl_usd: number | null;
  final_realized_pnl_usd: number | null;
  final_unrealized_pnl_usd: number | null;
  total_fees_usd: number | null;
}

export interface EngineSnapshot {
  version: string;
  mode: TradingMode;
  running: boolean;
  kill_switch_halted: boolean;
  kill_switch_reason: string | null;
  events_processed: number;
  cash_usd: number;
  equity_usd: number;
  total_pnl_usd: number;
  pnl_timestamp_ms?: number | null;
  pnl_breakdown?: PnlBreakdown[];
  realized_pnl_usd: number;
  unrealized_pnl_usd: number;
  total_exposure_usd: number;
  max_exposure_usd: number;
  total_fees_usd: number;
  shadow_session?: ShadowSessionStatus | null;
  strategies: Strategy[];
  positions: DaemonPosition[];
  recent_fills: DaemonFill[];
  recent_logs: DaemonLogEntry[];
  recent_execution_reports: ExecutionReport[];
  metrics: DaemonProcessMetrics;
}

export interface ExecutionReport {
  feed_event_index: number;
  strategy_id: string;
  venue: 'kalshi' | 'polymarket';
  market_id: string;
  outcome: 'yes' | 'no';
  side: 'buy' | 'sell';
  requested_quantity: number;
  filled_quantity: number;
  vwap_price: number | null;
  status: 'filled' | 'partial_fill' | 'no_fill' | 'rejected' | 'skipped_stale' | string;
  rejection_reason: string | null;
  quote_age_ms: number;
  quote_timestamp_ms: number | null;
  complementary_book: boolean;
  intent_reason: string;
  latency_ms: number;
  exposure_after_usd: number;
}

export type EngineEvent =
  | { type: 'pnl_update'; timestamp: number; pnl: number; strategy_id?: string }
  | { type: 'strategy_snapshot'; strategies: Strategy[] }
  | { type: 'strategy_status'; strategy_id: string; enabled: boolean; name?: string }
  | { type: 'positions_snapshot'; positions: Position[] }
  | { type: 'position_update'; position: Position }
  | { type: 'trade'; trade: Trade }
  | { type: 'backtest_status'; backtest: BacktestRun }
  | { type: 'log'; message: string; level?: string; timestamp?: number }
  | { type: 'metrics'; timestamp: number; cpu: number; mem_gb?: number }
  | { type: 'shadow_session'; session: ShadowSessionStatus };
