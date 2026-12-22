import { useEffect } from 'react';
import { ENGINE_WS_URL } from '../config';
import {
  fetchDatasets,
  fetchEngineSnapshot,
  mapDaemonFill,
  mapDaemonPosition,
} from '../api/engine';
import { useEngineStore } from '../state/engineStore';
import type {
  DaemonFill,
  DaemonLogEntry,
  DaemonPosition,
  DaemonProcessMetrics,
  ExecutionReport,
  PnlBreakdown,
  ShadowSessionStatus,
  Strategy,
  TradingMode,
} from '../types/engine';

interface SettlementRecord {
  strategy_id: string;
  venue: string;
  market_id: string;
  outcome: string;
  quantity_settled: number;
  realized_pnl_delta_usd: number;
}

type DaemonWsEvent =
  | {
      type: 'engine_state';
      running: boolean;
      mode: TradingMode;
      kill_switch_halted: boolean;
      kill_switch_reason: string | null;
    }
  | { type: 'strategy_status'; strategy: Strategy }
  | { type: 'position_update'; position: DaemonPosition }
  | { type: 'fill'; fill: DaemonFill }
  | { type: 'settlement'; record: SettlementRecord }
  | { type: 'execution_report'; report: ExecutionReport }
  | {
      type: 'pnl_update';
      timestamp_ms: number;
      equity_usd: number;
      feed_event_index?: number;
      breakdown?: PnlBreakdown[];
      total_pnl_usd: number;
      realized_pnl_usd: number;
      unrealized_pnl_usd: number;
      exposure_usd: number;
      strategy_id?: string;
    }
  | { type: 'metrics'; metrics: DaemonProcessMetrics }
  | { type: 'log'; entry: DaemonLogEntry }
  | { type: 'shadow_session'; session: ShadowSessionStatus };

const INITIAL_RECONNECT_MS = 1000;
const MAX_RECONNECT_MS = 15000;

export function useEngineStream() {
  useEffect(() => {
    let ws: WebSocket | null = null;
    let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
    let reconnectDelay = INITIAL_RECONNECT_MS;
    let disposed = false;
    let snapshotPending = true;
    let queuedEvents: DaemonWsEvent[] = [];

    const store = useEngineStore.getState();

    async function bootstrap() {
      try {
        const snapshot = await fetchEngineSnapshot();
        if (!disposed) {
          store.hydrateFromSnapshot(snapshot);
        }
      } catch (err) {
        if (!disposed) {
          store.addLog(`[ws] Failed to fetch initial snapshot: ${String(err)}`);
        }
      }

      snapshotPending = false;
      const events = queuedEvents;
      queuedEvents = [];
      events.forEach(handleEvent);

      try {
        const datasets = await fetchDatasets();
        if (!disposed) {
          store.setDatasets(datasets);
        }
      } catch (err) {
        if (!disposed) {
          store.addLog(`[ws] Failed to fetch datasets: ${String(err)}`);
        }
      }
    }

    function handleEvent(evt: DaemonWsEvent) {
      const s = useEngineStore.getState();
      switch (evt.type) {
        case 'engine_state':
          s.setEngineRuntimeState({
            mode: evt.mode,
            running: evt.running,
            killSwitchHalted: evt.kill_switch_halted,
            killSwitchReason: evt.kill_switch_reason,
          });
          break;
        case 'strategy_status':
          s.upsertStrategy(evt.strategy);
          break;
        case 'position_update':
          s.upsertPosition(mapDaemonPosition(evt.position));
          break;
        case 'fill':
          s.addTrade(mapDaemonFill(evt.fill));
          break;
        case 'settlement':
          s.addLog(
            `[settlement] ${evt.record.strategy_id} ${evt.record.venue}:${evt.record.market_id}:${evt.record.outcome} qty=${evt.record.quantity_settled} pnl_delta=${evt.record.realized_pnl_delta_usd.toFixed(2)}`
          );
          break;
        case 'execution_report':
          if (evt.report.status !== 'filled') {
            s.addLog(
              `[execution ${evt.report.status}] ${evt.report.strategy_id} ${evt.report.venue}:${evt.report.market_id}:${evt.report.outcome} ${evt.report.side} ${evt.report.filled_quantity}/${evt.report.requested_quantity} ${evt.report.rejection_reason ?? ''}`
            );
          }
          break;
        case 'pnl_update':
          if (evt.strategy_id) {
            s.addStrategyPnlPoint(evt.strategy_id, {
              t: evt.timestamp_ms,
              pnl: evt.total_pnl_usd,
            });
          } else {
            s.addPnlPoint({ t: evt.timestamp_ms, pnl: evt.total_pnl_usd, breakdown: evt.breakdown }, evt.feed_event_index);
          }
          break;
        case 'metrics':
          s.setMetrics(
            evt.metrics.cpu_pct,
            evt.metrics.memory_gb,
            evt.metrics.timestamp_ms
          );
          break;
        case 'log':
          s.addLog(`[${evt.entry.level}] ${evt.entry.message}`);
          break;
        case 'shadow_session':
          s.setShadowSession(evt.session);
          break;
      }
    }

    function connect() {
      if (disposed) return;
      snapshotPending = true;
      queuedEvents = [];
      store.setConnectionStatus('connecting');

      try {
        ws = new WebSocket(ENGINE_WS_URL);
      } catch (err) {
        store.setConnectionStatus('disconnected');
        store.addLog(`[ws] WebSocket creation failed: ${String(err)}`);
        scheduleReconnect();
        return;
      }

      ws.onopen = () => {
        if (disposed) return;
        reconnectDelay = INITIAL_RECONNECT_MS;
        useEngineStore.getState().setConnectionStatus('connected');
        useEngineStore.getState().addLog(`[ws] Connected to ${ENGINE_WS_URL}`);
        void bootstrap();
      };

      ws.onmessage = (message) => {
        if (disposed) return;
        try {
          const parsed = JSON.parse(String(message.data)) as DaemonWsEvent;
          if (parsed && typeof parsed === 'object' && 'type' in parsed) {
            if (snapshotPending) {
              queuedEvents.push(parsed);
            } else {
              handleEvent(parsed);
            }
          }
        } catch (err) {
          useEngineStore
            .getState()
            .addLog(`[ws] Invalid event payload: ${String(err)}`);
        }
      };

      ws.onerror = () => {
        if (!disposed) {
          useEngineStore.getState().setConnectionStatus('disconnected');
        }
      };

      ws.onclose = () => {
        if (disposed) return;
        useEngineStore.getState().setConnectionStatus('disconnected');
        scheduleReconnect();
      };
    }

    function scheduleReconnect() {
      if (disposed) return;
      const delay = reconnectDelay;
      reconnectDelay = Math.min(reconnectDelay * 2, MAX_RECONNECT_MS);
      reconnectTimer = setTimeout(() => {
        connect();
      }, delay);
    }

    connect();

    return () => {
      disposed = true;
      if (reconnectTimer !== null) {
        clearTimeout(reconnectTimer);
      }
      if (ws !== null) {
        ws.close();
      }
    };
  }, []);
}
