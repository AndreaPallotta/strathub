import { describe, it, expect, beforeEach } from 'vitest';
import { useEngineStore } from '../engineStore';

describe('engineStore Zustand state', () => {
  beforeEach(() => {
    useEngineStore.getState().reset();
  });

  it('initializes with default disconnected state', () => {
    const state = useEngineStore.getState();
    expect(state.connectionStatus).toBe('disconnected');
    expect(state.strategies).toEqual([]);
    expect(state.positions).toEqual([]);
    expect(state.pnlSeries).toEqual([]);
  });

  it('updates connection status correctly', () => {
    useEngineStore.getState().setConnectionStatus('connected');
    expect(useEngineStore.getState().connectionStatus).toBe('connected');
  });

  it('upserts positions correctly', () => {
    const store = useEngineStore.getState();
    store.upsertPosition({
      instrument: 'KXNFL-CHIEFS',
      strategy_id: 'arb_example',
      size: 10,
      avg_price: 0.52,
      realized_pnl: 0,
      mark: 0.55,
      unrealized_pnl: 0.30,
    });

    expect(useEngineStore.getState().positions.length).toBe(1);
    expect(useEngineStore.getState().positions[0].size).toBe(10);

    // Update existing position
    useEngineStore.getState().upsertPosition({
      instrument: 'KXNFL-CHIEFS',
      strategy_id: 'arb_example',
      size: 20,
      avg_price: 0.50,
      realized_pnl: 1.20,
      mark: 0.60,
      unrealized_pnl: 2.00,
    });

    expect(useEngineStore.getState().positions.length).toBe(1);
    expect(useEngineStore.getState().positions[0].size).toBe(20);
  });

  it('hydrates runtime state, strategies, positions, fills, logs and metrics from snapshot', () => {
    useEngineStore.getState().hydrateFromSnapshot({
      version: '3.0.0-alpha.1',
      mode: 'paper',
      running: true,
      kill_switch_halted: true,
      kill_switch_reason: 'max drawdown hit',
      events_processed: 42,
      cash_usd: 9950,
      equity_usd: 10010,
      total_pnl_usd: 10,
      pnl_timestamp_ms: 1000,
      pnl_breakdown: [{ strategy_id: 'arb_1', sport: null, pnl_usd: 10 }],
      realized_pnl_usd: 5,
      unrealized_pnl_usd: 5,
      total_exposure_usd: 50,
      max_exposure_usd: 5000,
      total_fees_usd: 1.2,
      strategies: [
        { id: 'arb_1', name: 'Arb 1', enabled: true, params: { min_edge_usd: 0.02 } },
        { id: 'arb_2', name: 'Arb 2', enabled: false, params: { min_edge_usd: 0.05 } },
      ],
      positions: [
        {
          key: { strategy_id: 'arb_1', venue: 'kalshi', market_id: 'FED-25', outcome: 'Yes' },
          quantity: 10,
          avg_entry_price: 0.45,
          cost_basis_usd: 4.5,
          realized_pnl_usd: 0,
          fees_paid_usd: 0.1,
          mark_price: 0.5,
        },
      ],
      recent_fills: [
        {
          strategy_id: 'arb_1',
          venue: 'kalshi',
          market_id: 'FED-25',
          outcome: 'Yes',
          side: 'Buy',
          requested_quantity: 10,
          filled_quantity: 10,
          vwap_price: 0.45,
          fee_usd: 0.1,
          timestamp_ms: 1000,
        },
      ],
      recent_logs: [{ timestamp_ms: 1000, level: 'info', message: 'engine booted' }],
      recent_execution_reports: [],
      metrics: {
        timestamp_ms: 1000,
        cpu_pct: 4.5,
        memory_bytes: 1024,
        memory_mb: 1,
        memory_gb: 0.001,
        pid: 123,
      },
    });

    const state = useEngineStore.getState();
    expect(state.mode).toBe('paper');
    expect(state.running).toBe(true);
    expect(state.killSwitchHalted).toBe(true);
    expect(state.killSwitchReason).toBe('max drawdown hit');
    expect(state.strategies).toHaveLength(2);
    expect(state.strategies[0].params?.min_edge_usd).toBe(0.02);
    expect(state.strategies[1].params?.min_edge_usd).toBe(0.05);
    expect(state.positions).toHaveLength(1);
    expect(state.positions[0].instrument).toBe('kalshi:FED-25:Yes');
    expect(state.trades).toHaveLength(1);
    expect(state.logs).toEqual(['[info] engine booted']);
    expect(state.metrics?.lastCpu).toBe(4.5);
    expect(state.pnlSeries).toEqual([{
      t: 1000, pnl: 10, breakdown: [{ strategy_id: 'arb_1', sport: null, pnl_usd: 10 }],
    }]);
    state.addPnlPoint({ t: 900, pnl: 2 }, 41);
    state.addPnlPoint({ t: 1100, pnl: 11, breakdown: [] }, 43);
    expect(useEngineStore.getState().pnlSeries.map((point) => point.t)).toEqual([1000, 1100]);

  });

  it('tracks runtime state, datasets and keeps per-strategy params isolated on update', () => {
    const store = useEngineStore.getState();
    store.setDatasets(['fed_rate_2025_sample.ndjson']);
    store.setEngineRuntimeState({
      running: false,
      killSwitchHalted: true,
      killSwitchReason: 'manual halt',
    });
    store.setStrategies([
      { id: 'arb_1', name: 'Arb 1', enabled: true, params: { min_edge_usd: 0.02 } },
      { id: 'arb_2', name: 'Arb 2', enabled: true, params: { min_edge_usd: 0.04 } },
    ]);
    store.upsertStrategy({
      id: 'arb_1',
      name: 'Arb 1',
      enabled: true,
      params: { min_edge_usd: 0.08 },
    });

    const state = useEngineStore.getState();
    expect(state.datasets).toEqual(['fed_rate_2025_sample.ndjson']);
    expect(state.killSwitchHalted).toBe(true);
    expect(state.killSwitchReason).toBe('manual halt');
    expect(state.strategies.find((s) => s.id === 'arb_1')?.params?.min_edge_usd).toBe(0.08);
    expect(state.strategies.find((s) => s.id === 'arb_2')?.params?.min_edge_usd).toBe(0.04);
  });
});
