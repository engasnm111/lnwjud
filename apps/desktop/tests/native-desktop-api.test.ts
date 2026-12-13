import type { InstallActivitySnapshot, LogLine, UserSettings } from '@lnwjud/ipc-contracts';
import { describe, expect, it, vi } from 'vitest';
import { createNativeDesktopApi } from '../src/renderer/native-desktop-api.js';
import { nativeDashboard, nativeInstallActivity, type NativeDesktopSnapshot } from '../src/renderer/native-desktop-state.js';

const savedSettings: UserSettings = {
  customPermission: { read: 'ALLOW', write: 'ASK', execute: 'ASK', dangerous: 'DENY' },
  desktopFullBypassAll: false,
  stdioFullBypassAll: false,
  mcpCallTimeoutMs: 60_000,
  mcpIdleTimeoutMs: 300_000,
  processTimeoutMs: 3_600_000,
  mcpPollWaitSeconds: 5,
  shellSynchronousWaitSeconds: 60,
  capabilityRoots: [],
  pdfProviderPath: '',
  lspCommands: {},
  mcpHttpPort: 0,
  mcpAllowedHostnames: [],
  codexToolsEnabled: false,
  ponytailMode: 'off',
  updateAutoCheck: false,
  updateCheckOnStartup: true,
  updateIntervalMinutes: 30,
  updateAutoDownload: false,
  closeBehavior: 'quit',
  launchAtStartup: false,
  startMinimized: false,
  tunnelAutoReconnect: true,
  tunnelMaxAutoRestarts: 5,
  recoveryRetentionDays: 30,
  extensions: { mode: 'enable_all', disabledServers: [], enabledServers: [], disabledSkillRoots: [], extraSkillRoots: [], extraMcpServers: [] },
};

const workspace = {
  id: 'workspace-id',
  displayName: 'Legacy project',
  rootPath: 'C:/workspace',
  realRootPath: 'C:/workspace',
  createdAt: '2025-01-01T00:00:00.000Z',
};

const snapshot: NativeDesktopSnapshot = {
  version: '6.0.0',
  platform: 'windows',
  architecture: 'x86_64',
  locale: 'en',
  selectedWorkspaceId: workspace.id,
  activeWorkspaces: [workspace.id],
  workspaces: [workspace],
  archivedWorkspaces: [{ ...workspace, id: 'archive-id', archivedAt: '2025-02-01T00:00:00.000Z' }],
  userSettings: savedSettings,
  mcpUrl: null,
  dependencySettings: { tunnel_client: { mode: 'auto' }, cloudflare: { mode: 'auto' } },
  dependencies: { tunnel_client: { state: 'checking' } },
  tunnel: null,
  tunnelCredentialPresent: true,
  openaiTunnelId: null,
};

describe('the original renderer on the Rust desktop host', () => {
  it.each([true, false])('requires confirmation before re-adding a removed project (link history %s)', async (linkHistory) => {
    const calls: string[] = [];
    const confirm = vi.fn().mockResolvedValueOnce(false).mockResolvedValueOnce(true);
    const { api } = createNativeDesktopApi(async <T>(command: string, fields?: Readonly<Record<string, unknown>>) => {
      calls.push(command);
      if (command === 'snapshot') return snapshot as T;
      if (command === 'addProject' && fields?.confirmation !== 'bound') return { confirmation: 'bound', linkHistory } as T;
      return workspace as T;
    }, confirm);
    await expect(api.addWorkspace(workspace)).rejects.toMatchObject({ name: 'AbortError' });
    expect(calls).toEqual(['addProject', 'snapshot']);
    expect(confirm.mock.calls[0]?.[0]).toContain(workspace.rootPath);
    expect(confirm.mock.calls[0]?.[0]).toContain(linkHistory ? 'link its previous history' : 'separate history');
    await expect(api.addWorkspace(workspace)).resolves.toEqual(workspace);
    expect(calls.slice(2)).toEqual(['addProject', 'snapshot', 'addProject', 'snapshot', 'startMcp']);
  });

  it('changes only the requested provider or ECC preference and returns the new catalog state', async () => {
    const calls: unknown[] = [];
    const toolGroup = { id: 'office', supported: true, enabled: true, requiresOptIn: true };
    const { api } = createNativeDesktopApi(async <T>(command: string, fields?: unknown) => {
      calls.push([command, fields]);
      return (command === 'getNativeToolCatalog' ? { items: [{ name: 'office', toolGroup }] } : true) as T;
    });
    expect(api.setToolGroupEnabled).toBeTypeOf('function');
    for (const group of ['office', 'browser', 'codex', 'wsl', 'ecc'] as const) {
      for (const enabled of [true, false]) {
        await api.setToolGroupEnabled!({ group, enabled });
        expect(calls.pop()).toEqual(group === 'ecc'
          ? ['setUserSettings', { settings: { eccEnabled: enabled } }]
          : ['setOptionalProvider', { provider: group, enabled }]);
      }
    }
    expect(calls).toEqual([]);
    expect((await api.getToolCatalog({ locale: 'th' })).items[0]?.toolGroup).toEqual(toolGroup);
  });

  it('propagates provider setup failures instead of reporting success', async () => {
    const { api } = createNativeDesktopApi(async () => { throw new Error('Unsupported platform'); });
    await expect(api.setToolGroupEnabled!({ group: 'wsl', enabled: true })).rejects.toThrow('Unsupported platform');
  });

  it.each(['windows', 'linux'] as const)('separates update discovery from confirmed %s installation and deduplicates both', async (platform) => {
    let progress: (event: { payload: { version: string; percent: number } }) => void = () => {
      throw new Error('The progress listener must be registered before the download begins');
    };
    const unlisten = vi.fn();
    const listen = vi.fn(async (_event: string, callback: typeof progress) => {
      progress = callback;
      return unlisten;
    });
    const invoke = vi.fn(async (command: string, fields?: Readonly<Record<string, unknown>>) => {
      if (command === 'snapshot') return { ...snapshot, platform };
      if (command === 'checkAppUpdate') return '6.0.1';
      if (command === 'appUpdateCapability') return true;
      if (command === 'installAppUpdate') {
        expect(fields).toEqual({ version: '6.0.1' });
        for (const [version, percent] of [
          ['6.0.1', 0], ['6.0.1', 50], ['6.0.2', 70],
          ['6.0.1', 40], ['6.0.1', 101], ['6.0.1', 100],
        ] as const) progress({ payload: { version, percent } });
        return { accepted: true };
      }
      throw new Error('Unexpected native operation: ' + command);
    });
    const { api } = createNativeDesktopApi(<T>(command: string, fields?: Readonly<Record<string, unknown>>) =>
      invoke(command, fields).then((value) => value as T));
    vi.stubGlobal('window', { __TAURI__: { event: { listen } } });
    const percentages: (number | null)[] = [];
    const unsubscribe = api.onUpdateStatus((status) => {
      if (status.phase === 'downloading') percentages.push(status.progressPercent);
    });
    try {
      const [checkedFirst, checkedSecond] = await Promise.all([api.checkForUpdates(), api.checkForUpdates()]);
      expect(checkedFirst).toMatchObject({ phase: 'available', mode: 'platform', availableVersion: '6.0.1', canInstall: true });
      expect(checkedSecond).toEqual(checkedFirst);
      expect(invoke.mock.calls.some(([command]) => command === 'installAppUpdate')).toBe(false);
      expect(invoke.mock.calls.some(([command]) => command === 'openAppRelease')).toBe(false);

      const [installedFirst, installedSecond] = await Promise.all([api.installUpdate(), api.installUpdate()]);
      expect(installedFirst.status).toMatchObject({ phase: 'installing', mode: 'platform', availableVersion: '6.0.1', canInstall: false });
      expect(installedSecond.status).toEqual(installedFirst.status);
      expect(invoke.mock.calls.filter(([command]) => command === 'installAppUpdate')).toHaveLength(1);
      expect(invoke.mock.calls.some(([command]) => command === 'openAppRelease')).toBe(false);
      expect(listen).toHaveBeenCalledWith('desktop-update-progress', expect.any(Function));
      expect(percentages).toEqual([null, 0, 50, 100]);
      expect(unlisten).toHaveBeenCalledTimes(1);
    } finally {
      unsubscribe();
      vi.unstubAllGlobals();
    }
  });

  it.each([true, false])('binds the explicit operator decision (%s) to the displayed native approval ID', async (allow) => {
    vi.useFakeTimers();
    const pending = { approvalId: 'approval-1', workspaceId: workspace.id, actor: 'cli-mcp-stdio', action: 'write_file', target: 'protected.txt' };
    let decided = false;
    let resolveDecision!: (value: boolean) => void;
    const confirm = vi.fn<(message: string, locale: 'th' | 'en') => Promise<boolean>>(() => new Promise<boolean>(resolve => { resolveDecision = resolve; }));
    const invoke = vi.fn(async (command: string, fields?: Readonly<Record<string, unknown>>) => {
      if (command === 'snapshot') return { ...snapshot, pendingApprovals: decided ? [] : [pending] };
      if (command === 'decideApproval') {
        expect(fields).toEqual({ approvalId: pending.approvalId, allow });
        decided = true;
        return true;
      }
      throw new Error('Unexpected native operation: ' + command);
    });
    const { api } = createNativeDesktopApi(<T>(command: string, fields?: Readonly<Record<string, unknown>>) =>
      invoke(command, fields).then(value => value as T), confirm);
    const unsubscribe = api.onInstallActivity(() => undefined);
    try {
      await vi.advanceTimersByTimeAsync(100);
      expect(confirm).toHaveBeenCalledTimes(1);
      expect(confirm.mock.calls[0]?.[0]).toContain(pending.approvalId);
      expect(confirm.mock.calls[0]?.[0]).toContain(pending.target);
      expect(invoke.mock.calls.some(([command]) => command === 'decideApproval')).toBe(false);
      resolveDecision(allow);
      await vi.advanceTimersByTimeAsync(1_100);
      expect(invoke.mock.calls.filter(([command]) => command === 'decideApproval')).toHaveLength(1);
      expect(confirm).toHaveBeenCalledTimes(1);
    } finally {
      unsubscribe();
      vi.useRealTimers();
    }
  });

  it('asks again for a tunnel update approval when the host rejected the first submission', async () => {
    vi.useFakeTimers();
    const update = { state: 'restartRequired' as const, approval: 'approval-7', from: '1.0.0', to: '1.0.1' };
    let submissions = 0;
    const confirm = vi.fn(async () => true);
    const invoke = vi.fn(async (command: string, fields?: Readonly<Record<string, unknown>>) => {
      if (command === 'snapshot') {
        return {
          ...snapshot,
          dependencies: {},
          tunnel: { provider: 'tunnel_client' as const, phase: { state: 'connected' as const }, selectedVersion: null, update },
        };
      }
      if (command === 'confirmTunnelUpdate') {
        // Every submission must carry the approval id the host reported plus
        // the operator's restart answer — including the retry.
        expect(fields).toEqual({ approval: update.approval, restart: true });
        submissions += 1;
        // The first submission hits a transient IPC failure, exactly the case
        // that used to poison the approval for the rest of the process.
        if (submissions === 1) throw new Error('CONFLICT');
        return true;
      }
      throw new Error('Unexpected native operation: ' + command);
    });
    const { api } = createNativeDesktopApi(<T>(command: string, fields?: Readonly<Record<string, unknown>>) =>
      invoke(command, fields).then(value => value as T), confirm);
    const unsubscribe = api.onInstallActivity(() => undefined);
    try {
      await vi.advanceTimersByTimeAsync(100);
      expect(confirm).toHaveBeenCalledTimes(1);
      expect(invoke.mock.calls.filter(([command]) => command === 'confirmTunnelUpdate')).toHaveLength(1);

      await vi.advanceTimersByTimeAsync(10_100);
      expect(confirm).toHaveBeenCalledTimes(2);
      const accepted = invoke.mock.calls.filter(([command]) => command === 'confirmTunnelUpdate');
      expect(accepted).toHaveLength(2);
      expect(accepted[1]?.[1]).toEqual({ approval: update.approval, restart: true });

      // Once the host accepted it, later polls stay quiet.
      await vi.advanceTimersByTimeAsync(10_100);
      expect(confirm).toHaveBeenCalledTimes(2);
      expect(invoke.mock.calls.filter(([command]) => command === 'confirmTunnelUpdate')).toHaveLength(2);
    } finally {
      unsubscribe();
      vi.useRealTimers();
    }
  });

  it('delivers the first settled activity snapshot even when nothing is in progress', async () => {
    vi.useFakeTimers();
    const invoke = vi.fn(async (command: string) => {
      if (command === 'snapshot') return { ...snapshot, dependencies: {} };
      throw new Error('Unexpected native operation: ' + command);
    });
    const { api } = createNativeDesktopApi(<T>(command: string) => invoke(command).then(value => value as T));
    const observed: (readonly string[])[] = [];
    const record = (activity: InstallActivitySnapshot): void => {
      observed.push(activity.operations.map(({ kind }) => kind));
    };
    try {
      const first = api.onInstallActivity(record);
      // An idle host produces no change to compare against, so the first
      // poll itself has to be reported. With an empty-string baseline the
      // fingerprint matched and the UI stayed on its loading state forever.
      await vi.advanceTimersByTimeAsync(100);
      expect(observed).toEqual([[]]);

      // Dropping the last listener forgets the baseline, so the next screen
      // that needs activity also gets an answer instead of waiting for a
      // change that never comes.
      first();
      const second = api.onInstallActivity(record);
      await vi.advanceTimersByTimeAsync(100);
      second();
      expect(observed).toEqual([[], []]);
    } finally {
      vi.useRealTimers();
    }
  });

  it('restarts the log cursor when a replaced runtime reports a new ID epoch', async () => {
    vi.useFakeTimers();
    // The previous runtime handed out IDs up to 900; the replacement restarts
    // at 1, exactly as the host does after a desktop restart or update handover.
    const previousEpochLine: LogLine = {
      id: 900, source: 'mcp', timestamp: '2026-12-01T00:00:00Z', level: 'info', text: 'before restart', workspaceId: null, sessionId: null,
    };
    const replay: LogLine[] = [1, 2].map((id) => ({
      id, source: 'mcp' as const, timestamp: '2026-12-01T00:05:00Z', level: 'info' as const, text: `after restart ${id}`, workspaceId: null, sessionId: null,
    }));
    const afterIds: number[] = [];
    const invoke = vi.fn(async (command: string, fields?: Readonly<Record<string, unknown>>) => {
      if (command === 'getLogSnapshot') return { lines: [previousEpochLine], tunnelLogPath: null, tunnelLogExists: false };
      if (command === 'getLogEvents') {
        const afterId = fields?.afterId as number;
        afterIds.push(afterId);
        return afterId >= 900 ? { lines: replay, reset: true } : { lines: [], reset: false };
      }
      throw new Error('Unexpected native operation: ' + command);
    });
    const { api } = createNativeDesktopApi(<T>(command: string, fields?: Readonly<Record<string, unknown>>) =>
      invoke(command, fields).then((value) => value as T));
    const order: string[] = [];
    try {
      await api.getLogSnapshot();
      const unsubscribeReset = api.onLogReset?.(() => { order.push('reset'); });
      const unsubscribe = api.onLogEvent((line) => { order.push(`line:${line.id}`); });
      await vi.advanceTimersByTimeAsync(100);
      // Without the reset the retained cursor (900) filtered out both lines of
      // the replacement runtime and the stream stayed empty for good.
      expect(order).toEqual(['reset', 'line:1', 'line:2']);
      expect(afterIds).toEqual([900]);
      await vi.advanceTimersByTimeAsync(500);
      expect(afterIds).toEqual([900, 2]);
      unsubscribe();
      unsubscribeReset?.();
    } finally {
      vi.useRealTimers();
    }
  });

  it('discards an in-flight page after clearing logs and detects overlapping IDs in a replacement runtime', async () => {
    vi.useFakeTimers();
    try {
      let resolveOld!: (value: unknown) => void;
      const pending = new Promise<unknown>(resolve => { resolveOld = resolve; });
      let polls = 0;
      const invoke = vi.fn(async (command: string) => {
        if (command === 'getLogSnapshot') return { epoch: 'old', lines: [{ id: 7 }] };
        if (command === 'clearLogBuffer') return { cleared: true };
        if (command === 'getLogEvents') {
          polls++;
          if (polls === 1) return pending;
          return { epoch: polls === 2 ? 'second' : 'third', lines: [{ id: 8 }] };
        }
        throw new Error(command);
      });
      const { api } = createNativeDesktopApi(<T>(command: string) => invoke(command).then(v => v as T));
      await api.getLogSnapshot();
      const events: string[] = [];
      const stop = api.onLogEvent(line => events.push(String(line.id)));
      const stopReset = api.onLogReset?.(() => events.push('reset'));
      await vi.advanceTimersByTimeAsync(100);
      await api.clearLogBuffer({ source: 'process' });
      resolveOld({ lines: [{id: 7} as LogLine], tunnelLogPath: null, tunnelLogExists: false });
      await vi.advanceTimersByTimeAsync(1500);
      expect(events).toEqual(['reset', '8']);
      await vi.advanceTimersByTimeAsync(500);
      expect(events).toEqual(['reset', '8', 'reset', '8']);
      stop(); stopReset?.();
    } finally { vi.useRealTimers(); }
  });

  it('resets the log cursor after importing a portable profile', async () => {
    vi.useFakeTimers();
    const afterIds: number[] = [];
    const invoke = vi.fn(async (command: string, fields?: Readonly<Record<string, unknown>>) => {
      if (command === 'getLogSnapshot') {
        return { lines: [{ id: 40, source: 'mcp', timestamp: '2026-12-01T00:00:00Z', level: 'info', text: 'imported', workspaceId: null, sessionId: null }], tunnelLogPath: null, tunnelLogExists: false };
      }
      if (command === 'getLogEvents') {
        afterIds.push(fields?.afterId as number);
        return { lines: [], reset: false };
      }
      if (command === 'importExistingProfileIntoPortable') return { workspaceCount: 2 };
      throw new Error('Unexpected native operation: ' + command);
    });
    const { api } = createNativeDesktopApi(<T>(command: string, fields?: Readonly<Record<string, unknown>>) =>
      invoke(command, fields).then((value) => value as T));
    let resets = 0;
    try {
      await api.getLogSnapshot();
      const unsubscribeReset = api.onLogReset?.(() => { resets += 1; });
      const unsubscribe = api.onLogEvent(() => undefined);
      await vi.advanceTimersByTimeAsync(100);
      expect(afterIds).toEqual([40]);

      expect(await api.importExistingProfileIntoPortable({ sourcePath: 'C:/previous-profile' })).toEqual({ workspaceCount: 2 });
      expect(resets).toBe(1);
      await vi.advanceTimersByTimeAsync(1_500);
      // The imported profile brings its own runtime session, so polling resumes
      // from the start of that stream instead of the discarded cursor.
      expect(afterIds).toEqual([40, 0]);
      unsubscribe();
      unsubscribeReset?.();
    } finally {
      vi.useRealTimers();
    }
  });

  it.each(['windows', 'linux', 'macos'] as const)('keeps browser download fallback for unsupported %s installations', async (platform) => {
    const invoke = vi.fn(async (command: string) => {
      if (command === 'snapshot') return { ...snapshot, platform };
      if (command === 'checkAppUpdate') return '6.0.1';
      if (command === 'appUpdateCapability') return false;
      if (command === 'openAppRelease') return null;
      throw new Error('Unexpected native operation: ' + command);
    });
    const { api } = createNativeDesktopApi(<T>(command: string) => invoke(command).then((value) => value as T));
    expect(await api.checkForUpdates()).toMatchObject({ phase: 'available', mode: 'download', canInstall: false });
    await api.checkForUpdates();
    expect(invoke.mock.calls.filter(([command]) => command === 'openAppRelease')).toHaveLength(1);
    expect(invoke.mock.calls.some(([command]) => command === 'installAppUpdate')).toBe(false);
  });

  it('passes through the selected workspace, saved settings and archived projects', async () => {
    const invoke = vi.fn(async () => snapshot);
    const { api } = createNativeDesktopApi(<T>(command: string) => invoke(command).then((value) => value as T));
    expect(await api.listWorkspaces()).toEqual([...snapshot.workspaces, ...snapshot.archivedWorkspaces]);
    const dashboard = nativeDashboard(snapshot);
    expect(dashboard.selectedWorkspace).toEqual(workspace);
    expect(dashboard.activeWorkspaces).toEqual([workspace]);
    expect(dashboard.settings).toEqual(savedSettings);
    expect(dashboard.tunnel).toMatchObject({ hasApiKey: true, profileExists: false });
  });

  it('preserves persisted native call target details and failure diagnostics in the work log', async () => {
    const targetDetail = { detailRef: 'call-1', itemCount: 1, preview: ['README.md'], legacyIncomplete: false };
    const invoke = vi.fn(async (command: string) => {
      switch (command) {
        case 'snapshot': return snapshot;
        case 'getActivitySummary': return { auditEventCount: 1, recentAuditEvents: [], workLog: [{ id: 'event-1', callId: 'call-1', toolName: 'read_file', workspaceId: workspace.id, sessionId: 'session-1', kind: 'error', durationMs: 5, timestamp: '2026-12-01T01:00:00Z', resultCode: 'FILE_NOT_FOUND', errorMessage: 'File was not found', targetSummary: 'README.md', targetDetail }], inFlight: [] };
        case 'listBackups': return [];
        default: throw new Error('Optional request unavailable');
      }
    });
    const { api } = createNativeDesktopApi(<T>(command: string) => invoke(command).then((value) => value as T));
    expect((await api.getDashboard()).workLog).toEqual([expect.objectContaining({
      callId: 'call-1', sessionId: 'session-1', resultCode: 'FILE_NOT_FOUND', errorMessage: 'File was not found', targetSummary: 'README.md', targetDetail,
    })]);
  });

  it('isolates dashboard failures, masks details and only counts active processes after recovery', async () => {
    let offline = true;
    const invoke = async (command: string): Promise<unknown> => {
      if (command === 'snapshot') return snapshot;
      if (command === 'listBackups') return [];
      if (offline) throw new Error('native diagnostics contain sensitive data');
      if (command === 'getActivitySummary') return { auditEventCount: 3, recentAuditEvents: [], workLog: [], inFlight: [] };
      if (command === 'listProcesses') return [{ state: 'running' }, { state: 'stopped' }, { state: 'failed' }];
      if (command === 'getGitSummary') return { isRepo: false };
      if (command === 'getRecoverySummary') return { trashItems: [], checkpoints: [] };
      return {};
    };
    const { api } = createNativeDesktopApi(<T>(command: string) => invoke(command) as Promise<T>);
    const partial = await api.getDashboard();
    expect(partial.unavailableSources).toEqual(['activity', 'recovery', 'remoteMcp', 'processes', 'git']);
    expect(JSON.stringify(partial)).not.toContain('sensitive data');
    expect(partial.gitSummary.isRepo).toBeUndefined();
    offline = false;
    const fresh = await api.getDashboard();
    expect(fresh.unavailableSources).toEqual([]);
    expect(fresh.managedProcessCount).toBe(1);
    expect(fresh.gitSummary.isRepo).toBe(false);
  });

  it('uses native probe timestamps and distinguishes previously observed dependencies', async () => {
    const checkedAt = '2026-12-12T00:01:02Z';
    const { api } = createNativeDesktopApi(async <T>() => ({ rows: [
      { id: 'database', title: 'SQLite', status: 'passed', detail: 'ok', checkedAt, durationMs: 1.24 },
      { title: 'Cloudflare Tunnel', status: 'available', detail: 'Verified' },
    ] } as T));
    const report = await api.runDoctor();
    expect(report.checks[0]).toMatchObject({ checkedAt, durationMs: 1.24, source: 'probe' });
    expect(report.checks[1]).toMatchObject({ source: 'dependency', required: false });
  });

  it('connects native Doctor and blocked tools to their matching settings without changing permissions', async () => {
    const { api } = createNativeDesktopApi(async <T>(command: string) => {
      if (command === 'desktopView') return { rows: [
        { title: 'Cloudflare Tunnel', status: 'missing', detail: 'Missing' },
        { title: 'Verified', status: 'available', detail: 'Ready' },
      ] } as T;
      if (command === 'getNativeToolCatalog') return { items: [
        { name: 'protected', readiness: 'blocked', remediationIds: [] },
        { name: 'available', readiness: 'ready', remediationIds: [] },
      ] } as T;
      throw new Error(command);
    });
    for (const locale of ['th', 'en'] as const) {
      const { catalog, doctor } = await api.recheckToolCatalog({ locale, requirementIds: [] });
      const lookup = (id: string | undefined): string | undefined => catalog.remediations.find((item) => item.id === id)?.actions.find((a) => a.kind === 'open_settings')?.target;
      expect(lookup(doctor.checks[0]?.remediationId)).toBe('tunnel');
      expect(doctor.checks[1]?.remediationId).toBeUndefined();
      expect(lookup(catalog.items[0]?.remediationIds[0])).toBe('security');
      expect(catalog.items[1]?.remediationIds).toEqual([]);
    }
  });

  it('keeps startup usable when backup listing fails and clears the warning after retry', async () => {
    let failed = true;
    const secret = 'do-not-export-this-secret';
    const invoke = vi.fn(async (command: string) => {
      if (command === 'snapshot') return snapshot;
      if (command === 'getActivitySummary') return { auditEventCount: 2, recentAuditEvents: [], workLog: [], inFlight: [] };
      if (command === 'listBackups') {
        if (failed) throw new Error('NOT_FOUND: File operation failed (os error 2): ' + secret);
        return [];
      }
      throw new Error('Optional request unavailable');
    });
    const { api } = createNativeDesktopApi(<T>(command: string) => invoke(command).then(value => value as T));

    const degraded = await api.getDashboard();
    expect(degraded.selectedWorkspace).toEqual(workspace);
    expect(degraded.auditEventCount).toBe(2);
    expect(degraded.backups).toEqual([]);
    expect(degraded.backupListError).toContain('NOT_FOUND');
    expect(degraded.backupListError).not.toContain(secret);

    failed = false;
    const recovered = await api.getDashboard();
    expect(recovered.backupListError).toBeNull();
    expect(recovered.selectedWorkspace).toEqual(workspace);
  });

  it('does not mask core snapshot errors as an optional backup listing warning', async () => {
    const invoke = vi.fn(async (command: string) => {
      if (command === 'snapshot') throw new Error('NOT_FOUND: active profile database is missing');
      return [];
    });
    const { api } = createNativeDesktopApi(<T>(command: string) => invoke(command).then(value => value as T));
    await expect(api.getDashboard()).rejects.toThrow('active profile database is missing');
    expect(invoke.mock.calls.map(([command]) => command)).not.toContain('listBackups');
  });

  it('projects saved destructive preferences instead of resetting the settings controls', async () => {
    const initial = nativeDashboard(snapshot).destructiveDeletePolicy;
    const policy = { ...initial, approvals: { ...initial.approvals, delete_file: true, git_rm: true, shell_rmdir: true } };
    const invoke = vi.fn(async (command: string) => {
      if (command === 'snapshot') return { ...snapshot, allowAiDelete: true, destructiveDeletePolicy: policy };
      if (command === 'getActivitySummary') return { auditEventCount: 0, recentAuditEvents: [], workLog: [], inFlight: [], workLogSessions: [] };
      if (command === 'listBackups') return [];
      if (command === 'listProcesses') return [];
      throw new Error('Optional fixture command unavailable');
    });
    const { api } = createNativeDesktopApi(<T>(command: string) => invoke(command).then(value => value as T));
    const current = await api.getDashboard();
    expect(current.allowAiDelete).toBe(true);
    expect(current.destructiveDeletePolicy).toEqual(policy);
    expect(nativeDashboard(snapshot).destructiveDeletePolicy).toEqual(initial);
  });

  it('keeps the selected tunnel version separate from a staged update', () => {
    const current = nativeDashboard({
      ...snapshot,
      dependencies: {
        cloudflare: { state: 'checking' },
        tunnel_client: {
          state: 'available',
          binding: { mode: 'auto', staged: { path: 'C:/tools/v0.0.21.exe', version: 'v0.0.21' } },
        },
      },
      tunnel: {
        provider: 'tunnel_client',
        phase: { state: 'connected' },
        selectedVersion: 'v0.0.20',
        update: { state: 'deferred', version: 'v0.0.21' },
      },
    });
    expect(current.tunnel.clientVersions).toEqual({ selection: 'auto', selected: 'v0.0.20', latest: 'v0.0.21' });
    expect(nativeInstallActivity(snapshot, '2026-11-30T00:00:00.000Z').operations.map(({ kind }) => kind)).toEqual(['tunnel-client']);
  });

  it('keeps the projected cloudflared versions when the live Remote MCP status omits them', async () => {
    const invoke = vi.fn(async (command: string) => {
      if (command === 'snapshot') {
        return {
          ...snapshot,
          dependencies: {
            cloudflare: { state: 'available', binding: { mode: 'auto', staged: { path: '/tools/cloudflared', version: '2026.11.3' } } },
          },
        };
      }
      if (command === 'getActivitySummary') return { auditEventCount: 0, recentAuditEvents: [], workLog: [], inFlight: [], workLogSessions: [] };
      if (command === 'listBackups') return [];
      if (command === 'listProcesses') return [];
      // The host status carries runtime state only; the dependency-version
      // projection is produced by the renderer snapshot.
      if (command === 'getRemoteMcpStatus') {
        return {
          state: 'running', provider: 'cloudflare', transport: 'cloudflare', installed: true,
          automaticInstallAvailable: false, automaticInstallMethod: null, hasAuthtoken: false, ngrokPath: null,
          localMcpUrl: 'http://127.0.0.1:4100/mcp', localGatewayUrl: 'http://127.0.0.1:4100/oauth',
          configuredGatewayUrl: 'http://127.0.0.1:4100/oauth', publicMcpUrl: 'https://mcp.example.test/mcp',
          configuredPublicOrigin: 'https://mcp.example.test', oauthProtected: true, oauthConnected: true,
          autoStartEnabled: false, message: null,
        };
      }
      throw new Error('Optional fixture command unavailable');
    });
    const { api } = createNativeDesktopApi(<T>(command: string) => invoke(command).then((value) => value as T));
    const current = await api.getDashboard();
    expect(current.remoteMcp).toMatchObject({
      state: 'running',
      publicMcpUrl: 'https://mcp.example.test/mcp',
      cloudflaredVersions: { selection: 'auto', selected: '2026.11.3', latest: '2026.11.3' },
    });
  });

  it('maps every observed tunnel dependency state onto a doctor status', async () => {
    const rows = [
      { title: 'Cloudflare Tunnel', detail: 'Verified release 2026.11.3 is ready at /managed/cloudflared', status: 'available' },
      { title: 'OpenAI Secure MCP Tunnel', detail: 'Verifying the managed release', status: 'checking' },
      { title: 'Cloudflare Tunnel (retry)', detail: 'Update check failed (NETWORK_ERROR); verified release v0.0.21 at /managed/tunnel is still usable', status: 'retryPending' },
      { title: 'Cloudflare Tunnel (preview)', detail: 'The managed release is not verified in this preview session', status: 'auto' },
      { title: 'Manual path', detail: '/manual/tunnel', status: 'missing' },
      { title: 'Unavailable dependency', detail: 'No verified release is available (NETWORK_ERROR)', status: 'failed' },
      { title: 'Unreadable row', detail: '', status: 'something-else' },
    ];
    const invoke = vi.fn(async (command: string) => {
      if (command === 'desktopView') return { rows, truncated: false };
      throw new Error('Unexpected native operation: ' + command);
    });
    const { api } = createNativeDesktopApi(<T>(command: string) => invoke(command).then((value) => value as T));
    const report = await api.runDoctor();
    // `available` is what the host now reports for a verified automatic
    // download; before the fix it reported the selected mode ("auto"), which
    // this mapping turned into an unknown check.
    expect(report.checks.map(({ status }) => status)).toEqual(['pass', 'warn', 'warn', 'warn', 'warn', 'fail', 'unknown']);
    expect(report.checks[0]?.summary).toContain('2026.11.3');
  });

  it('routes allowlisted setup targets and copies only fixed remediation commands', async () => {
    const invoke = vi.fn<(command: string, fields?: Readonly<Record<string, unknown>>) => Promise<null>>().mockResolvedValue(null);
    const { api } = createNativeDesktopApi(<T>(command: string, fields?: Readonly<Record<string, unknown>>) => invoke(command, fields).then(value => value as T));
    expect(await api.openToolSetupTarget({ target: 'git_download' })).toEqual({ opened: true });
    expect(invoke).toHaveBeenCalledWith('openExternalSetupPage', { target: 'git_download' });
    await expect(api.openToolSetupTarget({ target: 'https://example.test' })).rejects.toThrow('Unknown tool setup target');
    const writeText = vi.fn<(text: string) => Promise<void>>().mockResolvedValue(undefined);
    vi.stubGlobal('navigator', { clipboard: { writeText } });
    try {
      expect(await api.copyToolCommand({ commandId: 'check_git' })).toEqual({ copied: true });
      expect(writeText).toHaveBeenCalledWith('git --version');
      await expect(api.copyToolCommand({ commandId: 'arbitrary' })).rejects.toThrow('Unknown tool command id');
      expect(writeText).toHaveBeenCalledTimes(1);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('checks the official app release through the host and returns an unavailable method as a real error', async () => {
    const invoke = vi.fn(async (command: string) => {
      if (command === 'snapshot') return snapshot;
      if (command === 'checkAppUpdate') return null;
      throw new Error('Unexpected native operation');
    });
    const { api, connectedMethods } = createNativeDesktopApi(<T>(command: string) => invoke(command).then((value) => value as T));
    expect(await api.checkForUpdates()).toMatchObject({ phase: 'up-to-date', canInstall: false });
    expect(invoke.mock.calls.map(([command]) => command)).toEqual(['snapshot', 'checkAppUpdate']);
    expect(connectedMethods).not.toContain('getPonytailPolicyContext');
    await expect(api.getPonytailPolicyContext({ workspaceId: workspace.id })).rejects.toThrow('getPonytailPolicyContext');
  });

  it('restarts MCP with one atomic request instead of a stop/start pair that clears the tunnel intent', async () => {
    const invoke = vi.fn(async (command: string) => {
      if (command === 'restartMcp') return true;
      if (command === 'snapshot') return { ...snapshot, mcpUrl: 'http://127.0.0.1:49321/mcp' };
      throw new Error('Unexpected native operation: ' + command);
    });
    const { api } = createNativeDesktopApi(<T>(command: string, fields?: Readonly<Record<string, unknown>>) =>
      invoke(command, fields).then((value) => value as T));
    expect(await api.restartMcp()).toMatchObject({ running: true, url: 'http://127.0.0.1:49321/mcp' });
    // `stopMcp` + `startMcp` cleared the persisted tunnel/Remote MCP intent and
    // could leave MCP stopped when the start failed.
    expect(invoke.mock.calls.map(([command]) => command)).toEqual(['restartMcp', 'snapshot']);
  });

  it('waits for tunnel startup settlement through preparing/connecting to running', async () => {
    vi.useFakeTimers();
    const phases = ['preparing', 'connecting', 'connected'] as const;
    let started = false;
    let pollIndex = 0;
    const invoke = vi.fn(async (command: string) => {
      if (command === 'snapshot') {
        const phaseState = started ? phases[Math.min(pollIndex++, phases.length - 1)] : 'stopped';
        return {
          ...snapshot,
          openaiTunnelId: 'tunnel_0123456789abcdef',
          tunnel: started ? { provider: 'tunnel_client', phase: { state: phaseState }, selectedVersion: 'v0.0.20' } : null,
        };
      }
      if (command === 'startTunnel') {
        started = true;
        return { provider: 'tunnel_client', phase: { state: 'preparing' }, selectedVersion: null };
      }
      throw new Error('Unexpected native operation: ' + command);
    });
    const { api } = createNativeDesktopApi(<T>(command: string) => invoke(command).then((value) => value as T));
    try {
      const startPromise = api.startTunnel();
      await vi.advanceTimersByTimeAsync(200);
      await vi.advanceTimersByTimeAsync(200);
      await expect(startPromise).resolves.toMatchObject({ state: 'running', hasApiKey: true, profileExists: true });
    } finally {
      vi.useRealTimers();
    }
  });

  it('returns the terminal error when tunnel startup transitions to failed', async () => {
    vi.useFakeTimers();
    let started = false;
    let pollIndex = 0;
    const invoke = vi.fn(async (command: string) => {
      if (command === 'snapshot') {
        if (!started) return { ...snapshot, openaiTunnelId: 'tunnel_0123456789abcdef' };
        const phase = pollIndex++ === 0 ? { state: 'preparing' } : { state: 'failed', code: 'TUNNEL_AUTH_FAILED' };
        return {
          ...snapshot,
          openaiTunnelId: 'tunnel_0123456789abcdef',
          tunnel: { provider: 'tunnel_client', phase, selectedVersion: null },
        };
      }
      if (command === 'startTunnel') {
        started = true;
        return { provider: 'tunnel_client', phase: { state: 'preparing' }, selectedVersion: null };
      }
      throw new Error('Unexpected native operation: ' + command);
    });
    const { api } = createNativeDesktopApi(<T>(command: string) => invoke(command).then((value) => value as T));
    try {
      const startPromise = api.startTunnel();
      await vi.advanceTimersByTimeAsync(200);
      await expect(startPromise).resolves.toMatchObject({ state: 'error', message: 'TUNNEL_AUTH_FAILED' });
    } finally {
      vi.useRealTimers();
    }
  });

  it('interrupts in-flight startTunnel polling cleanly when stopTunnel is called', async () => {
    vi.useFakeTimers();
    let state: 'stopped' | 'connecting' = 'stopped';
    const invoke = vi.fn(async (command: string) => {
      if (command === 'snapshot') {
        return {
          ...snapshot,
          openaiTunnelId: 'tunnel_0123456789abcdef',
          tunnel: state === 'stopped' ? null : { provider: 'tunnel_client', phase: { state }, selectedVersion: null },
        };
      }
      if (command === 'startTunnel') {
        state = 'connecting';
        return { provider: 'tunnel_client', phase: { state: 'preparing' }, selectedVersion: null };
      }
      if (command === 'stopTunnel') {
        state = 'stopped';
        return true;
      }
      throw new Error('Unexpected native operation: ' + command);
    });
    const { api } = createNativeDesktopApi(<T>(command: string) => invoke(command).then((value) => value as T));
    try {
      const startPromise = api.startTunnel();
      await vi.advanceTimersByTimeAsync(200);
      await expect(api.stopTunnel()).resolves.toMatchObject({ state: 'stopped' });
      await vi.advanceTimersByTimeAsync(200);
      await expect(startPromise).resolves.toMatchObject({ state: 'starting' });
    } finally {
      vi.useRealTimers();
    }
  });

  it('returns starting after 15s if the tunnel is still downloading or connecting without rejecting', async () => {
    vi.useFakeTimers();
    let started = false;
    const invoke = vi.fn(async (command: string) => {
      if (command === 'snapshot') {
        return {
          ...snapshot,
          openaiTunnelId: 'tunnel_0123456789abcdef',
          tunnel: started ? { provider: 'tunnel_client', phase: { state: 'waitingForDownload' }, selectedVersion: null } : null,
        };
      }
      if (command === 'startTunnel') {
        started = true;
        return { provider: 'tunnel_client', phase: { state: 'preparing' }, selectedVersion: null };
      }
      throw new Error('Unexpected native operation: ' + command);
    });
    const { api } = createNativeDesktopApi(<T>(command: string) => invoke(command).then((value) => value as T));
    try {
      const startPromise = api.startTunnel();
      await vi.advanceTimersByTimeAsync(15_200);
      await expect(startPromise).resolves.toMatchObject({ state: 'starting', hasApiKey: true, profileExists: true, message: null });
    } finally {
      vi.useRealTimers();
    }
  });
});
