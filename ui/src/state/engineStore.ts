import { create } from 'zustand';
import { mapDaemonFill, mapDaemonPosition } from '../api/engine';
import type {
  BacktestRun,
  EngineConnectionStatus,
  EngineSnapshot,
  PnlPoint,
  Position,
  ShadowSessionStatus,
  Strategy,
  Trade,
  TradingMode,
} from '../types/engine';

const BACKTESTS_STORAGE_KEY = 'strathub_persistent_backtests';
const MAX_PNL_POINTS = 20_000;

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

interface EngineRuntimeState {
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
  eventsProcessed: number;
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
  shadowSession: ShadowSessionStatus | null;
}

interface EngineActions {
  setConnectionStatus: (status: EngineConnectionStatus) => void;
  setEngineRuntimeState: (runtime: EngineRuntimeState) => void;
  setDatasets: (datasets: string[]) => void;
  hydrateFromSnapshot: (snapshot: EngineSnapshot) => void;
  addPnlPoint: (point: PnlPoint, eventIndex?: number) => void;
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
  setShadowSession: (session: ShadowSessionStatus | null) => void;
}

export type EngineStore = EngineState & EngineActions;

export const useEngineStore = create<EngineStore>((set) => ({
  connectionStatus: 'disconnected',
  mode: 'paper',
  running: false,
  killSwitchHalted: false,
  killSwitchReason: null,
  eventsProcessed: 0,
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
  shadowSession: null,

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
    set((state) => {
      let pnlSeries = snapshot.events_processed < state.eventsProcessed ? [] : state.pnlSeries;
      if (snapshot.pnl_timestamp_ms != null && snapshot.pnl_breakdown !== undefined
        && (snapshot.events_processed !== state.eventsProcessed || !pnlSeries.at(-1)?.breakdown)) {
        pnlSeries = [...pnlSeries, {
          t: snapshot.pnl_timestamp_ms,
          pnl: snapshot.total_pnl_usd,
          breakdown: snapshot.pnl_breakdown,
        }].slice(-MAX_PNL_POINTS);
      }
      return {
        pnlSeries,
        mode: snapshot.mode,
        running: snapshot.running,
        killSwitchHalted: snapshot.kill_switch_halted,
        killSwitchReason: snapshot.kill_switch_reason,
        eventsProcessed: snapshot.events_processed,
        strategies: snapshot.strategies ?? [],
        positions: (snapshot.positions ?? []).map(mapDaemonPosition),
        trades: (snapshot.recent_fills ?? []).map(mapDaemonFill).slice(-200).reverse(),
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
        shadowSession: snapshot.shadow_session ?? null,
      };
    });
  },

  addPnlPoint(point, eventIndex) {
    set((state) => {
      if (eventIndex !== undefined && eventIndex <= state.eventsProcessed) return state;
      return {
        eventsProcessed: eventIndex ?? state.eventsProcessed + 1,
        pnlSeries: [...state.pnlSeries, point].slice(-MAX_PNL_POINTS),
      };
    });
  },

  addStrategyPnlPoint(strategyId, point) {
    set((state) => {
      const existing = state.strategyPnl[strategyId] ?? [];
      return {
        strategyPnl: {
          ...state.strategyPnl,
          [strategyId]: [...existing, point].slice(-MAX_PNL_POINTS),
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
      if (trade.id && state.trades.some((existing) => existing.id === trade.id)) {
        return state;
      }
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
      eventsProcessed: 0,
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
      shadowSession: null,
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

  setShadowSession(session) {
    set({ shadowSession: session });
  },
}));
