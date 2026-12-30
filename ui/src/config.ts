const engineBase = (import.meta.env.VITE_ENGINE_API_URL?.trim() || import.meta.env.VITE_API_BASE_URL?.trim() || '').replace(/\/+$/, '');
const wsBase = import.meta.env.VITE_WS_BASE_URL?.trim() || undefined;
const derivedWsUrl = wsBase
  ? `${wsBase.replace(/\/+$/, '')}/ws`
  : `${engineBase.replace(/^http/, 'ws')}/ws`;

export const API_BASE_URL = `${engineBase}/api`;
export const WS_BASE_URL = wsBase ?? engineBase.replace(/^http/, 'ws');
const sameOriginWs = typeof window === 'undefined'
  ? 'ws://127.0.0.1:8765/ws'
  : `${window.location.protocol === 'https:' ? 'wss:' : 'ws:'}//${window.location.host}/ws`;
export const ENGINE_WS_URL = import.meta.env.VITE_ENGINE_WS_URL?.trim() || (wsBase || engineBase ? derivedWsUrl : sameOriginWs);
export const ENGINE_API_PREFIX = API_BASE_URL;
