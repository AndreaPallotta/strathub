import { API_BASE_URL } from '../config';
import type {
  BacktestMetrics,
  BacktestRun,
  DaemonFill,
  DaemonPosition,
  EngineSnapshot,
  OptimizationReport,
  Position,
  Strategy,
  Trade,
} from '../types/engine';

export interface AppVersionInfo {
  version: string;
  engine: string;
  mode?: string;
  edition: string;
  venues?: string[];
}

export interface RunBacktestPayload {
  strategy_id: string;
  dataset: string;
  kalshi_market?: string;
  poly_market?: string;
  params?: Record<string, number>;
}

export interface ParamGridAxis {
  name: string;
  values: number[];
}

interface RunOptimizationPayload {
  strategy_id: string;
  dataset: string;
  kalshi_market?: string;
  poly_market?: string;
  grids: ParamGridAxis[];
  train_ratio?: number;
}

interface DaemonBacktestReport {
  strategy_id: string;
  strategy_name: string;
  params: Record<string, number>;
  events_processed: number;
  kill_switch_triggered: boolean;
  metrics: BacktestMetrics;
  fills: DaemonFill[];
  equity_curve: Array<{
    timestamp_ms: number;
    equity_usd: number;
    pnl_usd: number;
    drawdown_pct: number;
  }>;
  trade_pnls: number[];
}

export type EngineCommand = 'pause_all' | 'resume_all';

export type WebhookPlatform = 'discord' | 'slack' | 'generic';

export function mapDaemonPosition(p: DaemonPosition): Position {
  const mark = p.mark_price ?? undefined;
  const unrealized =
    mark !== undefined ? (mark - p.avg_entry_price) * p.quantity : undefined;
  return {
    instrument: `${p.key.venue}:${p.key.market_id}:${p.key.outcome}`,
    size: p.quantity,
    avg_price: p.avg_entry_price,
    realized_pnl: p.realized_pnl_usd,
    mark,
    unrealized_pnl: unrealized,
    strategy_id: p.key.strategy_id,
  };
}

export function mapDaemonFill(f: DaemonFill): Trade {
  const instrument = `${f.venue}:${f.market_id}:${f.outcome}`;
  return {
    id: `${f.timestamp_ms}-${f.strategy_id}-${f.venue}-${f.market_id}-${f.outcome}-${f.side}`,
    strategy_id: f.strategy_id,
    kalshi_ticker: f.venue === 'kalshi' ? f.market_id : undefined,
    instrument,
    ts: f.timestamp_ms,
    side: f.side,
    size: f.filled_quantity,
    price: f.vwap_price,
    pnl: f.realized_pnl_usd ?? undefined,
  };
}

async function requestJson<T>(path: string, init?: RequestInit): Promise<T> {
  const res = await fetch(`${API_BASE_URL}${path}`, {
    ...init,
    headers: {
      'Content-Type': 'application/json',
      ...(init?.headers ?? {}),
    },
  });

  if (!res.ok) {
    let message = `HTTP ${res.status} ${res.statusText}`;
    try {
      const body = (await res.json()) as { error?: string };
      if (body?.error) {
        message = body.error;
      }
    } catch {
      // keep HTTP status text
    }
    throw new Error(message);
  }

  return (await res.json()) as T;
}

export async function fetchAppVersion(): Promise<AppVersionInfo> {
  return requestJson<AppVersionInfo>('/version');
}

export async function fetchEngineSnapshot(signal?: AbortSignal): Promise<EngineSnapshot> {
  return requestJson<EngineSnapshot>('/snapshot', { signal, cache: 'no-store' });
}

export async function fetchDatasets(signal?: AbortSignal): Promise<string[]> {
  const res = await requestJson<{ datasets: string[] }>('/datasets', { signal });
  return res.datasets ?? [];
}

export async function toggleStrategy(id: string, enabled: boolean): Promise<Strategy> {
  return requestJson<Strategy>(`/strategies/${encodeURIComponent(id)}/toggle`, {
    method: 'POST',
    body: JSON.stringify({ enabled }),
  });
}

export async function setStrategyObserveOnly(id: string, observeOnly: boolean): Promise<Strategy> {
  return requestJson<Strategy>(`/strategies/${encodeURIComponent(id)}/observe-only`, {
    method: 'POST',
    body: JSON.stringify({ observe_only: observeOnly }),
  });
}

export async function updateStrategyParams(
  strategyId: string,
  params: Record<string, number>
): Promise<Strategy> {
  return requestJson<Strategy>(`/strategies/${encodeURIComponent(strategyId)}/params`, {
    method: 'PUT',
    body: JSON.stringify({ params }),
  });
}

export async function updateStrategyConfig(
  strategyId: string,
  config: unknown
): Promise<void> {
  if (typeof config !== 'object' || config === null || Array.isArray(config)) {
    throw new Error('Strategy parameters must be a JSON object of numbers.');
  }
  const entries = Object.entries(config);
  if (entries.some(([, value]) => typeof value !== 'number' || !Number.isFinite(value))) {
    throw new Error('Every strategy parameter must have a finite numeric value.');
  }
  await updateStrategyParams(strategyId, Object.fromEntries(entries) as Record<string, number>);
}

export async function sendEngineCommand(command: EngineCommand): Promise<void> {
  if (command === 'pause_all') {
    await requestJson('/engine/running', {
      method: 'POST',
      body: JSON.stringify({ running: false }),
    });
  } else if (command === 'resume_all') {
    await requestJson('/engine/running', {
      method: 'POST',
      body: JSON.stringify({ running: true }),
    });
  }
}

export async function setKillSwitch(
  halted: boolean,
  reason?: string
): Promise<{ kill_switch_halted: boolean; reason: string | null }> {
  return requestJson('/kill-switch', {
    method: 'POST',
    body: JSON.stringify({ halted, reason }),
  });
}

export async function runBacktest(payload: RunBacktestPayload): Promise<BacktestRun> {
  const startedAt = Date.now();
  const report = await requestJson<DaemonBacktestReport>('/backtest', {
    method: 'POST',
    body: JSON.stringify(payload),
  });

  return {
    id: `bt_${startedAt}_${report.strategy_id}`,
    strategy_id: report.strategy_id,
    dataset: payload.dataset,
    status: 'done',
    started_at: startedAt,
    finished_at: Date.now(),
    total_pnl: report.metrics.total_pnl_usd,
    win_rate: report.metrics.win_rate,
    total_trades: report.metrics.total_trades,
    max_drawdown: report.metrics.max_drawdown_pct,
    sharpe_ratio: report.metrics.sharpe_ratio,
    pnl_series: report.equity_curve.map((p) => ({
      t: p.timestamp_ms,
      pnl: p.pnl_usd,
    })),
    drawdown_series: report.equity_curve.map((p) => ({
      t: p.timestamp_ms,
      drawdown_pct: p.drawdown_pct,
    })),
    trade_distribution: report.trade_pnls.map((pnl, idx) => ({
      trade_num: idx + 1,
      pnl,
    })),
  };
}

export async function runOptimization(
  payload: RunOptimizationPayload
): Promise<OptimizationReport> {
  return requestJson<OptimizationReport>('/optimize', {
    method: 'POST',
    body: JSON.stringify(payload),
  });
}

export async function sendTestWebhook(
  url: string,
  platform: WebhookPlatform
): Promise<{ status: string }> {
  return requestJson('/webhooks/test', {
    method: 'POST',
    body: JSON.stringify({ url, platform }),
  });
}
