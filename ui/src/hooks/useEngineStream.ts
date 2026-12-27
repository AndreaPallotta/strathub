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
const SNAPSHOT_TIMEOUT_MS = 10000;
const MAX_BOOTSTRAP_EVENTS = 2000;
const STREAM_IDLE_MS = 20000;

export function useEngineStream() {
  useEffect(() => {
    let ws: WebSocket | null = null;
    let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
    let reconnectDelay = INITIAL_RECONNECT_MS;
    let disposed = false;
    let closeConnection: (() => void) | undefined;
    let retryConnection: (() => void) | undefined;
    let lastMessageAt = 0;

    const store = useEngineStore.getState();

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
      store.setConnectionStatus('connecting');

      let socket: WebSocket;
      try {
        socket = new WebSocket(ENGINE_WS_URL);
      } catch (err) {
        store.setConnectionStatus('disconnected');
        store.addLog(`[ws] WebSocket creation failed: ${String(err)}`);
        scheduleReconnect();
        return;
      }

      ws = socket;
      lastMessageAt = Date.now();
      const controller = new AbortController();
      const isCurrent = () => !disposed && ws === socket;
      let snapshotTimer: ReturnType<typeof setTimeout> | undefined;
      let queuedEvents: DaemonWsEvent[] | null = [];
      const disconnect = () => {
        ws = null;
        controller.abort();
        clearTimeout(snapshotTimer);
        queuedEvents = null;
        socket.close();
      };
      const retry = () => {
        if (!isCurrent()) return;
        disconnect();
        store.setConnectionStatus('disconnected');
        scheduleReconnect();
      };
      closeConnection = disconnect;
      retryConnection = retry;

      socket.onopen = async () => {
        if (!isCurrent()) return;
        lastMessageAt = Date.now();
        snapshotTimer = setTimeout(retry, SNAPSHOT_TIMEOUT_MS);
        try {
          const snapshot = await fetchEngineSnapshot(controller.signal);
          if (!isCurrent()) return;
          store.hydrateFromSnapshot(snapshot);
          queuedEvents?.forEach(handleEvent);
          queuedEvents = null;
          reconnectDelay = INITIAL_RECONNECT_MS;
          store.setConnectionStatus('connected');
          store.addLog(`[ws] Connected to ${ENGINE_WS_URL}`);
          void fetchDatasets(controller.signal).then(
            (datasets) => {
              if (isCurrent()) store.setDatasets(datasets);
            },
            (err: unknown) => {
              if (isCurrent()) store.addLog(`[ws] Failed to fetch datasets: ${String(err)}`);
            },
          );
        } catch (err) {
          if (!isCurrent()) return;
          store.addLog(`[ws] Failed to fetch snapshot: ${String(err)}`);
          retry();
        } finally {
          clearTimeout(snapshotTimer);
        }
      };

      socket.onmessage = (message) => {
        if (!isCurrent()) return;
        lastMessageAt = Date.now();
        try {
          const parsed = JSON.parse(String(message.data)) as DaemonWsEvent;
          if (parsed && typeof parsed === 'object' && 'type' in parsed) {
            if (queuedEvents === null) {
              handleEvent(parsed);
            } else if (queuedEvents.length < MAX_BOOTSTRAP_EVENTS) {
              queuedEvents.push(parsed);
            } else {
              retry();
            }
          }
        } catch (err) {
          store.addLog(`[ws] Invalid event payload: ${String(err)}`);
        }
      };

      socket.onerror = retry;
      socket.onclose = retry;
    }

    function scheduleReconnect() {
      if (disposed) return;
      const delay = reconnectDelay;
      reconnectDelay = Math.min(reconnectDelay * 2, MAX_RECONNECT_MS);
      reconnectTimer = setTimeout(() => {
        connect();
      }, delay);
    }

    function checkStreamActivity() {
      if (ws && Date.now() - lastMessageAt > STREAM_IDLE_MS) {
        retryConnection?.();
      }
    }

    connect();
    const activityTimer = setInterval(checkStreamActivity, STREAM_IDLE_MS / 2);
    document.addEventListener('visibilitychange', checkStreamActivity);

    return () => {
      disposed = true;
      if (reconnectTimer !== null) {
        clearTimeout(reconnectTimer);
      }
      clearInterval(activityTimer);
      document.removeEventListener('visibilitychange', checkStreamActivity);
      closeConnection?.();
    };
  }, []);
}
