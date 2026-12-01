import { existsSync } from 'node:fs';
import path from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ManagedDependency } from '../src/main/managed-dependency.js';

const execute = vi.hoisted(() => vi.fn());
vi.mock('node:child_process', async () => {
  const { promisify } = await import('node:util');
  return { execFile: Object.assign(() => undefined, { [promisify.custom]: execute }) };
});
vi.mock('node:fs', () => ({ existsSync: vi.fn(() => true) }));

const dependencies = new Set<ManagedDependency>();

afterEach(() => {
  for (const dependency of dependencies) dependency.close();
  dependencies.clear();
  vi.resetAllMocks();
  vi.mocked(existsSync).mockReturnValue(true);
});

describe('managed tunnel dependency updates', () => {
  it('checks upstream on launch with an existing cache and keeps Start waiting for installation', async () => {
    const dataPath = path.resolve('managed-dependencies-test');
    const cached = path.join(dataPath, 'runtime', 'tunnel-client', 'v1.0.0-old', 'tunnel-client.exe');
    const latest = path.join(dataPath, 'runtime', 'tunnel-client', 'v1.1.0-new', 'tunnel-client.exe');
    const binding = (version: string, executable: string): { stdout: string } => ({
      stdout: JSON.stringify({ mode: 'auto', staged: { version, path: executable, releaseSha256: 'a'.repeat(64) } }),
    });
    let resolveDownload!: (value: ReturnType<typeof binding>) => void;
    const download = new Promise<ReturnType<typeof binding>>((resolve) => { resolveDownload = resolve; });
    execute.mockResolvedValueOnce(binding('v1.0.0', cached)).mockReturnValueOnce(download);
    const activity = vi.fn();
    const approve = vi.fn();
    const dependency = new ManagedDependency({
      runtime: 'lnwjud-runtime.exe',
      dataPath,
      provider: 'tunnel-client',
      manualPath: (): null => null,
      onActivity: activity,
      onUpdate: async (_version, select): Promise<void> => { approve.mockImplementation(select); },
      onError: vi.fn(),
    });
    dependencies.add(dependency);

    const launch = dependency.checkForUpdates();
    await vi.waitFor(() => expect(execute.mock.calls[1]?.[1] ?? []).toContain('--provision-tunnel-client'));
    expect(activity).toHaveBeenCalledExactlyOnceWith(true);
    const startReady = vi.fn();
    const waitForStart = dependency.ensure().then(startReady);
    expect(startReady).not.toHaveBeenCalled();

    resolveDownload(binding('v1.1.0', latest));
    await Promise.all([launch, waitForStart]);

    expect(activity.mock.calls).toEqual([[true], [false]]);
    expect(dependency.path()).toBe(cached);
    expect(dependency.latestVersion()).toBe('v1.1.0');
    approve();
    expect(dependency.path()).toBe(latest);
  });

  it('keeps a verified cloudflared available when the upstream check fails', async () => {
    const dataPath = path.resolve('managed-dependencies-test');
    const cached = path.join(dataPath, 'runtime', 'cloudflared', '2026.10.0-cache', 'cloudflared.exe');
    execute.mockResolvedValueOnce({
      stdout: JSON.stringify({ mode: 'auto', staged: { version: '2026.10.0', path: cached, releaseSha256: 'a'.repeat(64) } }),
    }).mockRejectedValueOnce(new Error('offline'));
    const onError = vi.fn();
    const onActivity = vi.fn();
    const dependency = new ManagedDependency({
      runtime: 'lnwjud-runtime.exe', dataPath, provider: 'cloudflared', manualPath: (): null => null, onActivity, onError,
    });
    dependencies.add(dependency);

    await dependency.checkForUpdates();
    await dependency.ensure();

    expect(execute).toHaveBeenCalledTimes(2);
    expect(dependency.path()).toBe(cached);
    expect(dependency.selectedVersion()).toBe('2026.10.0');
    expect(dependency.latestVersion()).toBeNull();
    expect(onActivity.mock.calls).toEqual([[true], [false]]);
    expect(onError).toHaveBeenCalledWith('offline');
  });

  it.each(['tunnel-client', 'cloudflared'] as const)('skips managed checks when %s has a saved manual path', async (provider) => {
    const dataPath = path.resolve('managed-dependencies-test');
    const onActivity = vi.fn();
    const dependency = new ManagedDependency({
      runtime: 'lnwjud-runtime.exe',
      dataPath,
      provider,
      manualPath: (): string => path.join(dataPath, 'user-selected.exe'),
      onActivity,
      onError: vi.fn(),
    });
    dependencies.add(dependency);

    await dependency.checkForUpdates();
    await dependency.ensure();

    expect(execute).not.toHaveBeenCalled();
    expect(onActivity).not.toHaveBeenCalled();
  });
});
