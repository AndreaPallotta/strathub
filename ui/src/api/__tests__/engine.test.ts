import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  fetchAppVersion,
  fetchDatasets,
  mapDaemonFill,
  runBacktest,
  runOptimization,
  sendTestWebhook,
  setKillSwitch,
  toggleStrategy,
  updateStrategyParams,
} from '../engine';

function mockJsonResponse(body: unknown, ok = true, status = 200, statusText = 'OK') {
  return {
    ok,
    status,
    statusText,
    json: vi.fn().mockResolvedValue(body),
  } as unknown as Response;
}

describe('engine HTTP API client', () => {
  const fetchMock = vi.fn();

  beforeEach(() => {
    fetchMock.mockReset();
    vi.stubGlobal('fetch', fetchMock);
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('uses the realized fill PnL and preserves unavailable legacy values', () => {
    const fill = {
      strategy_id: 'nfl_fair_value', venue: 'kalshi', market_id: 'game', outcome: 'yes',
      side: 'buy', requested_quantity: 5, filled_quantity: 5, vwap_price: 0.17,
      fee_usd: 0.05, timestamp_ms: 1000,
    };
    expect(mapDaemonFill({ ...fill, realized_pnl_usd: -0.05 }).pnl).toBe(-0.05);
    expect(mapDaemonFill({ ...fill, realized_pnl_usd: 0 }).pnl).toBe(0);
    expect(mapDaemonFill(fill).pnl).toBeUndefined();
  });

  it('fetches daemon version info', async () => {
    fetchMock.mockResolvedValueOnce(
      mockJsonResponse({
        version: '3.0.0-alpha.1',
        engine: 'strathub-engine',
        mode: 'paper',
        edition: 'v3',
      })
    );

    const info = await fetchAppVersion();
    expect(info.version).toBe('3.0.0-alpha.1');
    expect(info.engine).toBe('strathub-engine');
    expect(fetchMock).toHaveBeenCalledWith(
      expect.stringContaining('/api/version'),
      expect.any(Object)
    );
  });

  it('fetches available recorded datasets', async () => {
    fetchMock.mockResolvedValueOnce(
      mockJsonResponse({ datasets: ['fed_rate_2025_sample.ndjson'] })
    );

    const datasets = await fetchDatasets();
    expect(datasets).toEqual(['fed_rate_2025_sample.ndjson']);
  });

  it('toggles a strategy via POST', async () => {
    fetchMock.mockResolvedValueOnce(
      mockJsonResponse({ id: 'arb_1', name: 'Arb', enabled: false })
    );

    const updated = await toggleStrategy('arb_1', false);
    expect(updated.enabled).toBe(false);
    expect(fetchMock).toHaveBeenCalledWith(
      expect.stringContaining('/api/strategies/arb_1/toggle'),
      expect.objectContaining({
        method: 'POST',
        body: JSON.stringify({ enabled: false }),
      })
    );
  });

  it('updates isolated strategy params and surfaces HTTP 400 errors', async () => {
    fetchMock.mockResolvedValueOnce(
      mockJsonResponse({
        id: 'arb_1',
        name: 'Arb',
        enabled: true,
        params: { min_edge_usd: 0.03 },
      })
    );

    const updated = await updateStrategyParams('arb_1', { min_edge_usd: 0.03 });
    expect(updated.params?.min_edge_usd).toBe(0.03);

    fetchMock.mockResolvedValueOnce(
      mockJsonResponse({ error: 'min_edge_usd out of range' }, false, 400, 'Bad Request')
    );

    await expect(
      updateStrategyParams('arb_1', { min_edge_usd: -5 })
    ).rejects.toThrow('min_edge_usd out of range');
  });

  it('engages and resets the kill switch', async () => {
    fetchMock.mockResolvedValueOnce(
      mockJsonResponse({ kill_switch_halted: true, reason: 'emergency halt' })
    );

    const res = await setKillSwitch(true, 'emergency halt');
    expect(res.kill_switch_halted).toBe(true);
    expect(res.reason).toBe('emergency halt');
  });

  it('maps real BacktestReport payload into BacktestRun', async () => {
    fetchMock.mockResolvedValueOnce(
      mockJsonResponse({
        strategy_id: 'arb_1',
        strategy_name: 'Cross Venue Arb',
        params: { min_edge_usd: 0.02 },
        events_processed: 19,
        kill_switch_triggered: false,
        metrics: {
          total_pnl_usd: 12.5,
          realized_pnl_usd: 12.5,
          unrealized_pnl_usd: 0,
          total_fees_usd: 0.8,
          total_trades: 4,
          closing_events: 2,
          win_rate: 1.0,
          profit_factor: 5.0,
          max_drawdown_pct: 0.01,
          sharpe_ratio: 1.8,
        },
        fills: [],
        equity_curve: [
          { timestamp_ms: 1000, equity_usd: 10000, pnl_usd: 0, drawdown_pct: 0 },
          { timestamp_ms: 2000, equity_usd: 10012.5, pnl_usd: 12.5, drawdown_pct: 0.01 },
        ],
        trade_pnls: [6.0, 6.5],
      })
    );

    const run = await runBacktest({
      strategy_id: 'arb_1',
      dataset: 'fed_rate_2025_sample.ndjson',
    });

    expect(run.status).toBe('done');
    expect(run.dataset).toBe('fed_rate_2025_sample.ndjson');
    expect(run.total_pnl).toBe(12.5);
    expect(run.win_rate).toBe(1.0);
    expect(run.total_trades).toBe(4);
    expect(run.sharpe_ratio).toBe(1.8);
    expect(run.pnl_series).toHaveLength(2);
    expect(run.trade_distribution).toEqual([
      { trade_num: 1, pnl: 6.0 },
      { trade_num: 2, pnl: 6.5 },
    ]);
  });

  it('sends optimization grid request and returns report', async () => {
    fetchMock.mockResolvedValueOnce(
      mockJsonResponse({
        train_events: 13,
        validation_events: 6,
        candidates_evaluated: 2,
        ranked: [],
      })
    );

    const report = await runOptimization({
      strategy_id: 'arb_1',
      dataset: 'fed_rate_2025_sample.ndjson',
      grids: [{ name: 'min_edge_usd', values: [0.01, 0.02] }],
      train_ratio: 0.7,
    });

    expect(report.candidates_evaluated).toBe(2);
    expect(report.train_events).toBe(13);
  });

  it('dispatches test webhook alert payload', async () => {
    fetchMock.mockResolvedValueOnce(mockJsonResponse({ status: 'sent' }));

    const res = await sendTestWebhook('https://hooks.slack.com/services/test', 'slack');
    expect(res.status).toBe('sent');
    expect(fetchMock).toHaveBeenCalledWith(
      expect.stringContaining('/api/webhooks/test'),
      expect.objectContaining({
        method: 'POST',
        body: JSON.stringify({
          url: 'https://hooks.slack.com/services/test',
          platform: 'slack',
        }),
      })
    );
  });
});
