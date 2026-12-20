const defaultEngineBase = 'http://127.0.0.1:8765';
const defaultWsUrl = 'ws://127.0.0.1:8765/ws';

const engineBase = (import.meta.env.VITE_ENGINE_API_URL ?? import.meta.env.VITE_API_BASE_URL ?? defaultEngineBase).replace(/\/+$/, '');
const wsBase = import.meta.env.VITE_WS_BASE_URL;
const derivedWsUrl = wsBase
  ? `${wsBase.replace(/\/+$/, '')}/ws`
  : `${engineBase.replace(/^http/, 'ws')}/ws`;

export const ENGINE_API_URL = engineBase;
export const API_BASE_URL = `${engineBase}/api`;
export const WS_BASE_URL = wsBase ?? engineBase.replace(/^http/, 'ws');

export const ENGINE_WS_URL = import.meta.env.VITE_ENGINE_WS_URL ?? (import.meta.env.VITE_ENGINE_API_URL || wsBase ? derivedWsUrl : defaultWsUrl);
export const ENGINE_API_PREFIX = API_BASE_URL;
