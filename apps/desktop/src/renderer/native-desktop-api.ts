/* eslint-disable @typescript-eslint/explicit-function-return-type -- The API object is contextually typed by LnwjudApi. */
import {
  ipcChannels,
  type BackupSummary,
  type DashboardGitSummary,
  type DashboardSnapshot,
  type DoctorReport,
  type InstallActivitySnapshot,
  type LnwjudApi,
  type LogLine,
  type LogSnapshot,
  type ToolCatalogItem,
  type ToolCatalogSnapshot,
  type TunnelStatus,
  type UiLocale,
  type UpdateStatus,
  type WorkspaceSummary,
} from '@lnwjud/ipc-contracts';
import { confirmAction } from './confirm-action.js';
import { copyTextToClipboard } from './clipboard.js';
import { createTranslator } from './i18n/index.js';
import { nativeDashboard, nativeInstallActivity, nativeMcpStatus, nativeTunnelStatus, type NativeDesktopSnapshot } from './native-desktop-state.js';

type RequestFields = Readonly<Record<string, unknown>>;
export type NativeDesktopRequest = <T>(command: string, fields?: RequestFields) => Promise<T>;

interface TauriRendererApi {
  readonly core: {
    invoke<T>(command: 'desktop_request', args: { readonly request: RequestFields }): Promise<T>;
  };
  readonly event: {
    listen<T>(name: string, listener: (event: { readonly payload: T }) => void): Promise<() => void>;
  };
}

interface NativeViewRow {
  readonly title: string;
  readonly detail: string;
  readonly status: string;
  readonly id?: string;
}

interface NativeView {
  readonly rows: readonly NativeViewRow[];
}

export function nativeWindow(): TauriRendererApi | undefined {
  if (typeof window === 'undefined') return undefined;
  return (window as Window & { readonly __TAURI__?: TauriRendererApi }).__TAURI__;
}

export const nativeDesktopRequest: NativeDesktopRequest = <T>(command: string, fields: RequestFields = {}): Promise<T> => {
  const core = nativeWindow()?.core;
  if (core === undefined) return Promise.reject(new Error('The Rust desktop host is unavailable'));
  return core.invoke<T>('desktop_request', { request: { ...fields, command } }).catch((cause: unknown) => {
    if (cause instanceof Error) throw cause;
    if (typeof cause === 'object' && cause !== null && 'message' in cause && typeof cause.message === 'string') {
      const code = 'code' in cause && typeof cause.code === 'string' ? cause.code : null;
      throw new Error(code === null ? cause.message : `${code}: ${cause.message}`);
    }
    throw new Error(typeof cause === 'string' ? cause : 'Native desktop request failed');
  });
};

export async function nativeLogViewerAppearance(): Promise<Pick<DashboardSnapshot, 'locale' | 'hostPlatform'>> {
  if (nativeWindow() === undefined) return window.lnwjud.getDashboard();
  const current = await nativeDesktopRequest<NativeDesktopSnapshot>('snapshot');
  return {
    locale: current.locale,
    hostPlatform: current.platform === 'windows' ? 'win32' : current.platform === 'macos' ? 'darwin' : 'linux',
  };
}

function applicationUpdateStatus(snapshot: NativeDesktopSnapshot): UpdateStatus {
  return {
    phase: 'idle',
    mode: 'download',
    currentVersion: snapshot.version,
    availableVersion: null,
    progressPercent: null,
    lastCheckedAt: null,
    message: null,
    canInstall: false,
  };
}

export function createNativeDesktopApi(request: NativeDesktopRequest, confirm = confirmAction): { api: LnwjudApi; connectedMethods: readonly string[] } {
  let snapshotRequest: Promise<NativeDesktopSnapshot> | null = null;
  const snapshot = (): Promise<NativeDesktopSnapshot> => {
    snapshotRequest ??= request<NativeDesktopSnapshot>('snapshot').finally(() => { snapshotRequest = null; });
    return snapshotRequest;
  };

  async function activeProject(): Promise<string> {
    const current = await snapshot();
    const selected = current.selectedWorkspaceId;
    if (selected === null || !current.activeWorkspaces.includes(selected)) {
      throw new Error('Select an Active Project before starting MCP.');
    }
    return selected;
  }

  let tunnelActionGeneration = 0;

  async function currentTunnel(): Promise<TunnelStatus> {
    return nativeTunnelStatus(await snapshot());
  }

  async function waitForTunnelStart(generation: number, timeoutMs = 15_000, pollIntervalMs = 200): Promise<TunnelStatus> {
    const deadline = Date.now() + timeoutMs;
    let status = await currentTunnel();
    while (status.state === 'starting' && tunnelActionGeneration === generation && Date.now() < deadline) {
      await new Promise<void>((resolve) => { setTimeout(resolve, pollIntervalMs); });
      if (tunnelActionGeneration !== generation) break;
      status = await currentTunnel();
    }
    return status;
  }

  async function dashboard() {
    const current = await snapshot();
    const projected = nativeDashboard(current);
    const [activity, backups, recovery, remoteMcp, processes] = await Promise.all([
      request<Pick<DashboardSnapshot, 'auditEventCount' | 'recentAuditEvents' | 'workLog' | 'inFlight' | 'workLogSessions'>>('getActivitySummary'),
      request<readonly BackupSummary[]>('listBackups'),
      current.selectedWorkspaceId === null
        ? Promise.resolve({ trashRoot: null, trashItems: [], checkpoints: [] })
        : request<DashboardSnapshot['recovery']>('getRecoverySummary', { workspaceId: current.selectedWorkspaceId }).catch(() => ({ trashRoot: null, trashItems: [], checkpoints: [] })),
      request<DashboardSnapshot['remoteMcp']>('getRemoteMcpStatus').catch(() => null),
      request<readonly unknown[]>('listProcesses').catch(() => []),
    ]);
    const status: DashboardSnapshot = {
      ...projected,
      ...activity,
      backups,
      recovery,
      remoteMcp: remoteMcp ?? projected.remoteMcp,
      managedProcessCount: processes.length,
      agentState: activity.inFlight.length > 0 ? 'busy' : projected.agentState,
    };
    if (projected.selectedWorkspace === null) return status;
    try {
      const gitSummary = await request<DashboardGitSummary>('getGitSummary', {
        workspaceId: projected.selectedWorkspace.id,
      });
      return { ...status, gitSummary };
    } catch (error: unknown) {
      const message = error instanceof Error ? error.message : String(error);
      return { ...status, gitSummary: { ...projected.gitSummary, isRepo: false, message } };
    }
  }

  async function toolCatalog(locale: UiLocale): Promise<ToolCatalogSnapshot> {
    const { items } = await request<{ readonly items: readonly ToolCatalogItem[] }>('getNativeToolCatalog');
    return { locale, generatedAt: new Date().toISOString(), items, remediations: [] };
  }

  async function doctor(): Promise<DoctorReport> {
    const view = await request<NativeView>('desktopView', { page: 'doctor' });
    const checkedAt = new Date().toISOString();
    return {
      checks: view.rows.map((row, index) => ({
        id: row.id ?? `native-provider-${index}`,
        title: row.title,
        required: row.id !== undefined,
        status: row.status === 'passed' || row.status === 'available' ? 'pass'
          : row.status === 'failed' ? 'fail' : row.status === 'missing' ? 'warn' : 'unknown',
        summary: row.detail,
        affectedToolNames: [],
        checkedAt,
        durationMs: 0,
      })),
      exitCode: view.rows.every(({ status, id }) => id === undefined || status === 'passed') ? 0 : 1,
    };
  }

  const activityListeners = new Set<(activity: InstallActivitySnapshot) => void>();
  let activityTimer: ReturnType<typeof setTimeout> | null = null;
  let pollingActivity = false;
  let previousOperations = '';
  let confirmedUpdate: string | null = null;

  async function pollActivity(): Promise<void> {
    activityTimer = null;
    pollingActivity = true;
    let interval = 10_000;
    try {
      const current = await snapshot();
      const activity = nativeInstallActivity(current, new Date().toISOString());
      const fingerprint = activity.operations.map(({ kind }) => kind).join(',');
      if (fingerprint !== previousOperations) {
        previousOperations = fingerprint;
        for (const listener of activityListeners) listener(activity);
      }
      const tunnelPhaseState = current.tunnel?.phase.state;
      if (
        activity.operations.length > 0
        || tunnelPhaseState === 'preparing'
        || tunnelPhaseState === 'waitingForDownload'
        || tunnelPhaseState === 'connecting'
        || tunnelPhaseState === 'restarting'
      ) interval = 1_000;
      const pending = current.pendingApprovals?.[0];
      if (pending !== undefined && activityListeners.size > 0) {
        const workspace = current.workspaces.find(({ id }) => id === pending.workspaceId);
        const allow = await confirm(createTranslator(current.locale)('native.approvalRequest', {
          action: JSON.stringify(pending.action),
          target: JSON.stringify(pending.target),
          workspace: JSON.stringify(workspace?.rootPath ?? pending.workspaceId),
          actor: JSON.stringify(pending.actor),
          id: JSON.stringify(pending.approvalId),
        }), current.locale);
        // Only submit the exact ID shown to the operator, never a later queue entry.
        if (activityListeners.size > 0) await request('decideApproval', { approvalId: pending.approvalId, allow });
        interval = 1_000;
        return;
      }
      const update = current.tunnel?.update;
      if (update?.state === 'restartRequired' && update.approval !== confirmedUpdate) {
        confirmedUpdate = update.approval;
        const restart = await confirmAction(createTranslator(current.locale)('settingsPage.confirmAutomaticTunnelRestart', { version: update.to }), current.locale);
        await request('confirmTunnelUpdate', { approval: update.approval, restart });
      }
    } catch (error: unknown) {
      console.warn('Could not refresh managed tunnel status', error);
    } finally {
      pollingActivity = false;
      if (activityListeners.size > 0 && activityTimer === null) {
        activityTimer = setTimeout(() => { void pollActivity(); }, interval);
      }
    }
  }

  let updateStatus: UpdateStatus | null = null;
  const updateListeners = new Set<(status: UpdateStatus) => void>();
  let checkPending: Promise<UpdateStatus> | null = null;
  let installPending: Promise<{ accepted: boolean; status: UpdateStatus }> | null = null;
  let updateTimer: ReturnType<typeof setTimeout> | null = null;
  let updateScheduleGeneration = 0;

  function publishUpdate(status: UpdateStatus): UpdateStatus {
    updateStatus = status;
    for (const listener of updateListeners) listener(status);
    return status;
  }

  function checkAppRelease(current: NativeDesktopSnapshot): Promise<UpdateStatus> {
    if (installPending !== null) return installPending.then(({ status }) => status);
    if (checkPending !== null) return checkPending;
    const previous = updateStatus ?? applicationUpdateStatus(current);
    const t = createTranslator(current.locale);
    publishUpdate({ ...previous, phase: 'checking', canInstall: false, message: t('shell.checkUpdates') });
    checkPending = request<string | null>('checkAppUpdate').then(async (version) => {
      const automatic = version !== null && await request<boolean>('appUpdateCapability').catch(() => false);
      return publishUpdate({
        ...previous,
        phase: version === null ? 'up-to-date' : 'available',
        mode: automatic ? 'platform' : 'download',
        availableVersion: version,
        canInstall: automatic,
        lastCheckedAt: new Date().toISOString(),
        message: version === null ? t('shell.updateCurrent', { version: current.version })
          : automatic ? t('shell.installUpdate', { version }) : t('shell.downloadUpdate', { version }),
      });
    }).catch(() => publishUpdate({
      ...previous,
      phase: 'error',
      canInstall: false,
      lastCheckedAt: new Date().toISOString(),
      message: t('app.updateCheckError'),
    })).finally(() => { checkPending = null; });
    return checkPending;
  }

  function installNativeUpdate(): Promise<{ accepted: boolean; status: UpdateStatus }> {
    if (installPending !== null) return installPending;
    const previous = updateStatus;
    if (previous?.mode !== 'platform' || previous.phase !== 'available' || previous.availableVersion === null) {
      return Promise.reject(new Error('No installable native update is selected'));
    }
    const version = previous.availableVersion;
    installPending = (async () => {
      const current = await snapshot();
      const t = createTranslator(current.locale);
      publishUpdate({ ...previous, phase: 'downloading', canInstall: false, progressPercent: null,
        message: t('shell.downloadUpdate', { version }) });
      const unlisten = await nativeWindow()?.event.listen<{ version: string; percent: number }>(
        'desktop-update-progress', ({ payload }) => {
          const status = updateStatus;
          if (status?.phase !== 'downloading' || payload.version !== version
            || !Number.isInteger(payload.percent) || payload.percent > 100
            || payload.percent <= (status.progressPercent ?? -1)) return;
          publishUpdate({ ...status, progressPercent: payload.percent });
        },
      ).catch(() => undefined);
      try {
        const response = await request<{ accepted: boolean }>('installAppUpdate', { version });
        if (!response.accepted) throw new Error('Update handoff was not accepted');
        return { accepted: true, status: publishUpdate({
          ...previous, phase: 'installing', canInstall: false, message: t('shell.updateInstalling', { version }),
        }) };
      } catch (cause: unknown) {
        const detail = cause instanceof Error ? cause.message
          : typeof cause === 'object' && cause !== null && 'message' in cause ? String(cause.message) : String(cause);
        publishUpdate({ ...previous, phase: 'error', canInstall: false, message: detail });
        throw cause;
      } finally {
        unlisten?.();
      }
    })().finally(() => { installPending = null; });
    return installPending;
  }

  function scheduleAppChecks(startup: boolean): void {
    const generation = ++updateScheduleGeneration;
    if (updateTimer !== null) clearTimeout(updateTimer);
    updateTimer = null;
    void snapshot().then((current) => {
      const settings = current.userSettings;
      if (generation !== updateScheduleGeneration || !settings.updateAutoCheck || updateListeners.size === 0) return;
      updateTimer = setTimeout(() => {
        updateTimer = null;
        void checkAppRelease(current).finally(() => {
          if (generation === updateScheduleGeneration) scheduleAppChecks(false);
        });
      }, startup && settings.updateCheckOnStartup ? 0 : settings.updateIntervalMinutes * 60_000);
    }).catch(console.warn);
  }

  const logListeners = new Set<(line: LogLine) => void>();
  let logTimer: ReturnType<typeof setTimeout> | null = null;
  let pullingLogs = false;
  let lastLogId = 0;

  async function getLogSnapshot(): Promise<LogSnapshot> {
    const current = await request<LogSnapshot>('getLogSnapshot');
    for (const line of current.lines) lastLogId = Math.max(lastLogId, line.id);
    return current;
  }

  async function pollLogs(): Promise<void> {
    pullingLogs = true;
    logTimer = null;
    let interval = typeof document !== 'undefined' && document.hidden ? 5_000 : 1_500;
    try {
      const { lines } = await request<Pick<LogSnapshot, 'lines'>>('getLogEvents', { afterId: lastLogId });
      if (logListeners.size === 0) return;
      for (const line of lines) {
        if (line.id <= lastLogId) continue;
        lastLogId = line.id;
        for (const callback of logListeners) callback(line);
      }
      if (lines.length >= 256) interval = 0;
      else if (lines.length > 0) interval = Math.min(interval, 500);
    } catch {
      interval = 5_000;
    } finally {
      pullingLogs = false;
      if (logListeners.size > 0 && logTimer === null) {
        logTimer = setTimeout(() => { void pollLogs(); }, interval);
      }
    }
  }

  const methods = {
    listWorkspaces: async () => {
      const current = await snapshot();
      return [...current.workspaces, ...current.archivedWorkspaces];
    },
    addWorkspace: async ({ rootPath }) => {
      const workspace = await request<WorkspaceSummary>('addProject', { path: rootPath });
      if ((await snapshot()).mcpUrl === null) {
        await request('startMcp', { workspaceId: workspace.id }).catch(console.warn);
      }
      return workspace;
    },
    selectWorkspace: ({ workspaceId }) => request<WorkspaceSummary>('selectWorkspace', { workspaceId }),
    setWorkspaceActive: async ({ workspaceId, active }) => {
      await request('setProjectAccess', { workspaceId, enabled: active });
      const workspace = (await snapshot()).workspaces.find(({ id }) => id === workspaceId);
      if (workspace === undefined) throw new Error('Project is no longer registered');
      return { workspace, active };
    },
    setWorkspaceArchived: ({ workspaceId, archived }) => request<WorkspaceSummary>('setWorkspaceArchived', { workspaceId, archived }),
    deleteWorkspace: ({ workspaceId, userConfirmed }) => request('deleteWorkspace', { workspaceId, userConfirmed }),
    getDashboard: dashboard,
    setPermissionProfile: ({ profile }) => request('setPermissionProfile', { profile }),
    setStdioPolicy: ({ profile, strictRoots, allowedRoots }) => request('setStdioPolicy', { profile, strictRoots, allowedRoots }),
    createBackup: () => request<BackupSummary>('createBackup'),
    getGitDiff: ({ workspaceId, path, staged }) => request('getGitDiff', {
      workspaceId, path, ...(staged === undefined ? {} : { staged }),
    }),
    setLocale: async ({ locale }) => {
      await request('setLocale', { locale });
      return { locale };
    },
    setUserSettings: async ({ settings }): ReturnType<LnwjudApi['setUserSettings']> => {
      const saved = await request<Awaited<ReturnType<LnwjudApi['setUserSettings']>>>('setUserSettings', { settings });
      scheduleAppChecks(false);
      return saved;
    },
    startMcp: async ({ workspaceId }) => {
      // The process credential returned by the native runtime is kept at the host boundary.
      await request('startMcp', { workspaceId });
      return nativeMcpStatus(await snapshot());
    },
    stopMcp: async () => {
      await request('stopMcp');
      return nativeMcpStatus(await snapshot());
    },
    restartMcp: async () => {
      const workspaceId = await activeProject();
      await request('stopMcp');
      await request('startMcp', { workspaceId });
      return nativeMcpStatus(await snapshot());
    },
    saveTunnelApiKey: async ({ apiKey }) => {
      await request('saveOpenAiTunnelKey', { runtimeKey: apiKey.trim() });
      return { saved: true };
    },
    configureTunnelProfile: ({ tunnelId }) => request('configureSavedOpenAiTunnel', { tunnelId }),
    setTunnelClientPath: async ({ clientPath }) => {
      const path = clientPath.trim();
      const selection = path.length === 0 ? { mode: 'auto' } : { mode: 'manual', path };
      await request('setDependencyPath', { provider: 'tunnel_client', selection });
      return { clientPath: path };
    },
    chooseTunnelClientPath: () => request('chooseTunnelClientPath'),
    chooseWorkflowDataFile: () => request('chooseWorkflowDataFile'),
    startTunnel: async () => {
      const generation = ++tunnelActionGeneration;
      await request('startTunnel', { provider: 'tunnel_client', workspaceId: await activeProject() });
      return waitForTunnelStart(generation);
    },
    stopTunnel: async () => {
      tunnelActionGeneration += 1;
      await request('stopTunnel');
      return currentTunnel();
    },
    getTunnelStatus: currentTunnel,
    openExternalSetupPage: async ({ target }) => {
      await request('openExternalSetupPage', { target });
      return { opened: true };
    },
    getUpdateStatus: async () => {
      if (updateStatus !== null) return updateStatus;
      const current = await snapshot();
      return updateStatus ??= applicationUpdateStatus(current);
    },
    checkForUpdates: async () => {
      if (installPending !== null) return (await installPending).status;
      const previous = updateStatus;
      const status = previous?.phase === 'available' ? previous : await checkAppRelease(await snapshot());
      if (status.phase === 'available' && status.availableVersion !== null && previous?.phase === 'available' && !status.canInstall) {
        await request('openAppRelease', { version: status.availableVersion });
      }
      return status;
    },
    getInstallActivity: async () => nativeInstallActivity(await snapshot(), new Date().toISOString()),
    getToolCatalog: ({ locale }) => toolCatalog(locale),
    openToolSetupTarget: async ({ target }) => {
      if (!['git_download', 'ripgrep_releases', 'windows_optional_features'].includes(target)) throw new Error('Unknown tool setup target');
      await request('openExternalSetupPage', { target });
      return { opened: true as const };
    },
    copyToolCommand: async ({ commandId }) => {
      const commands = new Map([
        ['check_git', 'git --version'],
        ['check_ripgrep', 'rg --version'],
        ['install_wsl', 'wsl --install'],
        ['enable_windows_sandbox', 'Enable-WindowsOptionalFeature -Online -FeatureName Containers-DisposableClientVM -All'],
      ]);
      const command = commands.get(commandId);
      if (command === undefined) throw new Error('Unknown tool command id');
      if (commandId === 'enable_windows_sandbox' && (await snapshot()).platform !== 'windows') throw new Error('Windows Sandbox is unavailable on this platform');
      if (!await copyTextToClipboard(command)) throw new Error('Could not copy the setup command');
      return { copied: true as const };
    },
    setToolAvailability: ({ name, enabled }) => request('setNativeToolAvailability', { name, enabled }),
    resetToolAvailability: ({ name }) => request('setNativeToolAvailability', { name }),
    runDoctor: doctor,
    recheckToolCatalog: async ({ locale }) => {
      const [catalog, report] = await Promise.all([toolCatalog(locale), doctor()]);
      return { catalog, doctor: report };
    },
    setUnrestrictedMode: ({ enabled }) => request('setUnrestrictedMode', { enabled }),
    setAiDeletePolicy: (fields) => request('setAiDeletePolicy', { ...fields }),
    purgeRecoveryData: (fields) => request('purgeRecoveryData', { ...fields }),
    scheduleRestoreBackup: (fields) => request('scheduleRestoreBackup', { ...fields }),
    restoreCheckpoint: (fields) => request('restoreCheckpoint', { ...fields }),
    restoreRecoveryItem: (fields) => request('restoreRecoveryItem', { ...fields }),
    clearWorkLog: (fields) => request('clearWorkLog', { ...fields }),
    getCallHistory: (fields) => request('getCallHistory', { ...fields }),
    getDoctorGoals: (fields) => request('getDoctorGoals', { ...fields }),
    getTaskResult: (fields) => request('getTaskResult', { ...fields }),
    restoreTaskCheckpoint: (fields) => request('restoreTaskCheckpoint', { ...fields }),
    cancelOwnedGoalTask: (fields) => request('cancelOwnedGoalTask', { ...fields }),
    getResourceSnapshot: (fields) => request('getResourceSnapshot', { ...fields }),
    resolveActivityTargetDetail: (fields) => request('resolveActivityTargetDetail', { ...fields }),
    searchActivityTargetDetails: (fields) => request('searchActivityTargetDetails', { ...fields }),
    inspectWorkflowChoices: (fields) => request('inspectWorkflowChoices', { ...fields }),
    generateWorkflowMapping: (fields) => request('generateWorkflowMapping', { ...fields }),
    listWorkflowTemplates: ({ workspaceId }) => request('listWorkflowTemplates', { workspaceId }),
    prepareWorkflow: (fields) => request('prepareWorkflow', { ...fields }),
    listProcesses: () => request('listProcesses'),
    startProcess: ({ workspaceId, mode }) => request('startProcess', { workspaceId, mode }),
    stopProcess: ({ processId }) => request('stopProcess', { processId }),
    beginTunnelOAuthLogin: () => request('beginTunnelOAuthLogin'),
    getTunnelOAuthLoginStatus: () => request('getTunnelOAuthLoginStatus'),
    cancelTunnelOAuthLogin: () => request('cancelTunnelOAuthLogin'),
    switchTunnelAuthToLegacy: async () => {
      await request('switchTunnelAuthToLegacy');
      return currentTunnel();
    },
    logoutTunnelOAuth: async () => {
      await request('logoutTunnelOAuth');
      return currentTunnel();
    },
    getRemoteMcpStatus: () => request('getRemoteMcpStatus'),
    installRemoteMcpProvider: () => request('installRemoteMcpProvider'),
    saveRemoteMcpAuthtoken: ({ authtoken }) => request('saveRemoteMcpAuthtoken', { authtoken }),
    setRemoteMcpPublicOrigin: ({ publicOrigin }) => request('setRemoteMcpPublicOrigin', { publicOrigin }),
    setRemoteMcpTransport: ({ transport }) => request('setRemoteMcpTransport', { transport }),
    startRemoteMcp: () => request('startRemoteMcp'),
    stopRemoteMcp: () => request('stopRemoteMcp'),
    resetRemoteMcpOAuth: () => request('resetRemoteMcpOAuth'),
    factoryReset: () => request('factoryReset'),
    installUpdate: installNativeUpdate,
    getPortableMigrationStatus: () => request('getPortableMigrationStatus'),
    dismissPortableMigrationPrompt: () => request('dismissPortableMigrationPrompt'),
    importExistingProfileIntoPortable: (fields) => request('importExistingProfileIntoPortable', { ...fields }),
    getMutationApprovalPrompt: () => request('getMutationApprovalPrompt'),
    resolveMutationApprovalPrompt: ({ approved }) => request('resolveMutationApprovalPrompt', { approved }),
    launchManagedBrowser: () => request('launchManagedBrowser'),
    installPdfProvider: () => request('installPdfProvider'),
    exportWorkLog: (fields) => request('exportWorkLog', { ...fields }),
    captureIncident: () => request('captureIncident'),
    getLogSnapshot,
    loadLogSessionHistory: (fields) => request('loadLogSessionHistory', { ...fields }),
    clearLogBuffer: (fields) => request('clearLogBuffer', { ...fields }),
    exportLogs: (fields) => request('exportLogs', { ...fields }),
    openLogViewer: () => request('openLogViewer'),
    onInstallActivity: (callback: (activity: InstallActivitySnapshot) => void) => {
      activityListeners.add(callback);
      if (activityTimer === null && !pollingActivity) {
        activityTimer = setTimeout(() => { void pollActivity(); }, 100);
      }
      return () => {
        activityListeners.delete(callback);
        if (activityListeners.size === 0 && activityTimer !== null) {
          clearTimeout(activityTimer);
          activityTimer = null;
        }
      };
    },
    onUpdateStatus: (callback: (status: UpdateStatus) => void) => {
      updateListeners.add(callback);
      if (updateListeners.size === 1) scheduleAppChecks(true);
      return () => {
        updateListeners.delete(callback);
        if (updateListeners.size === 0) {
          updateScheduleGeneration += 1;
          if (updateTimer !== null) clearTimeout(updateTimer);
          updateTimer = null;
        }
      };
    },
    onLogEvent: (callback) => {
      logListeners.add(callback);
      if (logTimer === null && !pullingLogs) {
        logTimer = setTimeout(() => { void pollLogs(); }, 100);
      }
      return () => {
        logListeners.delete(callback);
        if (logListeners.size === 0 && logTimer !== null) {
          clearTimeout(logTimer);
          logTimer = null;
        }
      };
    },
  } satisfies Partial<LnwjudApi>;

  const connectedMethods = Object.keys(methods);
  type UnavailableMethod = Exclude<keyof LnwjudApi, keyof typeof methods>;
  const unavailable = Object.fromEntries(Object.keys(ipcChannels).filter((name) => !(name in methods)).map((name) => [
    name, () => Promise.reject(new Error(`The native desktop host does not implement ${name}`)),
  ])) as Record<UnavailableMethod, () => Promise<never>>;
  return { api: { ...unavailable, ...methods }, connectedMethods };
}

export function installNativeDesktopApi(): void {
  if (window.lnwjud !== undefined || nativeWindow() === undefined) return;
  const { api } = createNativeDesktopApi(nativeDesktopRequest);
  Object.defineProperty(window, 'lnwjud', { value: Object.freeze(api) });
}
