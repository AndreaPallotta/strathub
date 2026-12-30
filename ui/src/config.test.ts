import { afterEach, expect, it, vi } from 'vitest';

afterEach(() => {
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
  vi.resetModules();
});

it.each([
  ['http:', 'ws:', '127.0.0.1:18766'],
  ['https:', 'wss:', 'dashboard.example'],
])('uses the serving host for a %s trial with blank overrides', async (protocol, socket, host) => {
  vi.stubGlobal('window', { location: { protocol, host } });
  for (const name of ['VITE_ENGINE_API_URL', 'VITE_API_BASE_URL', 'VITE_WS_BASE_URL', 'VITE_ENGINE_WS_URL']) {
    vi.stubEnv(name, '');
  }
  const config = await import('./config');
  expect(config.API_BASE_URL).toBe('/api');
  expect(config.ENGINE_WS_URL).toBe(`${socket}//${host}/ws`);
});

it('uses the configured API host when the socket overrides are whitespace', async () => {
  vi.stubEnv('VITE_ENGINE_API_URL', ' https://engine.example/ ');
  vi.stubEnv('VITE_WS_BASE_URL', ' ');
  vi.stubEnv('VITE_ENGINE_WS_URL', ' ');
  const config = await import('./config');
  expect(config.API_BASE_URL).toBe('https://engine.example/api');
  expect(config.ENGINE_WS_URL).toBe('wss://engine.example/ws');
});

it('honors an explicit socket URL independently of the API and socket base', async () => {
  vi.stubEnv('VITE_ENGINE_API_URL', 'https://engine.example');
  vi.stubEnv('VITE_WS_BASE_URL', 'wss://fallback.example');
  vi.stubEnv('VITE_ENGINE_WS_URL', 'wss://stream.example/session');
  const config = await import('./config');
  expect(config.ENGINE_WS_URL).toBe('wss://stream.example/session');
});
