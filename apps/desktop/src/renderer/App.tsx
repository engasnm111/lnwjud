import { ActionButton } from './features/ui/UiPrimitives.js';
import { confirmAction } from './confirm-action.js';
import { useCallback, useEffect, useLayoutEffect, useRef, useState, type ReactElement } from 'react';
import { APP_VERSION, EMPTY_INSTALL_ACTIVITY, workspaceScopeMatches } from '@lnwjud/ipc-contracts';
import type {
  DashboardSnapshot,
  DestructiveDeletePolicy,
  DoctorReport,
  ToolCatalogSnapshot,
  ToolGroupId,
  ResolvedRemediation,
  LogLine,
  LogSessionSummary,
  LiveLogExportReference,
  LogSource,
  InstallActivitySnapshot,
  PermissionProfileName,
  PortableMigrationStatus,
  PortableProfileImportResult,
  PdfProviderInstallResult,
  UiLocale,
  UpdateStatus,
  UserSettings,
  IncidentClassification,
  ExternalSetupTarget,
  TunnelStatus,
  TunnelOAuthLoginStatus,
  WorkspaceSummary,
  WorkLogEntry,
} from '@lnwjud/ipc-contracts';
import { AppShell, type Screen } from './features/shell/AppShell.js';
import { markRendererActivated, nativeWindow } from './native-desktop-api.js';
import { BootScreen, formatBootFailureMessages } from './features/shell/BootScreen.js';
import { ErrorBanner } from './features/shell/ErrorBanner.js';
import { updateHandoffActive, type ErrorBannerState } from './features/shell/error-banner.js';
import { browserErrorJournalStorage, createErrorReporter, recordErrorJournal } from './features/shell/error-journal.js';
import { WorkflowsPage } from './features/workflows/WorkflowsPage.js';
import { GlobalInstallProgressModal } from './features/shell/GlobalInstallProgressModal.js';
import { ControlCenterPage } from './features/home/ControlCenterPage.js';
import { ProjectsPage } from './features/projects/ProjectsPage.js';
import { GitPage } from './features/git/GitPage.js';
import { WorkLogPage } from './features/worklog/WorkLogPage.js';
import { LiveLogsPage } from './features/live/LiveLogsPage.js';
import type { LogScopeSelection } from './features/live/LogStreamPanel.js';
import { appendLogBatch, applyLogSnapshot, hasTunnelLogLines, rememberLogId } from './features/live/log-buffer.js';
import { SettingsPage, type SettingsFocusTarget, type SettingsSection } from './features/settings/SettingsPage.js';
import { DoctorPanel } from './features/doctor/DoctorPanel.js';
import { DiagnosticsPage } from './features/doctor/DiagnosticsPage.js';
import { ToolsPage } from './features/tools/ToolsPage.js';
import { remediationNavigationForTarget } from './features/tools/remediation-navigation.js';
import { FirstRunTunnelTip } from './features/onboarding/FirstRunTunnelTip.js';
import { PortableProfileMigrationModal } from './features/onboarding/PortableProfileMigrationModal.js';
import { firstRunTunnelTipVisible, onboardingGate, portableMigrationPromptPending } from './features/onboarding/onboarding-gate.js';
import {
  clearGuidedTunnelSetupState,
  guidedTunnelLaunchDecision,
  guidedTunnelPrerequisiteSignature,
  isTunnelConfigured,
  isTunnelRunning,
  readGuidedTunnelSetupState,
  writeGuidedTunnelSetupState,
} from './features/onboarding/guided-tunnel-setup-state.js';
import { createTranslator } from './i18n/index.js';
import { STARTUP_CORE_CHECK_IDS, clearStartupDoctorPassed, markStartupDoctorPassed, startupDoctorCorePassed, startupDoctorNavigationTarget, startupDoctorRequired, startupDoctorRequest, StartupDoctorRequestError } from './features/onboarding/startup-doctor-state.js';
import { McpDashboardState } from './mcp-dashboard-state.js';
import { MutationRevision, RefreshQueue } from './refresh-queue.js';
import { OperatorUpdateIntent, UpdateStatusEventRevision } from './operator-update-intent.js';

const MAX_CLIENT_LOG_LINES = 30_000;

export function App(): ReactElement {
  const [screen, setScreen] = useState<Screen>('home');
  const screenRef = useRef(screen);
  useLayoutEffect(() => { screenRef.current = screen; }, [screen]);
  // An in-app update candidate mounts before the update worker activates its
  // staged profile. Until the host answers `rendererReady` the runtime only
  // serves a read-only preview of the profile being replaced, so startup work
  // that mutates or diagnoses the profile stays deferred.
  const [rendererActivated, setRendererActivated] = useState(() => nativeWindow() === undefined);
  const [dashboard, setDashboard] = useState<DashboardSnapshot | null>(null);
  const lastBackupListError = useRef<string | null>(null);
  const [workspaces, setWorkspaces] = useState<readonly WorkspaceSummary[]>([]);
  const [doctor, setDoctor] = useState<DoctorReport | null>(null);
  const [toolCatalog, setToolCatalog] = useState<ToolCatalogSnapshot | null>(null);
  const [toolCatalogLoading, setToolCatalogLoading] = useState(false);
  const [toolHostSyncNotice, setToolHostSyncNotice] = useState<string | null>(null);
  const [error, setErrorState] = useState<ErrorBannerState | null>(null);
  // A banner names the subsystem that raised it, because a failed in-app
  // update is the only failure with a manual fallback (the releases page).
  // The banner is also the only place a field failure is ever seen: dismissing
  // it drops the state, so the journal keeps what a report has to recover.
  const reportError = createErrorReporter(() => screenRef.current, setErrorState);
  function clearError(): void {
    setErrorState(null);
  }
  const [bootError, setBootError] = useState<string | null>(null);
  const [mcpBusy, setMcpBusy] = useState(false);
  const [tunnelStartPending, setTunnelStartPending] = useState(false);
  const [tunnelStopPending, setTunnelStopPending] = useState(false);
  const tunnelStartOperationRef = useRef<Promise<TunnelStatus> | null>(null);
  const tunnelStopOperationRef = useRef<Promise<void> | null>(null);
  const tunnelBusy = tunnelStartPending || tunnelStopPending;
  const [locale, setLocale] = useState<UiLocale>('th');
  // Reconciliation callbacks outlive a locale change, so they read the latest
  // locale from a ref instead of taking it as a dependency (which would tear
  // down and restart every polling interval on every language switch).
  const localeRef = useRef(locale);
  localeRef.current = locale;
  const [logLines, setLogLines] = useState<readonly LogLine[]>([]);
  const [logEpoch, setLogEpoch] = useState(0);
  const [logSessions, setLogSessions] = useState<readonly LogSessionSummary[]>([]);
  const [tunnelLogPath, setTunnelLogPath] = useState<string | null>(null);
  const [tunnelLogExists, setTunnelLogExists] = useState(false);
  const [incidentClassification, setIncidentClassification] = useState<IncidentClassification | null>(null);
  const [incidentCapturedAt, setIncidentCapturedAt] = useState<string | null>(null);
  const [incidentNotice, setIncidentNotice] = useState<string | null>(null);
  const [incidentBusy, setIncidentBusy] = useState(false);
  const [updateStatus, setUpdateStatus] = useState<UpdateStatus | null>(null);
  const updateStatusEventRevisionRef = useRef(new UpdateStatusEventRevision());
  const [installActivity, setInstallActivity] = useState<InstallActivitySnapshot>(EMPTY_INSTALL_ACTIVITY);
  const tunnelClientUpdating = installActivity.operations.some(({ kind }) => kind === 'tunnel-client');
  const cloudflaredUpdating = installActivity.operations.some(({ kind }) => kind === 'cloudflared');
  const lastDependencyActivity = useRef({ tunnelClientUpdating, cloudflaredUpdating });
  const updateInstallTransitionRef = useRef(false);
  const operatorUpdateIntentRef = useRef(new OperatorUpdateIntent());
  const [firstRunTunnelTipOpen, setFirstRunTunnelTipOpen] = useState(false);
  const [guidedTunnelSetupOpen, setGuidedTunnelSetupOpen] = useState(false);
  const [portableMigration, setPortableMigration] = useState<PortableMigrationStatus | null>(null);
  const [portableMigrationLoaded, setPortableMigrationLoaded] = useState(false);
  const [portableModalDismissed, setPortableModalDismissed] = useState(false);
  const [portableImportBusy, setPortableImportBusy] = useState(false);
  const [portableImportError, setPortableImportError] = useState<string | null>(null);
  const [portableNotice, setPortableNotice] = useState<string | null>(null);
  const [startupDoctorReady, setStartupDoctorReady] = useState(false);
  const [requestedSettingsSection, setRequestedSettingsSection] = useState<{ readonly section: SettingsSection; readonly focus?: SettingsFocusTarget; readonly requestId: number } | undefined>(undefined);
  const incidentBusyRef = useRef(false);
  const refreshQueue = useRef(new RefreshQueue());
  const localeRevisionRef = useRef(new MutationRevision());
  const workLogRevisionRef = useRef(0);
  const mcpDashboardStateRef = useRef(new McpDashboardState());
  const logIds = useRef<Set<number>>(new Set());
  const pendingLogLines = useRef<LogLine[]>([]);
  const logFlushTimer = useRef<number | null>(null);
  const guidedTunnelLaunchSignature = useRef<string | null>(null);
  const startupDoctorVersion = useRef<string | null>(null);
  const settingsRequestId = useRef(0);

  const t = createTranslator(locale);
  const appVersion = dashboard?.appVersion ?? null;
  const selectedWorkspaceId = dashboard?.selectedWorkspace?.id ?? null;
  const projectWorkspaces = workspaces.filter((workspace) => workspace.kind !== 'machine_root' && (workspace.archivedAt === undefined || workspace.archivedAt === null));
  const portablePromptPending = portableMigrationPromptPending(portableMigration, portableModalDismissed);
  const tunnelConfigured = dashboard !== null && isTunnelConfigured(dashboard.tunnel);

  const activateRenderer = useCallback((): void => {
    markRendererActivated();
    setRendererActivated(true);
  }, []);

  const flushPendingLogLines = useCallback((): void => {
    logFlushTimer.current = null;
    if (pendingLogLines.current.length === 0) return;
    const batch = pendingLogLines.current;
    pendingLogLines.current = [];
    setLogLines((previous) => appendLogBatch(previous, batch, MAX_CLIENT_LOG_LINES));
  }, []);

  const appendLogLine = useCallback((line: LogLine): void => {
    if (!rememberLogId(logIds.current, line.id, MAX_CLIENT_LOG_LINES * 2)) return;
    pendingLogLines.current.push(line);
    if (logFlushTimer.current === null) {
      logFlushTimer.current = window.setTimeout(flushPendingLogLines, 40);
    }
  }, [flushPendingLogLines]);

  useEffect(() => {
    let disposed = false;
    const initialRevision = updateStatusEventRevisionRef.current.capture();
    void window.lnwjud.getUpdateStatus().then((status) => {
      if (!disposed && updateStatusEventRevisionRef.current.isCurrent(initialRevision)) {
        updateInstallTransitionRef.current = updateHandoffActive(updateInstallTransitionRef.current, status.phase);
        setUpdateStatus(status);
      }
    }).catch(() => undefined);
    const unsubscribe = window.lnwjud.onUpdateStatus((status) => {
      if (!disposed) {
        updateStatusEventRevisionRef.current.event(status.phase);
        updateInstallTransitionRef.current = updateHandoffActive(updateInstallTransitionRef.current, status.phase);
        setUpdateStatus(status);
        advanceOperatorUpdate(status);
      }
    });
    return (): void => {
      disposed = true;
      unsubscribe();
    };
  }, []);

  const hasDashboard = dashboard !== null;

  useEffect(() => {
    if (!hasDashboard) return;
    let disposed = false;
    let eventSeen = false;
    void window.lnwjud.getInstallActivity().then((snapshot) => {
      if (!disposed && !eventSeen) setInstallActivity(snapshot);
    }).catch(() => undefined);
    const unsubscribe = window.lnwjud.onInstallActivity((snapshot) => {
      eventSeen = true;
      if (!disposed) setInstallActivity(snapshot);
    });
    return (): void => {
      disposed = true;
      unsubscribe();
    };
  }, [hasDashboard]);

  useEffect(() => {
    if (!hasDashboard || !rendererActivated) return;
    let disposed = false;
    let generation = 0;
    const loadLogSnapshot = (): void => {
      const current = ++generation;
      void window.lnwjud.getLogSnapshot().then((snapshot) => {
        if (disposed || generation !== current) return;
        setLogLines((previous) => {
          const merged = applyLogSnapshot(previous, logIds.current, snapshot.lines, MAX_CLIENT_LOG_LINES);
          logIds.current = merged.ids;
          return merged.lines;
        });
        setLogSessions(snapshot.sessions ?? []);
        setTunnelLogPath(snapshot.tunnelLogPath);
        setTunnelLogExists(hasTunnelLogLines(snapshot.lines, snapshot.tunnelLogExists));
      }).catch(() => undefined);
    };
    loadLogSnapshot();
    const unsubscribe = window.lnwjud.onLogEvent((line) => {
      appendLogLine(line);
      if (line.source === 'tunnel') setTunnelLogExists(true);
    });
    const unsubscribeReset = window.lnwjud.onLogReset?.(() => {
      // The runtime process was replaced and its log IDs began again at 1.
      // Keeping the retained lines showed two unrelated runtimes as one
      // continuous stream, and the unchanged dedupe set silently swallowed
      // every line the new epoch then emitted.
      if (logFlushTimer.current !== null) {
        window.clearTimeout(logFlushTimer.current);
        logFlushTimer.current = null;
      }
      pendingLogLines.current = [];
      logIds.current = new Set();
      setLogLines([]);
      setLogSessions([]);
      setLogEpoch((value) => value + 1);
      loadLogSnapshot();
    });
    return (): void => {
      disposed = true;
      unsubscribe();
      unsubscribeReset?.();
      if (logFlushTimer.current !== null) {
        window.clearTimeout(logFlushTimer.current);
        logFlushTimer.current = null;
      }
      pendingLogLines.current = [];
    };
  }, [appendLogLine, hasDashboard, rendererActivated]);

  async function clearLogSource(source: LogSource, scope: LogScopeSelection): Promise<void> {
    clearError();
    try {
      await window.lnwjud.clearLogBuffer({
        source,
        ...(scope.workspaceId === null ? {} : { workspaceId: scope.workspaceId }),
        ...(scope.sessionId === null ? {} : { sessionId: scope.sessionId }),
      });
      pendingLogLines.current = pendingLogLines.current.filter((line) => line.source !== source || !lineMatchesScope(line, scope, workspaces));
      setLogLines((previous) => previous.filter((line) => line.source !== source || !lineMatchesScope(line, scope, workspaces)));
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('error.logBufferClear')));
    }
  }

  async function clearAllLogs(): Promise<void> {
    clearError();
    try {
      await Promise.all((['tunnel', 'mcp', 'process'] as const).map((source) => window.lnwjud.clearLogBuffer({ source })));
      if (logFlushTimer.current !== null) {
        window.clearTimeout(logFlushTimer.current);
        logFlushTimer.current = null;
      }
      pendingLogLines.current = [];
      logIds.current = new Set();
      setLogLines([]);
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('error.logBufferClear')));
    }
  }

  async function exportLogSource(source: LogSource, scope: LogScopeSelection, query: string, lines: readonly LiveLogExportReference[]): Promise<void> {
    clearError();
    try {
      await window.lnwjud.exportLogs({
        source,
        filePath: '',
        locale,
        ...(scope.workspaceId === null ? {} : { workspaceId: scope.workspaceId }),
        ...(scope.sessionId === null ? {} : { sessionId: scope.sessionId }),
        ...(query.trim().length === 0 ? {} : { query: query.trim() }),
        lines,
      });
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('error.logExport')));
    }
  }

  async function popOutLogViewer(): Promise<void> {
    clearError();
    try {
      await window.lnwjud.openLogViewer();
    } catch (cause: unknown) {
      const message = errorMessage(cause, t('error.logViewerOpen'));
      // Before the first dashboard the boot screen owns the window and hides
      // the error banner, so the failure has to land where the operator can
      // still see it next to the Retry/Open Logs actions.
      if (dashboard === null) setBootError(message);
      else reportError(message);
    }
  }

  async function captureIncident(): Promise<void> {
    if (incidentBusyRef.current) return;
    clearError();
    incidentBusyRef.current = true;
    setIncidentBusy(true);
    try {
      const result = await window.lnwjud.captureIncident();
      if (result.exported && !result.cancelled) {
        setIncidentClassification(result.classification);
        setIncidentCapturedAt(result.capturedAt);
        setIncidentNotice(null);
      } else {
        setIncidentNotice(t('live.incident.cancelled'));
      }
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('error.logExport')));
    } finally {
      incidentBusyRef.current = false;
      setIncidentBusy(false);
    }
  }

  const reconcileDashboard = useCallback(async (): Promise<void> => {
    const workLogRevision = workLogRevisionRef.current;
    const mcpStatusRevision = mcpDashboardStateRef.current.captureRevision();
    const localeRevision = localeRevisionRef.current.captureRevision();
    const [dashboardResult, workspacesResult] = await Promise.allSettled([
      window.lnwjud.getDashboard(),
      window.lnwjud.listWorkspaces(),
    ]);
    const failures: string[] = [];
    if (dashboardResult.status === 'fulfilled') {
      const backupError = dashboardResult.value.backupListError ?? null;
      if (backupError !== null) {
        failures.push(backupError);
        if (lastBackupListError.current !== backupError) {
          recordErrorJournal(browserErrorJournalStorage(), {
            at: new Date().toISOString(), source: 'general', screen: screenRef.current,
            message: backupError, site: 'startup:listBackups',
          });
        }
      }
      lastBackupListError.current = backupError;
      // A dashboard request can start before Stop/Restart and finish afterward.
      // Its MCP state must not replace the result of the user's action.
      if (mcpDashboardStateRef.current.isCurrent(mcpStatusRevision)) {
        setDashboard((previous) => {
          if (previous === null || previous.selectedWorkspace?.id !== dashboardResult.value.selectedWorkspace?.id || workLogRevision === workLogRevisionRef.current) return dashboardResult.value;
          return { ...dashboardResult.value, workLog: previous.workLog, inFlight: previous.inFlight, ...(previous.workLogSessions === undefined ? {} : { workLogSessions: previous.workLogSessions }) };
        });
        // A language switch the operator just made is newer than the locale
        // this response observed, so it must not be reverted.
        if (localeRevisionRef.current.isCurrent(localeRevision)) setLocale(dashboardResult.value.locale);
      }
    } else {
      failures.push(errorMessage(dashboardResult.reason, createTranslator(localeRef.current)('error.desktopService')));
    }
    if (workspacesResult.status === 'fulfilled') {
      setWorkspaces(workspacesResult.value);
    } else {
      failures.push(errorMessage(workspacesResult.reason, createTranslator(localeRef.current)('error.desktopService')));
    }
    setBootError(updateInstallTransitionRef.current ? null : formatBootFailureMessages(failures));
  }, []);

  const refresh = useCallback(async (): Promise<void> => {
    // An in-app update hands this profile to the installer; polling the state
    // it is replacing would fight the transition.
    if (updateInstallTransitionRef.current) return;
    // A request that arrives during a background poll is queued instead of
    // dropped, so a mutation is always followed by a reconciliation that
    // started after it.
    await refreshQueue.current.run(reconcileDashboard);
  }, [reconcileDashboard]);

  useEffect(() => {
    const previous = lastDependencyActivity.current;
    lastDependencyActivity.current = { tunnelClientUpdating, cloudflaredUpdating };
    if ((previous.tunnelClientUpdating && !tunnelClientUpdating) || (previous.cloudflaredUpdating && !cloudflaredUpdating)) {
      void refresh();
    }
  }, [tunnelClientUpdating, cloudflaredUpdating, refresh]);

  // A native update closes this renderer's profile soon; background polling
  // during the handoff would only report the install it is replacing.
  const installingUpdate = updateStatus?.phase === 'installing';

  useEffect(() => {
    if (installingUpdate) {
      setBootError(null);
      return;
    }
    void refresh();
    const reconcileInterval = window.setInterval(() => {
      if (document.visibilityState === 'visible') void refresh();
    }, 30_000);
    const refreshOnFocus = (): void => {
      if (document.visibilityState === 'visible') void refresh();
    };
    const refreshOnVisibility = (): void => {
      if (document.visibilityState === 'visible') void refresh();
    };
    window.addEventListener('focus', refreshOnFocus);
    document.addEventListener('visibilitychange', refreshOnVisibility);
    return (): void => {
      window.clearInterval(reconcileInterval);
      window.removeEventListener('focus', refreshOnFocus);
      document.removeEventListener('visibilitychange', refreshOnVisibility);
    };
  }, [installingUpdate, refresh]);

  const tunnelTransitioning = dashboard?.tunnel.state === 'starting' || dashboard?.remoteMcp?.state === 'starting';

  useEffect(() => {
    if (installingUpdate || !tunnelTransitioning) return;
    const fastInterval = window.setInterval(() => {
      if (document.visibilityState === 'visible') void refresh();
    }, 1_000);
    return (): void => {
      window.clearInterval(fastInterval);
    };
  }, [installingUpdate, refresh, tunnelTransitioning]);

  useEffect(() => {
    if (dashboard === null) return;
    // A portable host answers the import prompt asynchronously; deciding tunnel
    // onboarding before that answer exists races the migration modal.
    if (onboardingGate({ startupDoctorReady, portableMigrationLoaded, portablePromptPending }) !== 'run') return;
    const tunnel = dashboard.tunnel;
    const signature = guidedTunnelPrerequisiteSignature(tunnel);
    if (guidedTunnelLaunchSignature.current === signature) return;
    guidedTunnelLaunchSignature.current = signature;
    let state = readGuidedTunnelSetupState(window.localStorage);
    if (isTunnelConfigured(tunnel) && state !== 'completed') {
      // Upgrades/reinstalls preserve the real tunnel prerequisites outside this
      // renderer's localStorage. Normalize any stale onboarding marker so a
      // previously configured user is never sent back to setup on next launch.
      try { writeGuidedTunnelSetupState(window.localStorage, 'completed'); } catch { /* Real tunnel state remains authoritative. */ }
      state = 'completed';
    }
    const decision = guidedTunnelLaunchDecision(tunnel, state);
    if (decision === 'show_tip') {
      setFirstRunTunnelTipOpen(true);
      return;
    }
    if (decision === 'resume_settings') openGuidedTunnelSettings(true);
  }, [dashboard, portableMigrationLoaded, portablePromptPending, startupDoctorReady]);

  // A configured tunnel makes the first-run tip stale: an update, reinstall or
  // portable import restores the prerequisites outside this renderer's
  // localStorage, and the tip would otherwise stay on top of a working
  // connection.
  useEffect(() => {
    if (tunnelConfigured) setFirstRunTunnelTipOpen(false);
  }, [tunnelConfigured]);

  const refreshPortableMigration = useCallback(async (): Promise<void> => {
    try {
      const status = await window.lnwjud.getPortableMigrationStatus?.();
      if (status !== undefined) setPortableMigration(status);
    } catch {
      /* Ignore when running against partial test harnesses without portable discovery. */
    } finally {
      // Onboarding may decide once this read settles, including on harnesses
      // that do not implement portable discovery at all.
      setPortableMigrationLoaded(true);
    }
  }, []);

  useEffect(() => {
    if (dashboard === null) return;
    void refreshPortableMigration();
  }, [dashboard?.appVersion, refreshPortableMigration]);

  async function importPortableProfile(sourcePath: string): Promise<PortableProfileImportResult> {
    setPortableImportBusy(true);
    setPortableImportError(null);
    setPortableNotice(null);
    try {
      const result = await window.lnwjud.importExistingProfileIntoPortable({ sourcePath });
      // Reconcile the profile and the migration status before the prompt leaves
      // the screen. Dismissing first showed Home against the pre-import
      // snapshot and let onboarding decide on a workspace list that was about
      // to change.
      await refresh();
      await refreshPortableMigration();
      setPortableModalDismissed(true);
      setPortableNotice(t('portableMigration.importSuccess', { workspaces: result.workspaceCount }));
      return result;
    } catch (cause: unknown) {
      const detail = errorMessage(cause, t('portableMigration.importFailed'));
      setPortableImportError(detail);
      throw cause instanceof Error ? cause : new Error(detail);
    } finally {
      setPortableImportBusy(false);
    }
  }

  async function dismissPortablePrompt(): Promise<void> {
    try {
      await window.lnwjud.dismissPortableMigrationPrompt?.();
    } catch {
      /* Keep dismissed for this session even if persistence fails. */
    }
    setPortableModalDismissed(true);
    await refreshPortableMigration();
  }

  useEffect(() => {
    if (appVersion === null || !rendererActivated || startupDoctorVersion.current === appVersion) return;
    startupDoctorVersion.current = appVersion;
    if (!startupDoctorRequired(browserErrorJournalStorage(), appVersion)) {
      setStartupDoctorReady(true);
      return;
    }

    setStartupDoctorReady(false);
    void Promise.all([
      startupDoctorRequest('runDoctor', () => window.lnwjud.runDoctor()),
      startupDoctorRequest('getToolCatalog', () => window.lnwjud.getToolCatalog({ locale })),
    ]).then(async ([initialReport, initialCatalog]) => {
      // A cold host can time out one localhost identity probe while MCP is
      // starting. Recheck the real core requirements before holding onboarding.
      const result = startupDoctorCorePassed(initialReport)
        ? { doctor: initialReport, catalog: initialCatalog }
        : await startupDoctorRequest('recheckToolCatalog', () => window.lnwjud.recheckToolCatalog({ locale, requirementIds: STARTUP_CORE_CHECK_IDS }));
      setDoctor(result.doctor);
      setToolCatalog(result.catalog);
      if (startupDoctorCorePassed(result.doctor)) {
        try { markStartupDoctorPassed(window.localStorage, appVersion); } catch { /* Re-run next launch if storage is unavailable. */ }
        setStartupDoctorReady(true);
        return;
      }
      setFirstRunTunnelTipOpen(false);
      setGuidedTunnelSetupOpen(false);
      setScreen('doctor');
    }).catch((cause: unknown) => {
      setStartupDoctorReady(false);
      reportError(errorMessage(cause, createTranslator(locale)('error.doctorRun')), 'general',
        cause instanceof StartupDoctorRequestError ? `startup:${cause.operation}` : undefined);
      setFirstRunTunnelTipOpen(false);
      setGuidedTunnelSetupOpen(false);
      setScreen('doctor');
    });
  }, [appVersion, locale, rendererActivated]);

  function requestSettingsSection(section: SettingsSection, focus?: SettingsFocusTarget): void {
    settingsRequestId.current += 1;
    setRequestedSettingsSection({ section, ...(focus === undefined ? {} : { focus }), requestId: settingsRequestId.current });
    clearError();
    setScreen('settings');
  }

  function openGuidedTunnelSettings(markInProgress: boolean): void {
    if (markInProgress) {
      try { writeGuidedTunnelSetupState(window.localStorage, 'in_progress'); } catch { /* UI still works without storage. */ }
    }
    setFirstRunTunnelTipOpen(false);
    setGuidedTunnelSetupOpen(true);
    requestSettingsSection('tunnel');
  }

  function changeGuidedTunnelSetupOpen(open: boolean): void {
    if (!open) {
      if (dashboard === null || !isTunnelRunning(dashboard.tunnel)) {
        try { writeGuidedTunnelSetupState(window.localStorage, 'dismissed'); } catch { /* Closing still dismisses for this session. */ }
      }
      setGuidedTunnelSetupOpen(false);
      return;
    }
    openGuidedTunnelSettings(dashboard === null || !isTunnelRunning(dashboard.tunnel));
  }

  function completeGuidedTunnelSetup(): void {
    try { writeGuidedTunnelSetupState(window.localStorage, 'completed'); } catch { /* Completion is also derived from tunnel state. */ }
  }

  async function openExternalSetupPage(target: ExternalSetupTarget): Promise<void> {
    await window.lnwjud.openExternalSetupPage({ target });
  }

  function openReleasesPage(): void {
    void openExternalSetupPage('lnwjud_releases').catch((cause: unknown) => {
      // The banner action must never reject unobserved: a failed browser open
      // otherwise leaves the operator with a dead button and no message.
      reportError(errorMessage(cause, t('error.openExternalPage')), 'update');
    });
  }

  function advanceOperatorUpdate(status: UpdateStatus): void {
    const action = operatorUpdateIntentRef.current.onStatus(status);
    if (action === 'request-download') {
      const requestRevision = updateStatusEventRevisionRef.current.capture();
      const requestAttempt = operatorUpdateIntentRef.current.currentAttempt();
      void window.lnwjud.checkForUpdates().then((next) => {
        if (!updateStatusEventRevisionRef.current.isCurrent(requestRevision)) return;
        setUpdateStatus(next);
        advanceOperatorUpdate(next);
      }).catch((cause: unknown) => {
        if (!operatorUpdateIntentRef.current.isCurrentAttempt(requestAttempt)
          || !updateStatusEventRevisionRef.current.isCurrentFailure(requestRevision)) return;
        operatorUpdateIntentRef.current.cancel();
        reportError(cause instanceof Error ? cause.message : String(cause), 'update');
      });
    } else if (action === 'confirm-install') {
      // Arm the handoff before the first status event: `installUpdate()`
      // publishes `phase: 'downloading'`, and the host holds its update guard
      // for the whole download and staging wait.
      updateInstallTransitionRef.current = true;
      void window.lnwjud.installUpdate().then((result) => {
        updateInstallTransitionRef.current = updateHandoffActive(updateInstallTransitionRef.current, result.status.phase);
        setUpdateStatus(result.status);
      }).catch((cause: unknown) => {
        updateInstallTransitionRef.current = false;
        reportError(cause instanceof Error ? cause.message : String(cause), 'update');
      });
    }
  }

  async function handleUpdateAction(): Promise<void> {
    clearError();
    let requestRevision: number | null = null;
    let requestAttempt: number | null = null;
    try {
      if (updateStatus?.canInstall === true) {
        if (updateStatus.mode === 'platform' && updateStatus.availableVersion !== null) {
          const confirmed = await confirmAction(
            t('shell.confirmInstallUpdate', { version: updateStatus.availableVersion }),
            locale,
          );
          if (!confirmed) return;
        }
        updateInstallTransitionRef.current = true;
        try {
          const result = await window.lnwjud.installUpdate();
          updateInstallTransitionRef.current = updateHandoffActive(updateInstallTransitionRef.current, result.status.phase);
          setUpdateStatus(result.status);
        } catch (installCause: unknown) {
          updateInstallTransitionRef.current = false;
          const version = updateStatus.availableVersion ?? dashboard?.appVersion ?? APP_VERSION;
          const detail = errorMessage(installCause, t('app.updateCheckError'));
          setUpdateStatus({
            ...updateStatus,
            phase: 'error',
            canInstall: false,
            message: detail,
          });
          reportError(t('shell.updateInstallFailedBanner', { version, detail }), 'update');
        }
        return;
      }
      if (!operatorUpdateIntentRef.current.start()) return;
      requestAttempt = operatorUpdateIntentRef.current.currentAttempt();
      requestRevision = updateStatusEventRevisionRef.current.capture();
      const status = await window.lnwjud.checkForUpdates();
      if (!updateStatusEventRevisionRef.current.isCurrent(requestRevision)) return;
      setUpdateStatus(status);
      advanceOperatorUpdate(status);
    } catch (cause: unknown) {
      if (requestAttempt !== null && (!operatorUpdateIntentRef.current.isCurrentAttempt(requestAttempt)
        || (requestRevision !== null && !updateStatusEventRevisionRef.current.isCurrentFailure(requestRevision)))) return;
      operatorUpdateIntentRef.current.cancel();
      updateInstallTransitionRef.current = false;
      reportError(errorMessage(cause, t('app.updateCheckError')), 'update');
    }
  }

  async function addWorkspace(rootPath: string): Promise<boolean> {
    clearError();
    try {
      await window.lnwjud.addWorkspace({ rootPath });
      await refresh();
      await runDoctor();
      return true;
    } catch (cause: unknown) {
      if (!(cause instanceof DOMException && cause.name === 'AbortError')) reportError(errorMessage(cause, t('error.workspaceAdd')));
      return false;
    }
  }

  async function selectWorkspace(workspaceId: string): Promise<void> {
    clearError();
    try {
      setMcpBusy(true);
      await window.lnwjud.selectWorkspace({ workspaceId });
      await refresh();
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('error.workspaceSelect')));
    } finally {
      setMcpBusy(false);
    }
  }

  async function setWorkspaceActive(workspaceId: string, active: boolean): Promise<void> {
    clearError();
    try {
      await window.lnwjud.setWorkspaceActive({ workspaceId, active });
      await refresh();
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('app.workspaceActiveError')));
      throw cause;
    }
  }

  async function setWorkspaceArchived(workspaceId: string, archived: boolean): Promise<void> {
    clearError();
    try {
      await window.lnwjud.setWorkspaceArchived({ workspaceId, archived });
      await refresh();
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('error.workspaceArchive')));
      throw cause;
    }
  }

  async function deleteWorkspace(workspaceId: string): Promise<void> {
    clearError();
    try {
      await window.lnwjud.deleteWorkspace({ workspaceId, userConfirmed: true });
      await refresh();
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('error.workspaceDelete')));
      throw cause;
    }
  }

  async function setPermissionProfile(profile: PermissionProfileName): Promise<void> {
    clearError();
    try {
      await window.lnwjud.setPermissionProfile({ profile });
      await refresh();
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('error.permissionProfileChange')));
    }
  }

  async function setUnrestrictedMode(enabled: boolean): Promise<boolean> {
    clearError();
    try {
      const result = await window.lnwjud.setUnrestrictedMode({ enabled });
      await refresh();
      return result.restartRequired;
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('error.unrestrictedModeChange')));
      return true;
    }
  }

  async function setDestructiveDeletePolicy(policy: DestructiveDeletePolicy): Promise<void> {
    clearError();
    try {
      await window.lnwjud.setAiDeletePolicy({ policy });
      await refresh();
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('app.destructivePolicyError')));
    }
  }

  async function setStdioPolicy(profile: PermissionProfileName, strictRoots: boolean, allowedRoots: readonly string[]): Promise<boolean> {
    clearError();
    try {
      const result = await window.lnwjud.setStdioPolicy({ profile, strictRoots, allowedRoots });
      await refresh();
      return result.restartRequired;
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('app.stdioPolicyError')));
      throw cause;
    }
  }

  async function stopMcp(): Promise<void> {
    clearError();
    try {
      setMcpBusy(true);
      const status = await window.lnwjud.stopMcp();
      mcpDashboardStateRef.current.recordMutation();
      setDashboard((current) => mcpDashboardStateRef.current.applyStatus(current, status));
      await refresh();
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('error.mcpStop')));
    } finally {
      setMcpBusy(false);
    }
  }

  async function restartMcp(): Promise<void> {
    clearError();
    try {
      setMcpBusy(true);
      const status = await window.lnwjud.restartMcp();
      mcpDashboardStateRef.current.recordMutation();
      setDashboard((current) => mcpDashboardStateRef.current.applyStatus(current, status));
      await refresh();
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('error.mcpRestart')));
    } finally {
      setMcpBusy(false);
    }
  }

  async function clearWorkLog(scope: LogScopeSelection): Promise<void> {
    clearError();
    try {
      await window.lnwjud.clearWorkLog({
        ...(scope.workspaceId === null ? {} : { workspaceId: scope.workspaceId }),
        ...(scope.sessionId === null ? {} : { sessionId: scope.sessionId }),
      });
      ++workLogRevisionRef.current;
      const matches = (entry: { readonly workspaceId: string | null; readonly sessionId: string | null }): boolean =>
        (scope.workspaceId === null || workspaceScopeMatches(workspaces, entry.workspaceId, scope.workspaceId)) &&
        (scope.sessionId === null || scope.sessionId === entry.sessionId);
      setDashboard((current) => current === null ? current : {
        ...current,
        workLog: current.workLog.filter((entry) => !matches(entry)),
        ...(current.workLogSessions === undefined ? {} : { workLogSessions: current.workLogSessions.filter((entry) => !matches(entry)) }),
      });
      await refresh();
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('error.workLogClear')));
      throw cause;
    }
  }

  async function loadLogSessionHistory(scope: LogScopeSelection): Promise<readonly WorkLogEntry[]> {
    clearError();
    if (scope.sessionId === null) return [];
    try {
      const history = await window.lnwjud.loadLogSessionHistory({
        sessionId: scope.sessionId,
        ...(scope.workspaceId === null ? {} : { workspaceId: scope.workspaceId }),
        limit: 500,
      });
      setLogLines((previous) => {
        const merged = applyLogSnapshot(previous, logIds.current, history.logSnapshot.lines, MAX_CLIENT_LOG_LINES);
        logIds.current = merged.ids;
        return merged.lines;
      });
      setLogSessions(history.logSnapshot.sessions ?? []);
      return history.workLog;
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('error.desktopService')));
      return [];
    }
  }

  async function exportWorkLog(rowIds: readonly string[]): Promise<void> {
    clearError();
    try {
      await window.lnwjud.exportWorkLog({ rowIds, locale });
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('error.logExport')));
    }
  }

  function startTunnelWithStatus(): Promise<TunnelStatus> {
    clearError();
    if (tunnelStopOperationRef.current !== null) {
      return Promise.reject(new Error('Tunnel cannot start while Stop is in progress'));
    }
    if (tunnelStartOperationRef.current !== null) return tunnelStartOperationRef.current;

    setTunnelStartPending(true);
    const operation = Promise.resolve()
      .then(async () => {
        const status = await window.lnwjud.startTunnel();
        await refresh();
        return status;
      })
      .finally(() => {
        if (tunnelStartOperationRef.current !== operation) return;
        tunnelStartOperationRef.current = null;
        setTunnelStartPending(false);
      });
    tunnelStartOperationRef.current = operation;
    return operation;
  }

  async function startTunnel(): Promise<void> {
    try {
      await startTunnelWithStatus();
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('error.tunnelStart')));
    }
  }

  function stopTunnel(): Promise<void> {
    clearError();
    if (tunnelStopOperationRef.current !== null) return tunnelStopOperationRef.current;

    setTunnelStopPending(true);
    const operation = Promise.resolve()
      .then(async () => {
        await window.lnwjud.stopTunnel();
        await refresh();
      })
      .catch((cause: unknown) => {
        reportError(errorMessage(cause, t('error.tunnelStop')));
        throw cause;
      })
      .finally(() => {
        if (tunnelStopOperationRef.current !== operation) return;
        tunnelStopOperationRef.current = null;
        setTunnelStopPending(false);
      });
    tunnelStopOperationRef.current = operation;
    return operation;
  }

  async function beginTunnelOAuthLogin(): Promise<TunnelOAuthLoginStatus> {
    return window.lnwjud.beginTunnelOAuthLogin();
  }

  async function getTunnelOAuthLoginStatus(): Promise<TunnelOAuthLoginStatus> {
    return window.lnwjud.getTunnelOAuthLoginStatus();
  }

  async function cancelTunnelOAuthLogin(): Promise<TunnelOAuthLoginStatus> {
    return window.lnwjud.cancelTunnelOAuthLogin();
  }

  async function switchTunnelAuthToLegacy(): Promise<TunnelStatus> {
    const status = await window.lnwjud.switchTunnelAuthToLegacy();
    await refresh();
    return status;
  }

  async function logoutTunnelOAuth(): Promise<TunnelStatus> {
    const status = await window.lnwjud.logoutTunnelOAuth();
    await refresh();
    return status;
  }

  async function createBackup(): Promise<void> {
    await window.lnwjud.createBackup();
    await refresh();
  }

  async function scheduleRestoreBackup(
    backupId: string,
  ): Promise<{ readonly scheduled: boolean; readonly restartRequired: boolean }> {
    const result = await window.lnwjud.scheduleRestoreBackup({ backupId });
    await refresh();
    // `scheduled` is the host's answer, not a promise outcome: declining its
    // confirmation dialog resolves normally with `scheduled: false`.
    return { scheduled: result.scheduled, restartRequired: result.restartRequired };
  }

  async function restoreRecoveryItem(workspaceId: string, recoveryId: string): Promise<void> {
    await window.lnwjud.restoreRecoveryItem({ workspaceId, recoveryId });
    await refresh();
  }

  async function restoreCheckpoint(workspaceId: string, checkpointId: string): Promise<void> {
    await window.lnwjud.restoreCheckpoint({ workspaceId, checkpointId });
    await refresh();
  }

  async function saveTunnelApiKey(apiKey: string): Promise<void> {
    await window.lnwjud.saveTunnelApiKey({ apiKey });
    await refresh();
  }

  async function setTunnelClientPath(clientPath: string): Promise<void> {
    await window.lnwjud.setTunnelClientPath({ clientPath });
    await refresh();
  }

  async function changeLocale(next: UiLocale): Promise<void> {
    // The locale menu and the General settings select both call this with
    // `void`, so a host rejection used to escape as an unhandled promise with
    // no operator feedback.
    try {
      await window.lnwjud.setLocale({ locale: next });
      // The host already stored the choice, so any dashboard request that is
      // still in flight observed the previous locale and must not restore it.
      localeRevisionRef.current.recordMutation();
      localeRef.current = next;
      setLocale(next);
      const catalogPromise = screen === 'tools' || screen === 'doctor' ? window.lnwjud.getToolCatalog({ locale: next }) : null;
      const doctorPromise = screen === 'doctor' ? window.lnwjud.runDoctor() : null;
      await refresh();
      if (catalogPromise !== null) setToolCatalog(await catalogPromise);
      if (doctorPromise !== null) setDoctor(await doctorPromise);
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('error.localeChange')));
    }
  }

  async function factoryReset(): Promise<{ readonly accepted: boolean }> {
    clearError();
    try {
      const result = await window.lnwjud.factoryReset();
      // The host wipes its profile on the next launch, but these first-run
      // markers live in this webview's localStorage and survive that wipe. A
      // leftover marker would make the fresh install skip Startup Doctor and
      // hide the guided tunnel tip. Only a confirmed reset clears them.
      if (result.accepted) {
        clearStartupDoctorPassed(window.localStorage);
        clearGuidedTunnelSetupState(window.localStorage);
      }
      return result;
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('settingsPage.factoryResetFailed')));
      throw cause;
    }
  }

  async function setUserSettings(settings: UserSettings): Promise<boolean> {
    clearError();
    try {
      const result = await window.lnwjud.setUserSettings({ settings });
      await refresh();
      return result.restartRequired;
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('app.settingsSaveError')));
      throw cause;
    }
  }

  async function chooseTunnelClientPath(): Promise<string | null> {
    const result = await window.lnwjud.chooseTunnelClientPath();
    return result.clientPath;
  }

  async function installPdfProvider(): Promise<PdfProviderInstallResult> {
    clearError();
    try {
      const result = await window.lnwjud.installPdfProvider();
      await refresh();
      await loadToolCatalog(['local_pdf_provider']);
      return result;
    } catch (cause: unknown) {
      const message = errorMessage(cause, t('app.pdfProviderInstallError'));
      reportError(message);
      throw cause instanceof Error ? cause : new Error(message);
    }
  }

  async function configureTunnelProfile(tunnelId: string): Promise<string> {
    const result = await window.lnwjud.configureTunnelProfile({ tunnelId });
    await refresh();
    return result.profilePath;
  }

  async function loadToolCatalog(forceRequirementIds?: readonly string[]): Promise<void> {
    clearError();
    setToolCatalogLoading(true);
    try {
      if (forceRequirementIds === undefined) {
        setToolCatalog(await window.lnwjud.getToolCatalog({ locale }));
      } else {
        const result = await window.lnwjud.recheckToolCatalog({ locale, requirementIds: forceRequirementIds });
        setToolCatalog(result.catalog);
        setDoctor(result.doctor);
      }
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('app.toolCatalogLoadError')));
    } finally {
      setToolCatalogLoading(false);
    }
  }

  function mergeToolCatalogItem(item: ToolCatalogSnapshot['items'][number]): void {
    setToolCatalog((current) => current === null ? current : {
      ...current,
      generatedAt: new Date().toISOString(),
      items: current.items.map((candidate) => candidate.origin === item.origin && candidate.serverName === item.serverName && candidate.name === item.name ? item : candidate),
    });
  }

  async function setToolGroup(group: ToolGroupId, enabled: boolean): Promise<void> {
    const apply = window.lnwjud.setToolGroupEnabled;
    if (!apply) throw new Error(t('app.toolAvailabilityChangeError'));
    clearError();
    setToolHostSyncNotice(null);
    setToolCatalogLoading(true);
    try {
      await apply({ group, enabled });
      const [catalog] = await Promise.all([window.lnwjud.getToolCatalog({ locale }), refresh()]);
      setToolCatalog(catalog);
      setToolHostSyncNotice(t('app.toolGroupChanged'));
    } finally {
      setToolCatalogLoading(false);
    }
  }

  async function setToolAvailability(name: string, enabled: boolean): Promise<void> {
    clearError();
    try {
      const result = await window.lnwjud.setToolAvailability({ locale, name, enabled });
      mergeToolCatalogItem(result.item);
      setToolHostSyncNotice(result.hostSyncMessage);
    } catch (cause: unknown) {
      const message = errorMessage(cause, t('app.toolAvailabilityChangeError'));
      reportError(message);
      throw cause instanceof Error ? cause : new Error(message);
    }
  }

  async function resetToolAvailability(name: string): Promise<void> {
    clearError();
    try {
      const result = await window.lnwjud.resetToolAvailability({ locale, name });
      mergeToolCatalogItem(result.item);
      setToolHostSyncNotice(result.hostSyncMessage);
    } catch (cause: unknown) {
      const message = errorMessage(cause, t('app.toolAvailabilityResetError'));
      reportError(message);
      throw cause instanceof Error ? cause : new Error(message);
    }
  }

  async function handleToolRemediation(action: ResolvedRemediation['actions'][number]): Promise<void> {
    if (action.kind === 'recheck') { await loadToolCatalog(action.requirementIds); return; }
    if (action.kind === 'open_official_url' || action.kind === 'open_system_settings') { await window.lnwjud.openToolSetupTarget({ target: action.target }); return; }
    if (action.kind === 'copy_command') { await window.lnwjud.copyToolCommand({ commandId: action.commandId }); return; }
    if (action.kind === 'launch_managed_browser') {
      clearError();
      try {
        const status = await window.lnwjud.launchManagedBrowser();
        if (!status.ready) throw new Error(t('app.managedBrowserNotReady'));
        await loadToolCatalog(['browser_cdp']);
      } catch (cause: unknown) {
        const message = errorMessage(cause, t('app.managedBrowserStartError'));
        reportError(message);
        throw cause instanceof Error ? cause : new Error(message);
      }
      return;
    }
    if (action.kind === 'install_pdf_provider') { await installPdfProvider(); return; }
    if (action.kind === 'set_user_setting') {
      if (dashboard === null) return;
      const restartRequired = await setUserSettings({ ...dashboard.settings, [action.setting]: action.value });
      if (restartRequired) {
        try {
          setMcpBusy(true);
          await window.lnwjud.restartMcp();
          await refresh();
        } catch (cause: unknown) {
          reportError(errorMessage(cause, t('error.mcpRestart')));
          return;
        } finally {
          setMcpBusy(false);
        }
      }
      await loadToolCatalog(action.setting === 'codexToolsEnabled' ? ['codex_runtime'] : undefined);
      return;
    }
    const navigation = remediationNavigationForTarget(action.target);
    if (navigation === null) {
      reportError(t('app.unknownSettingsTarget', { target: action.target }));
      return;
    }
    if (navigation.screen === 'projects') { setScreen('projects'); return; }
    requestSettingsSection(navigation.section, navigation.focus);
  }

  async function runDoctor(): Promise<void> {
    clearError();
    try {
      const { doctor: report, catalog } = await window.lnwjud.recheckToolCatalog({
        locale,
        requirementIds: STARTUP_CORE_CHECK_IDS,
      });
      setDoctor(report);
      setToolCatalog(catalog);
      if (startupDoctorCorePassed(report) && appVersion !== null) {
        try { markStartupDoctorPassed(window.localStorage, appVersion); } catch { /* Re-run next launch if storage is unavailable. */ }
        startupDoctorVersion.current = appVersion;
        setStartupDoctorReady(true);
      } else {
        setStartupDoctorReady(false);
      }
    } catch (cause: unknown) {
      reportError(errorMessage(cause, t('error.doctorRun')));
    }
  }

  const blockingInstallActivity = { operations: installActivity.operations.filter(({ kind }) => kind !== 'tunnel-client' && kind !== 'cloudflared') };
  const installBusy = blockingInstallActivity.operations.length > 0;

  if (dashboard === null) {
    return (
      <>
        <div className="app-interaction-root" inert={installBusy ? true : undefined} aria-hidden={installBusy ? true : undefined}>
          <BootScreen
            locale={locale}
            bootError={bootError}
            onRetry={() => { void refresh(); }}
            onOpenLogs={() => { void popOutLogViewer(); }}
          />
        </div>
        <GlobalInstallProgressModal locale={locale} activity={blockingInstallActivity} />
      </>
    );
  }

  return (
    <>
      <div className="app-interaction-root" inert={installBusy ? true : undefined} aria-hidden={installBusy ? true : undefined}>
        <AppShell
      locale={locale}
      appVersion={dashboard.appVersion}
      hostPlatform={dashboard.hostPlatform}
      mcpRunning={dashboard.mcp.running}
      desktopFullBypassOn={dashboard.permissionProfile === 'full' && dashboard.settings?.desktopFullBypassAll === true}
      stdioFullBypassOn={dashboard.stdioPermissionProfile === 'full' && dashboard.settings?.stdioFullBypassAll === true}
      updateStatus={updateStatus}
      screen={screen}
      onNavigate={(nextScreen) => {
        clearError();
        const target = startupDoctorNavigationTarget(startupDoctorReady, nextScreen);
        if (target === 'settings') setRequestedSettingsSection(undefined);
        setScreen(target);
        if (target === 'worklog') void refresh();
        if (target === 'tools') void loadToolCatalog(['external_mcp_connection']);
      }}
      onLocaleChange={(next) => { void changeLocale(next); }}
      onUpdateAction={() => { void handleUpdateAction(); }}
      onRendererActivated={activateRenderer}
    >
      {bootError === null ? null : (
        <div className="error-banner boot-partial-error" role="alert">
          <span>{bootError}</span>
          <ActionButton type="button" onClick={() => { void refresh(); }}>{t('action.retry')}</ActionButton>
        </div>
      )}
      <ErrorBanner
        locale={locale}
        error={error}
        onDismiss={clearError}
        onOpenReleases={openReleasesPage}
      />
      {!dashboard.unavailableSources?.length ? null : (
        <div className="status-banner warning" role="alert">
          {t('dashboard.unavailable', { sources: dashboard.unavailableSources.map((source) => t(`dashboard.${source}`)).join(', ') })}
          <button type="button" onClick={() => { void refresh(); }}>{t('action.retry')}</button>
        </div>
      )}
      {portableNotice === null ? null : <div className="status-banner ok" role="status">{portableNotice}</div>}
      {screen === 'home' ? (
        <ControlCenterPage
          dashboard={dashboard}
          workspaces={projectWorkspaces}
          locale={locale}
          mcpBusy={mcpBusy}
          tunnelBusy={tunnelBusy}
          tunnelStartPending={tunnelStartPending}
          tunnelClientUpdating={tunnelClientUpdating}
          tunnelStopPending={tunnelStopPending}
          onRefresh={refresh}
          onStopMcp={stopMcp}
          onRestartMcp={restartMcp}
          onSelectWorkspace={selectWorkspace}
          onSetWorkspaceActive={setWorkspaceActive}
          onAddWorkspace={addWorkspace}
          onStartTunnel={startTunnel}
          onStopTunnel={stopTunnel}
          onOpenTunnelSetup={() => openGuidedTunnelSettings(!isTunnelRunning(dashboard.tunnel))}
          onCaptureIncident={captureIncident}
          incidentBusy={incidentBusy}
          incidentClassification={incidentClassification}
          incidentCapturedAt={incidentCapturedAt}
          incidentNotice={incidentNotice}
        />
      ) : null}
      {screen === 'projects' ? (
        <ProjectsPage
          locale={locale}
          workspaces={workspaces}
          selectedWorkspaceId={dashboard.selectedWorkspace?.id ?? null}
          activeWorkspaceIds={dashboard.activeWorkspaces.map((workspace) => workspace.id)}
          onSelectWorkspace={selectWorkspace}
          onSetWorkspaceActive={setWorkspaceActive}
          onAddWorkspace={addWorkspace}
          onSetWorkspaceArchived={setWorkspaceArchived}
          onDeleteWorkspace={deleteWorkspace}
        />
      ) : null}
      {screen === 'tools' ? (
        <ToolsPage
          locale={locale}
          snapshot={toolCatalog}
          loading={toolCatalogLoading}
          hostSyncNotice={toolHostSyncNotice}
          onRefresh={() => loadToolCatalog([])}
          onRemediation={handleToolRemediation}
          onSetAvailability={setToolAvailability}
          {...(window.lnwjud.setToolGroupEnabled ? { onSetToolGroup: setToolGroup } : {})}
          onResetAvailability={resetToolAvailability}
        />
      ) : null}
      {screen === 'git' && !dashboard.unavailableSources?.includes('git') ? (
        <GitPage
          key={dashboard.selectedWorkspace?.id}
          locale={locale}
          gitSummary={dashboard.gitSummary}
          selectedWorkspace={dashboard.selectedWorkspace}
          workspaces={projectWorkspaces}
          onSelectWorkspace={selectWorkspace}
          onRefresh={refresh}
        />
      ) : null}
      {screen === 'worklog' && !dashboard.unavailableSources?.includes('activity') ? (
        <WorkLogPage locale={locale} dashboard={dashboard} workspaces={workspaces} onClearWorkLog={clearWorkLog} onExportWorkLog={exportWorkLog} onLoadSessionHistory={loadLogSessionHistory} />
      ) : null}
      {screen === 'live' ? (
        <LiveLogsPage
          epoch={logEpoch}
          locale={locale}
          lines={logLines}
          tunnelLogPath={tunnelLogPath}
          tunnelLogExists={tunnelLogExists}
          tunnelAuth={dashboard.tunnel.auth}
          onClear={clearLogSource}
          onClearAll={clearAllLogs}
          onExport={exportLogSource}
          onPopOut={popOutLogViewer}
          onCaptureIncident={captureIncident}
          incidentBusy={incidentBusy}
          incidentClassification={incidentClassification}
          incidentCapturedAt={incidentCapturedAt}
          incidentNotice={incidentNotice}
          workspaces={workspaces}
          sessions={logSessions}
          onLoadSessionHistory={loadLogSessionHistory}
        />
      ) : null}
      {screen === 'settings' ? (
        <SettingsPage
          locale={locale}
          dashboard={dashboard}
          updatesUnavailable={updateStatus?.phase === 'unavailable'}
          onLocaleChange={changeLocale}
          onFactoryReset={factoryReset}
          onPermissionProfileChange={setPermissionProfile}
          onUnrestrictedChange={setUnrestrictedMode}
          onDestructiveDeletePolicyChange={setDestructiveDeletePolicy}
          onStdioPolicyChange={setStdioPolicy}
          onCreateBackup={createBackup}
          onScheduleRestoreBackup={scheduleRestoreBackup}
          onRestoreRecoveryItem={restoreRecoveryItem}
          onRestoreCheckpoint={restoreCheckpoint}
          onSaveTunnelApiKey={saveTunnelApiKey}
          onSetTunnelClientPath={setTunnelClientPath}
          onUserSettingsChange={setUserSettings}
          onInstallPdfProvider={installPdfProvider}
          onChooseTunnelClientPath={chooseTunnelClientPath}
          onConfigureTunnelProfile={configureTunnelProfile}
          onStartTunnel={startTunnelWithStatus}
          onStopTunnel={stopTunnel}
          tunnelBusy={tunnelBusy}
          tunnelStartPending={tunnelStartPending}
          tunnelClientUpdating={tunnelClientUpdating}
          cloudflaredUpdating={cloudflaredUpdating}
          tunnelStopPending={tunnelStopPending}
          onBeginTunnelOAuthLogin={beginTunnelOAuthLogin}
          onGetTunnelOAuthLoginStatus={getTunnelOAuthLoginStatus}
          onCancelTunnelOAuthLogin={cancelTunnelOAuthLogin}
          onSwitchTunnelAuthToLegacy={switchTunnelAuthToLegacy}
          onLogoutTunnelOAuth={logoutTunnelOAuth}
          onOpenExternalSetupPage={openExternalSetupPage}
          onRefresh={refresh}
          guidedTunnelSetupOpen={guidedTunnelSetupOpen}
          onGuidedTunnelSetupOpenChange={changeGuidedTunnelSetupOpen}
          onGuidedTunnelLocalComplete={completeGuidedTunnelSetup}
          requestedSection={requestedSettingsSection}
          portableMigration={portableMigration}
          onImportPortableProfile={importPortableProfile}
        />
      ) : null}
      {screen === 'workflows' ? (
        <WorkflowsPage locale={locale} codexEnabled={dashboard.settings.codexToolsEnabled} workspaceId={selectedWorkspaceId} workspacePath={dashboard?.selectedWorkspace?.rootPath ?? null} />
      ) : null}
      {screen === 'doctor' ? (
        <DiagnosticsPage locale={locale} workspaceId={selectedWorkspaceId} checks={
          <DoctorPanel
            locale={locale}
            needsProject={selectedWorkspaceId === null}
            report={doctor}
            remediations={toolCatalog?.remediations ?? []}
            onRunDoctor={runDoctor}
            onRecheck={(requirementIds) => loadToolCatalog(requirementIds)}
            onRemediation={handleToolRemediation}
            onOpenProjects={() => setScreen('projects')}
          />
        } />
      ) : null}
      {portableMigration !== null && portablePromptPending ? (
        <PortableProfileMigrationModal
          locale={locale}
          candidates={portableMigration.candidates}
          busy={portableImportBusy}
          error={portableImportError}
          onImport={async (sourcePath) => {
            // The modal renders `portableImportError`; letting the rejection
            // escape would surface as an unhandled promise in the click handler.
            try { await importPortableProfile(sourcePath); } catch { /* Already shown in the modal. */ }
          }}
          onKeepSeparate={dismissPortablePrompt}
        />
      ) : null}
      {firstRunTunnelTipVisible(firstRunTunnelTipOpen, dashboard.tunnel, portablePromptPending) ? (
        <FirstRunTunnelTip
          locale={locale}
          permissionProfile={dashboard.permissionProfile}
          onPermissionProfileChange={(profile) => { void setPermissionProfile(profile); }}
          onStart={() => openGuidedTunnelSettings(true)}
          onLater={() => {
            try { writeGuidedTunnelSetupState(window.localStorage, 'dismissed'); } catch { /* Dismiss for this session even if storage is unavailable. */ }
            setFirstRunTunnelTipOpen(false);
          }}
        />
      ) : null}
        </AppShell>
      </div>
      <GlobalInstallProgressModal locale={locale} activity={blockingInstallActivity} />
    </>
  );
}


function errorMessage(cause: unknown, fallback: string): string {
  return cause instanceof Error && cause.message.trim().length > 0 ? cause.message : fallback;
}

function lineMatchesScope(line: Pick<LogLine, 'workspaceId' | 'sessionId'>, scope: LogScopeSelection, workspaces: readonly WorkspaceSummary[]): boolean {
  if (scope.workspaceId !== null && !workspaceScopeMatches(workspaces, line.workspaceId, scope.workspaceId)) return false;
  if (scope.sessionId !== null && line.sessionId !== scope.sessionId) return false;
  return true;
}
