import { afterEach, expect, it, vi } from 'vitest';
import { fetchDatasets, fetchEngineSnapshot } from '../api/engine';
import { useEngineStore } from '../state/engineStore';
import type { EngineSnapshot } from '../types/engine';
import { useEngineStream } from './useEngineStream';

const { effect } = vi.hoisted(() => ({ effect: vi.fn() }));
vi.mock('react', () => ({ useEffect: effect }));
vi.mock('../api/engine', async (importOriginal) => ({
  ...await importOriginal<typeof import('../api/engine')>(),
  fetchDatasets: vi.fn().mockResolvedValue([]),
  fetchEngineSnapshot: vi.fn(),
}));

class FakeSocket {
  static instances: FakeSocket[] = [];
  onopen?: () => Promise<void>;
  onclose?: () => void;
  close = vi.fn();

  constructor() {
    FakeSocket.instances.push(this);
  }
}

function snapshot(eventsProcessed: number): EngineSnapshot {
  return {
    version: 'test',
    mode: 'paper',
    running: true,
    kill_switch_halted: false,
    kill_switch_reason: null,
    events_processed: eventsProcessed,
    cash_usd: 100,
    equity_usd: 101,
    total_pnl_usd: 1,
    pnl_timestamp_ms: eventsProcessed,
    pnl_breakdown: [],
    realized_pnl_usd: 1,
    unrealized_pnl_usd: 0,
    total_exposure_usd: 0,
    max_exposure_usd: 0,
    total_fees_usd: 0,
    strategies: [],
    positions: [],
    recent_fills: [],
    recent_logs: [],
    recent_execution_reports: [],
    metrics: {
      timestamp_ms: eventsProcessed,
      cpu_pct: 0,
      memory_bytes: 0,
      memory_mb: 0,
      memory_gb: 0,
      pid: 1,
    },
  };
}

let cleanup: (() => void) | undefined;
afterEach(() => {
  cleanup?.();
  FakeSocket.instances = [];
  vi.unstubAllGlobals();
  vi.useRealTimers();
  vi.clearAllMocks();
});

it('ignores a snapshot that finishes after the socket has been replaced', async () => {
  vi.useFakeTimers();
  vi.stubGlobal('WebSocket', FakeSocket);
  vi.stubGlobal('document', { addEventListener: vi.fn(), removeEventListener: vi.fn() });
  let resolveStale!: (value: EngineSnapshot) => void;
  vi.mocked(fetchDatasets).mockResolvedValueOnce(['new-engine.ndjson']);
  const fetchSnapshot = vi.mocked(fetchEngineSnapshot);
  fetchSnapshot
    .mockReturnValueOnce(new Promise(resolve => { resolveStale = resolve; }))
    .mockResolvedValueOnce(snapshot(80));

  useEngineStream();
  cleanup = effect.mock.calls[0][0]();
  const first = FakeSocket.instances[0];
  const staleRequest = first.onopen?.();
  first.onclose?.();
  expect(fetchSnapshot.mock.calls[0][0]?.aborted).toBe(true);

  await vi.advanceTimersByTimeAsync(1000);
  await FakeSocket.instances[1].onopen?.();
  resolveStale(snapshot(20));
  await staleRequest;

  expect(useEngineStore.getState().connectionStatus).toBe('connected');
  expect(useEngineStore.getState().eventsProcessed).toBe(80);
  expect(useEngineStore.getState().datasets).toEqual(['new-engine.ndjson']);
  expect(fetchDatasets).toHaveBeenCalledTimes(1);
});
