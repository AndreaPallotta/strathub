import { create } from 'zustand';
import { mapDaemonFill, mapDaemonPosition } from '../api/engine';
import type {
  BacktestRun,
  EngineConnectionStatus,
  EngineSnapshot,
  PnlPoint,
  Position,
  Strategy,
  Trade,
  TradingMode,
} from '../types/engine';

const BACKTESTS_STORAGE_KEY = 'strathub_persistent_backtests';

function loadPersistedBacktests(): BacktestRun[] {
  try {
    if (typeof window !== 'undefined' && typeof localStorage !== 'undefined') {
      const raw = localStorage.getItem(BACKTESTS_STORAGE_KEY);
      return raw ? JSON.parse(raw) : [];
    }
    return [];
  } catch (err) {
    console.warn('Failed to load persisted backtests', err);
    return [];
  }
}

function savePersistedBacktests(runs: BacktestRun[]) {
  try {
    if (typeof window !== 'undefined' && typeof localStorage !== 'undefined') {
      localStorage.setItem(BACKTESTS_STORAGE_KEY, JSON.stringify(runs));
    }
  } catch (err) {
    console.warn('Failed to save persisted backtests', err);
  }
}

export interface EngineRuntimeState {
  mode?: TradingMode;
  running?: boolean;
  killSwitchHalted?: boolean;
  killSwitchReason?: string | null;
}

interface EngineState {
  connectionStatus: EngineConnectionStatus;
  mode: TradingMode;
  running: boolean;
  killSwitchHalted: boolean;
  killSwitchReason: string | null;
  datasets: string[];
  pnlSeries: PnlPoint[];
  strategyPnl: Record<string, PnlPoint[]>;
  strategies: Strategy[];
  positions: Position[];
  trades: Trade[];
  backtests: BacktestRun[];
  logs: string[];
  selectedStrategyId: string | null;
  metrics?: {
    lastCpu: number;
    lastMemGb: number | null;
    ts: number;
  };
}

interface EngineActions {
  setConnectionStatus: (status: EngineConnectionStatus) => void;
  setEngineRuntimeState: (runtime: EngineRuntimeState) => void;
  setDatasets: (datasets: string[]) => void;
  hydrateFromSnapshot: (snapshot: EngineSnapshot) => void;
  addPnlPoint: (point: PnlPoint) => void;
  addStrategyPnlPoint: (strategyId: string, point: PnlPoint) => void;
  setStrategies: (strategies: Strategy[]) => void;
  upsertStrategy: (strategy: Strategy) => void;
  setPositions: (positions: Position[]) => void;
  upsertPosition: (position: Position) => void;
  addTrade: (trade: Trade) => void;
  upsertBacktest: (run: BacktestRun) => void;
  addLog: (line: string) => void;
  reset: () => void;
  setSelectedStrategy: (id: string | null) => void;
  setMetrics: (cpu: number, memGb: number | null, ts: number) => void;
}

export type EngineStore = EngineState & EngineActions;

export const useEngineStore = create<EngineStore>((set) => ({
  connectionStatus: 'disconnected',
  mode: 'paper',
  running: false,
  killSwitchHalted: false,
  killSwitchReason: null,
  datasets: [],
  pnlSeries: [],
  strategyPnl: {},
  strategies: [],
  positions: [],
  trades: [],
  backtests: loadPersistedBacktests(),
  logs: [],
  selectedStrategyId: null,
  metrics: undefined,

  setConnectionStatus(status) {
    set({ connectionStatus: status });
  },

  setEngineRuntimeState(runtime) {
    set((state) => ({
      mode: runtime.mode ?? state.mode,
      running: runtime.running ?? state.running,
      killSwitchHalted: runtime.killSwitchHalted ?? state.killSwitchHalted,
      killSwitchReason:
        runtime.killSwitchReason !== undefined
          ? runtime.killSwitchReason
          : state.killSwitchReason,
    }));
  },

  setDatasets(datasets) {
    set({ datasets });
  },

  hydrateFromSnapshot(snapshot) {
    set({
      mode: snapshot.mode,
      running: snapshot.running,
      killSwitchHalted: snapshot.kill_switch_halted,
      killSwitchReason: snapshot.kill_switch_reason,
      strategies: snapshot.strategies ?? [],
      positions: (snapshot.positions ?? []).map(mapDaemonPosition),
      trades: (snapshot.recent_fills ?? []).map(mapDaemonFill).slice(0, 200),
      logs: (snapshot.recent_logs ?? [])
        .map((entry) => `[${entry.level}] ${entry.message}`)
        .slice(-500),
      metrics: snapshot.metrics
        ? {
            lastCpu: snapshot.metrics.cpu_pct,
            lastMemGb: snapshot.metrics.memory_gb,
            ts: snapshot.metrics.timestamp_ms,
          }
        : undefined,
    });
  },

  addPnlPoint(point) {
    set((state) => ({
      pnlSeries: [...state.pnlSeries, point],
    }));
  },

  addStrategyPnlPoint(strategyId, point) {
    set((state) => {
      const existing = state.strategyPnl[strategyId] ?? [];
      return {
        strategyPnl: {
          ...state.strategyPnl,
          [strategyId]: [...existing, point],
        },
      };
    });
  },

  setStrategies(strategies) {
    set({ strategies });
  },

  upsertStrategy(strategy) {
    set((state) => {
      const idx = state.strategies.findIndex((s) => s.id === strategy.id);
      if (idx === -1) {
        return { strategies: [...state.strategies, strategy] };
      }
      const copy = [...state.strategies];
      copy[idx] = { ...copy[idx], ...strategy };
      return { strategies: copy };
    });
  },

  setPositions(positions) {
    set({ positions });
  },

  upsertPosition(position) {
    set((state) => {
      const idx = state.positions.findIndex(
        (p) =>
          p.instrument === position.instrument &&
          p.strategy_id === position.strategy_id
      );
      if (idx === -1) {
        return { positions: [...state.positions, position] };
      }
      const copy = [...state.positions];
      copy[idx] = { ...copy[idx], ...position };
      return { positions: copy };
    });
  },

  addTrade(trade) {
    const MAX_TRADES = 200;
    set((state) => {
      const next = [trade, ...state.trades];
      if (next.length > MAX_TRADES) next.length = MAX_TRADES;
      return { trades: next };
    });
  },

  upsertBacktest(run) {
    set((state) => {
      const idx = state.backtests.findIndex((b) => b.id === run.id);
      let updated: BacktestRun[];
      if (idx === -1) {
        updated = [run, ...state.backtests];
      } else {
        const copy = [...state.backtests];
        copy[idx] = { ...copy[idx], ...run };
        updated = copy;
      }
      savePersistedBacktests(updated);
      return { backtests: updated };
    });
  },

  addLog(line) {
    const MAX_LOGS = 500;
    set((state) => {
      const next = [...state.logs, line];
      if (next.length > MAX_LOGS) {
        next.splice(0, next.length - MAX_LOGS);
      }
      return { logs: next };
    });
  },

  setSelectedStrategy(id) {
    set({ selectedStrategyId: id });
  },

  reset() {
    set({
      connectionStatus: 'disconnected',
      mode: 'paper',
      running: false,
      killSwitchHalted: false,
      killSwitchReason: null,
      datasets: [],
      pnlSeries: [],
      strategyPnl: {},
      strategies: [],
      positions: [],
      trades: [],
      backtests: [],
      logs: [],
      selectedStrategyId: null,
      metrics: undefined,
    });
    if (typeof window !== 'undefined' && typeof localStorage !== 'undefined') {
      localStorage.removeItem(BACKTESTS_STORAGE_KEY);
    }
  },

  setMetrics(cpu, memGb, ts) {
    set({
      metrics: { lastCpu: cpu, lastMemGb: memGb, ts },
    });
  },
}));
