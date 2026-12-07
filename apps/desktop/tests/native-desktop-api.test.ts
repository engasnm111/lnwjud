import type { UserSettings } from '@lnwjud/ipc-contracts';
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
