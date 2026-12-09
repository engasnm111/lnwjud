import { afterEach, describe, expect, it, vi } from 'vitest';
import type { NativeDesktopRequest } from '../src/renderer/native-desktop-api.js';

const startupSettings = {
  updateAutoCheck: true,
  updateCheckOnStartup: true,
  updateIntervalMinutes: 30,
};

/**
 * An in-app update boots the candidate renderer against a staged profile
 * before the update worker promotes it. Anything the renderer starts during
 * that window runs against the profile being replaced, so the activation
 * handshake must gate it. A browser build has no staged-update phase, so these
 * tests load a fresh module registry with a simulated native host.
 */
async function loadNativeApi(): Promise<typeof import('../src/renderer/native-desktop-api.js')> {
  vi.stubGlobal('window', { __TAURI__: { core: {}, event: {} } });
  vi.resetModules();
  return import('../src/renderer/native-desktop-api.js');
}

function trackedRequest(): { readonly request: NativeDesktopRequest; readonly calls: string[] } {
  const calls: string[] = [];
  const request = async (command: string): Promise<unknown> => {
    calls.push(command);
    if (command === 'snapshot') return { locale: 'en', userSettings: startupSettings };
    if (command === 'checkAppUpdate') return null;
    return null;
  };
  return { request: request as unknown as NativeDesktopRequest, calls };
}

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('renderer activation gate', () => {
  it('defers the startup update check until the staged profile is activated', async () => {
    vi.useFakeTimers();
    const module = await loadNativeApi();
    const { request, calls } = trackedRequest();
    const { api } = module.createNativeDesktopApi(request);

    const unsubscribe = api.onUpdateStatus(() => undefined);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(calls).not.toContain('checkAppUpdate');

    module.markRendererActivated();
    await vi.advanceTimersByTimeAsync(1);
    expect(calls.filter((name) => name === 'checkAppUpdate')).toHaveLength(1);

    unsubscribe();
  });

  it('still schedules the startup check when the subscriber mounts after activation', async () => {
    vi.useFakeTimers();
    const module = await loadNativeApi();
    const { request, calls } = trackedRequest();
    const { api } = module.createNativeDesktopApi(request);

    module.markRendererActivated();
    const unsubscribe = api.onUpdateStatus(() => undefined);
    await vi.advanceTimersByTimeAsync(1);
    expect(calls.filter((name) => name === 'checkAppUpdate')).toHaveLength(1);

    unsubscribe();
  });
});
