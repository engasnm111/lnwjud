import { useEffect, useRef, useState, type ReactElement, type UIEvent } from 'react';
import { EMPTY_REMOTE_MCP_STATUS, type DashboardSnapshot, type DestructiveDeletePolicy, type ExternalSetupTarget, type PdfProviderInstallResult, type PermissionProfileName, type PortableMigrationStatus, type PortableProfileImportResult, type RemoteMcpTransport, type TunnelClientVersions, type TunnelOAuthLoginStatus, type TunnelStatus, type UiLocale, type UserSettings } from '@lnwjud/ipc-contracts';
import { parseDelimitedList } from '@lnwjud/shared/text-list';
import { formatDateTime } from '../../date-time.js';
import { createTranslator, type Translator } from '../../i18n/index.js';
import { tunnelRuntimeCredentialAvailable } from '../../tunnel-auth-readiness.js';
import { tunnelAuthPresentation } from '../../tunnel-auth-presentation.js';
import { GuidedTunnelSetup } from '../onboarding/GuidedTunnelSetup.js';
import { isTunnelRunning, tunnelControlAvailability } from '../onboarding/guided-tunnel-setup-state.js';
import { EmptyState, PageHeading, SettingsCardHeading, StatusMessage , ActionButton, FormInput, FormTextarea } from '../ui/UiPrimitives.js';
import { SettingsSelect as FormSelect } from '../ui/SettingsSelect.js';
import { confirmAction } from '../../confirm-action.js';
import { copyTextToClipboard } from '../../clipboard.js';
import { nativeWindow } from '../../native-desktop-api.js';
import { SettingSwitch } from './SettingSwitch.js';
import { adoptRemoteMcpOrigin } from './remote-mcp-origin-draft.js';
import { restoreScheduleOutcome } from './restore-schedule.js';
import { UserConfigPanel, type UserConfigSection } from './UserConfigPanel.js';

interface SettingsPageProps {
  readonly locale: UiLocale;
  readonly dashboard: DashboardSnapshot;
  readonly onLocaleChange: (locale: UiLocale) => Promise<void>;
  readonly onFactoryReset: () => Promise<{ readonly accepted: boolean }>;
  readonly onPermissionProfileChange: (profile: PermissionProfileName) => Promise<void>;
  readonly onUnrestrictedChange: (enabled: boolean) => Promise<boolean>;
  readonly onDestructiveDeletePolicyChange: (policy: DestructiveDeletePolicy) => Promise<void>;
  readonly onStdioPolicyChange: (profile: PermissionProfileName, strictRoots: boolean, allowedRoots: readonly string[]) => Promise<boolean>;
  readonly onCreateBackup: () => Promise<void>;
  readonly onScheduleRestoreBackup: (backupId: string) => Promise<{ readonly scheduled: boolean; readonly restartRequired: boolean }>;
  readonly onRestoreRecoveryItem: (workspaceId: string, recoveryId: string) => Promise<void>;
  readonly onRestoreCheckpoint: (workspaceId: string, checkpointId: string) => Promise<void>;
  readonly onSaveTunnelApiKey: (apiKey: string) => Promise<void>;
  readonly onSetTunnelClientPath: (clientPath: string) => Promise<void>;
  readonly onUserSettingsChange: (settings: UserSettings) => Promise<boolean>;
  readonly onInstallPdfProvider: () => Promise<PdfProviderInstallResult>;
  readonly onChooseTunnelClientPath: () => Promise<string | null>;
  readonly onConfigureTunnelProfile: (tunnelId: string) => Promise<string>;
  readonly onStartTunnel: () => Promise<TunnelStatus>;
  readonly onStopTunnel: () => Promise<void>;
  readonly tunnelBusy?: boolean;
  readonly tunnelStartPending?: boolean;
  readonly tunnelClientUpdating?: boolean;
  readonly cloudflaredUpdating?: boolean;
  readonly tunnelStopPending?: boolean;
  readonly updatesUnavailable?: boolean;
  readonly onBeginTunnelOAuthLogin: () => Promise<TunnelOAuthLoginStatus>;
  readonly onGetTunnelOAuthLoginStatus: () => Promise<TunnelOAuthLoginStatus>;
  readonly onCancelTunnelOAuthLogin: () => Promise<TunnelOAuthLoginStatus>;
  readonly onSwitchTunnelAuthToLegacy: () => Promise<TunnelStatus>;
  readonly onLogoutTunnelOAuth: () => Promise<TunnelStatus>;
  readonly onOpenExternalSetupPage: (target: ExternalSetupTarget) => Promise<void>;
  readonly onRefresh: () => Promise<void>;
  readonly guidedTunnelSetupOpen: boolean;
  readonly onGuidedTunnelSetupOpenChange: (open: boolean) => void;
  readonly onGuidedTunnelLocalComplete: () => void;
  readonly initialSection?: SettingsSection;
  readonly requestedSection?: { readonly section: SettingsSection; readonly focus?: SettingsFocusTarget; readonly requestId: number } | undefined;
  readonly portableMigration?: PortableMigrationStatus | null;
  readonly onImportPortableProfile?: (sourcePath: string) => Promise<PortableProfileImportResult>;
}

export type SettingsSection = 'general' | 'security' | 'engineering' | 'tools' | 'mcp' | 'tunnel' | 'backup';
export type SettingsFocusTarget = 'security-profile' | 'tools-codex' | 'tools-local-providers' | 'mcp-servers';
type DestructiveApprovalKey = keyof DestructiveDeletePolicy['approvals'];

const RECOVERY_PAGE_SIZE = 40;

export function SettingsPage(props: SettingsPageProps): ReactElement {
  const t = createTranslator(props.locale);
  const hostPlatform = props.dashboard.hostPlatform;
  const nativeDestructivePreferences = nativeWindow() !== undefined;
  const hostArch = props.dashboard.hostArch;
  const secureStorageLabel = hostPlatform === 'darwin' ? t('storage.macosKeychain') : hostPlatform === 'linux' ? t('storage.systemKeyring') : t('storage.windowsDpapi');
  const guidedTunnelRunning = isTunnelRunning(props.dashboard.tunnel);
  const guidedTunnelConfigured = tunnelRuntimeCredentialAvailable(props.dashboard.tunnel) && props.dashboard.tunnel.profileExists;
  const tunnelPresentation = tunnelAuthPresentation(props.dashboard.tunnel);
  const remoteMcp = props.dashboard.remoteMcp ?? { ...EMPTY_REMOTE_MCP_STATUS, localMcpUrl: props.dashboard.mcp.url };

  const ngrokReady = remoteMcp.transport === 'ngrok' && remoteMcp.installed && remoteMcp.ngrokPath !== null;
  const cloudflaredUpdating = remoteMcp.transport === 'cloudflare' && props.cloudflaredUpdating === true;
  const ngrokAutoInstallAvailable = remoteMcp.transport === 'ngrok' && remoteMcp.automaticInstallAvailable;
  const remoteMcpOnline = remoteMcp.state === 'running';
  const remoteMcpCopyUrl = remoteMcp.transport === 'local' ? remoteMcp.localMcpUrl : remoteMcp.publicMcpUrl;
  const remoteMcpStartReady = remoteMcp.transport === 'local'
    || (remoteMcp.transport === 'ngrok' ? remoteMcp.hasAuthtoken : remoteMcp.configuredPublicOrigin !== null);
  const secureTunnelOnline = props.dashboard.tunnel.state === 'running';
  const activeRemoteConnections = Number(remoteMcpOnline) + Number(secureTunnelOnline);
  const [remoteMethodOpen, setRemoteMethodOpen] = useState(remoteMcpOnline || !guidedTunnelConfigured);
  const [secureMethodOpen, setSecureMethodOpen] = useState(!remoteMcpOnline);
  const [activeSection, setActiveSection] = useState<SettingsSection>(props.initialSection ?? 'general');
  const [apiKey, setApiKey] = useState('');
  const [showApiKey, setShowApiKey] = useState(false);
  const [clientPath, setClientPath] = useState(props.dashboard.tunnel.configuredClientPath ?? '');
  const [tunnelId, setTunnelId] = useState('');
  const [localTunnelBusy, setLocalTunnelBusy] = useState(false);
  const tunnelBusy = props.tunnelBusy === true || localTunnelBusy;
  const tunnelAvailability = tunnelControlAvailability(props.dashboard.tunnel, {
    clientUpdating: props.tunnelClientUpdating === true,
    startPending: props.tunnelStartPending === true,
    stopPending: props.tunnelStopPending === true,
  });
  const tunnelControlsLocked = tunnelBusy
    || props.dashboard.tunnel.state === 'starting'
    || props.dashboard.tunnel.persistent?.state === 'starting';
  const [tunnelMessage, setTunnelMessage] = useState<string | null>(null);
  const [remoteMcpAuthtoken, setRemoteMcpAuthtoken] = useState('');
  const [remoteMcpPublicOrigin, setRemoteMcpPublicOrigin] = useState(remoteMcp.configuredPublicOrigin ?? '');
  const [remoteMcpBusy, setRemoteMcpBusy] = useState(false);
  const [remoteMcpMessage, setRemoteMcpMessage] = useState<string | null>(null);
  const [oauthLogin, setOauthLogin] = useState<TunnelOAuthLoginStatus | null>(null);
  const [oauthBusy, setOauthBusy] = useState(false);
  // The OAuth poll runs for as long as one login state lasts, not once per
  // parent render. A ref keeps it on the newest callbacks without turning them
  // into effect dependencies that tear down and recreate the interval.
  const oauthPollRef = useRef({ poll: props.onGetTunnelOAuthLoginStatus, refresh: props.onRefresh });
  oauthPollRef.current = { poll: props.onGetTunnelOAuthLoginStatus, refresh: props.onRefresh };
  // Last origin received from the host. The draft adopts a new host value only
  // while it still matches this one, so typing is never overwritten.
  const remoteMcpOriginSyncedRef = useRef(remoteMcp.configuredPublicOrigin ?? '');
  const [savedMessage, setSavedMessage] = useState<string | null>(null);
  const [stdioProfile, setStdioProfile] = useState<PermissionProfileName>(props.dashboard.stdioPermissionProfile);
  const [strictRoots, setStrictRoots] = useState(props.dashboard.stdioStrictRoots);
  const [allowedRootsText, setAllowedRootsText] = useState(props.dashboard.stdioAllowedRoots.join('\n'));
  const [stdioDirty, setStdioDirty] = useState(false);
  const [stdioMessage, setStdioMessage] = useState<string | null>(null);
  const [policyError, setPolicyError] = useState<string | null>(null);
  const [backupMessage, setBackupMessage] = useState<string | null>(null);
  const [backupError, setBackupError] = useState<string | null>(null);
  const [backupBusy, setBackupBusy] = useState(false);
  const [recoveryBusyId, setRecoveryBusyId] = useState<string | null>(null);
  const [recoveryMessage, setRecoveryMessage] = useState<string | null>(null);
  const [recoveryError, setRecoveryError] = useState<string | null>(null);
  const [portableSourcePath, setPortableSourcePath] = useState<string>(props.portableMigration?.candidates[0]?.dataPath ?? '');
  const [portableImportBusy, setPortableImportBusy] = useState(false);
  const [portableImportMessage, setPortableImportMessage] = useState<string | null>(null);
  const [portableImportError, setPortableImportError] = useState<string | null>(null);

  useEffect(() => {
    const candidates = props.portableMigration?.candidates ?? [];
    if (!candidates.some((candidate) => candidate.dataPath === portableSourcePath)) {
      setPortableSourcePath(candidates[0]?.dataPath ?? '');
    }
  }, [props.portableMigration, portableSourcePath]);

  async function handlePortableImport(): Promise<void> {
    if (!props.onImportPortableProfile || portableSourcePath.length === 0) return;
    setPortableImportError(null);
    setPortableImportMessage(null);
    const confirmed = await confirmAction(t('portableMigration.confirmOverwrite'), props.locale);
    if (!confirmed) return;
    setPortableImportBusy(true);
    try {
      const result = await props.onImportPortableProfile(portableSourcePath);
      setPortableImportMessage(t('portableMigration.importSuccess', { workspaces: result.workspaceCount }));
    } catch (cause: unknown) {
      setPortableImportError(cause instanceof Error ? cause.message : t('portableMigration.importFailed'));
    } finally {
      setPortableImportBusy(false);
    }
  }
  const [trashVisibleCount, setTrashVisibleCount] = useState(RECOVERY_PAGE_SIZE);
  const [checkpointVisibleCount, setCheckpointVisibleCount] = useState(RECOVERY_PAGE_SIZE);
  const [backupVisibleCount, setBackupVisibleCount] = useState(RECOVERY_PAGE_SIZE);
  const [retentionBusy, setRetentionBusy] = useState(false);
  const [purgeBusyCategory, setPurgeBusyCategory] = useState<'trash' | 'checkpoints' | 'backups' | null>(null);
  const [factoryResetBusy, setFactoryResetBusy] = useState(false);
  const [factoryResetError, setFactoryResetError] = useState<string | null>(null);

  useEffect(() => {
    if (props.requestedSection === undefined) return;
    setActiveSection(props.requestedSection.section);
  }, [props.requestedSection]);

  useEffect(() => {
    if (remoteMcpOnline) {
      setRemoteMethodOpen(true);
      setSecureMethodOpen(false);
      return;
    }
    if (secureTunnelOnline) setSecureMethodOpen(true);
  }, [remoteMcpOnline, secureTunnelOnline]);

  useEffect(() => {
    const request = props.requestedSection;
    if (request?.focus === undefined || activeSection !== request.section) return;
    const frame = window.requestAnimationFrame(() => {
      const target = document.querySelector<HTMLElement>(`[data-settings-focus="${request.focus}"]`);
      target?.scrollIntoView({ behavior: 'smooth', block: 'center' });
      target?.focus({ preventScroll: true });
    });
    return (): void => { window.cancelAnimationFrame(frame); };
  }, [activeSection, props.requestedSection]);

  const persistedRootsText = props.dashboard.stdioAllowedRoots.join('\n');
  useEffect(() => {
    if (stdioDirty) return;
    setStdioProfile(props.dashboard.stdioPermissionProfile);
    setStrictRoots(props.dashboard.stdioStrictRoots);
    setAllowedRootsText(persistedRootsText);
  }, [props.dashboard.stdioPermissionProfile, props.dashboard.stdioStrictRoots, persistedRootsText, stdioDirty]);

  useEffect(() => {
    setClientPath(props.dashboard.tunnel.configuredClientPath ?? '');
  }, [props.dashboard.tunnel.configuredClientPath]);

  useEffect(() => {
    setTrashVisibleCount(RECOVERY_PAGE_SIZE);
    setCheckpointVisibleCount(RECOVERY_PAGE_SIZE);
    setBackupVisibleCount(RECOVERY_PAGE_SIZE);
  }, [props.dashboard.selectedWorkspace?.id]);

  useEffect(() => {
    const hostOrigin = remoteMcp.configuredPublicOrigin ?? null;
    const synced = remoteMcpOriginSyncedRef.current;
    if ((hostOrigin ?? '') === synced) return;
    remoteMcpOriginSyncedRef.current = hostOrigin ?? '';
    setRemoteMcpPublicOrigin((draft) => adoptRemoteMcpOrigin(draft, synced, hostOrigin));
  }, [remoteMcp.configuredPublicOrigin]);

  useEffect(() => {
    if (oauthLogin?.state !== 'waiting_for_browser' && oauthLogin?.state !== 'exchanging') return;
    let cancelled = false;
    const poll = window.setInterval(() => {
      void oauthPollRef.current.poll().then(async (status) => {
        if (cancelled) return;
        setOauthLogin(status);
        if (status.state === 'completed') await oauthPollRef.current.refresh();
      }).catch(() => undefined);
    }, 1_000);
    return (): void => { cancelled = true; window.clearInterval(poll); };
  }, [oauthLogin?.state]);

  function updateDestructivePolicy(next: DestructiveDeletePolicy): void {
    void props.onDestructiveDeletePolicyChange(next);
  }

  function setDestructiveApproval(key: DestructiveApprovalKey, enabled: boolean): void {
    const current = props.dashboard.destructiveDeletePolicy;
    updateDestructivePolicy({
      ...current,
      protectCriticalFiles: true,
      recoverableDelete: true,
      approvals: { ...current.approvals, [key]: enabled },
    });
  }

  async function restoreTrashItem(workspaceId: string, recoveryId: string, relativePath: string, kind: 'deleted' | 'replacement_backup'): Promise<void> {
    const isReplacementBackup = kind === 'replacement_backup';
    const confirmed = await confirmAction(t(isReplacementBackup ? 'settingsPage.restoreReplacementConfirm' : 'settingsPage.restoreDeletedConfirm', { path: relativePath }), props.locale);
    if (!confirmed) return;
    setRecoveryBusyId(recoveryId);
    setRecoveryError(null);
    try {
      await props.onRestoreRecoveryItem(workspaceId, recoveryId);
      setRecoveryMessage(t('settingsPage.restoredPath', { path: relativePath }));
    } catch (cause: unknown) {
      setRecoveryError(cause instanceof Error ? cause.message : t('settingsPage.restoreFailed'));
    } finally {
      setRecoveryBusyId(null);
    }
  }

  async function restoreCheckpoint(workspaceId: string, checkpointId: string, paths: readonly string[]): Promise<void> {
    const confirmed = await confirmAction(t('settingsPage.restoreCheckpointConfirm', { count: paths.length }), props.locale);
    if (!confirmed) return;
    setRecoveryBusyId(checkpointId);
    setRecoveryError(null);
    try {
      await props.onRestoreCheckpoint(workspaceId, checkpointId);
      setRecoveryMessage(t('settingsPage.checkpointRestored'));
    } catch (cause: unknown) {
      setRecoveryError(cause instanceof Error ? cause.message : t('settingsPage.checkpointRestoreFailed'));
    } finally {
      setRecoveryBusyId(null);
    }
  }

  async function saveStdioPolicy(): Promise<void> {
    const roots = parseDelimitedList(allowedRootsText, { caseInsensitive: true });
    if (strictRoots && roots.length === 0) {
      setPolicyError(t('settingsPage.stdioRootsRequired'));
      return;
    }
    setPolicyError(null);
    try {
      const restartRequired = await props.onStdioPolicyChange(stdioProfile, strictRoots, roots);
      setStdioDirty(false);
      setStdioMessage(restartRequired ? t('settingsPage.stdioReconnectRequired') : t('settings.saved'));
    } catch (cause: unknown) {
      setPolicyError(cause instanceof Error ? cause.message : 'Could not save STDIO policy');
    }
  }

  async function factoryReset(): Promise<void> {
    setFactoryResetBusy(true);
    setFactoryResetError(null);
    try {
      await props.onFactoryReset();
    } catch (cause: unknown) {
      setFactoryResetError(cause instanceof Error ? cause.message : t('settingsPage.factoryResetFailed'));
    } finally {
      setFactoryResetBusy(false);
    }
  }

  async function saveTunnelClientPath(): Promise<void> {
    setTunnelMessage(null);
    try {
      await props.onSetTunnelClientPath(clientPath);
      setSavedMessage(clientPath.trim().length === 0 ? t('settingsPage.usingBundled') : t('settings.saved'));
    } catch (cause: unknown) {
      setTunnelMessage(cause instanceof Error ? cause.message : 'Could not save tunnel-client');
      await props.onRefresh().catch(() => undefined);
    }
  }

  async function browseTunnelClient(): Promise<void> {
    try {
      const selected = await props.onChooseTunnelClientPath();
      if (selected === null) return;
      setClientPath(selected);
      await props.onSetTunnelClientPath(selected);
      setSavedMessage(t('settingsPage.tunnelClientSaved'));
    } catch (cause: unknown) {
      setTunnelMessage(cause instanceof Error ? cause.message : 'Could not select tunnel-client');
    }
  }

  async function configureTunnel(): Promise<void> {
    if (tunnelId.trim().length === 0) {
      setTunnelMessage(t('settingsPage.tunnelIdRequired'));
      return;
    }
    setLocalTunnelBusy(true);
    setTunnelMessage(null);
    try {
      const profilePath = await props.onConfigureTunnelProfile(tunnelId.trim());
      setTunnelMessage(t('settingsPage.tunnelConfigured', { path: profilePath }));
    } catch (cause: unknown) {
      setTunnelMessage(cause instanceof Error ? cause.message : t('settingsPage.tunnelSetupFailed'));
    } finally {
      setLocalTunnelBusy(false);
    }
  }

  async function reconnectSameTunnel(): Promise<void> {
    setLocalTunnelBusy(true);
    setTunnelMessage(null);
    try {
      await props.onStartTunnel();
      setTunnelMessage(t('settingsPage.reconnectRequested'));
    } catch (cause: unknown) {
      setTunnelMessage(cause instanceof Error ? cause.message : t('settingsPage.reconnectFailed'));
    } finally { setLocalTunnelBusy(false); }
  }

  async function stopPersistentTunnel(): Promise<void> {
    setTunnelMessage(null);
    try {
      await props.onStopTunnel();
      setTunnelMessage(t('settingsPage.tunnelStopped'));
    } catch (cause: unknown) {
      setTunnelMessage(cause instanceof Error ? cause.message : t('settingsPage.tunnelStopFailed'));
    }
  }

  async function beginOAuthLogin(): Promise<void> {
    setOauthBusy(true);
    setTunnelMessage(null);
    try {
      const status = await props.onBeginTunnelOAuthLogin();
      setOauthLogin(status);
      if (!status.available && status.message !== null) setTunnelMessage(status.message);
    } catch (cause: unknown) {
      setTunnelMessage(cause instanceof Error ? cause.message : 'OAuth login could not be started');
    } finally { setOauthBusy(false); }
  }

  async function rollbackToLegacyAuth(): Promise<void> {
    setOauthBusy(true);
    try {
      await props.onSwitchTunnelAuthToLegacy();
      await props.onRefresh();
      setOauthLogin(null);
    } catch (cause: unknown) {
      setTunnelMessage(cause instanceof Error ? cause.message : 'Could not switch back to Runtime API key authentication');
    } finally { setOauthBusy(false); }
  }

  async function logoutOAuth(): Promise<void> {
    setOauthBusy(true);
    try {
      await props.onLogoutTunnelOAuth();
      await props.onRefresh();
      setOauthLogin(null);
    } catch (cause: unknown) {
      setTunnelMessage(cause instanceof Error ? cause.message : 'OAuth logout failed');
    } finally { setOauthBusy(false); }
  }

  async function setRecoveryRetentionDays(days: number): Promise<void> {
    const previousDays = props.dashboard.settings.recoveryRetentionDays;
    if (days > 0 && (previousDays === 0 || days < previousDays)) {
      const confirmed = await confirmAction(t('settingsPage.retentionConfirm', { days }), props.locale);
      if (!confirmed) return;
    }
    setRetentionBusy(true);
    setRecoveryError(null);
    try {
      await props.onUserSettingsChange({ ...props.dashboard.settings, recoveryRetentionDays: days });
      setRecoveryMessage(days === 0 ? t('settingsPage.retentionForever') : t('settingsPage.retentionSaved', { days }));
    } catch (cause: unknown) {
      setRecoveryError(cause instanceof Error ? cause.message : t('settingsPage.retentionSaveFailed'));
    } finally {
      setRetentionBusy(false);
    }
  }

  async function purgeRecoveryData(category: 'trash' | 'checkpoints' | 'backups'): Promise<void> {
    const confirmKey = category === 'trash' ? 'settingsPage.deleteTrashConfirm'
      : category === 'checkpoints' ? 'settingsPage.deleteCheckpointsConfirm'
        : 'settingsPage.deleteBackupsConfirm';
    if (!await confirmAction(t(confirmKey), props.locale)) return;
    setPurgeBusyCategory(category);
    if (category === 'backups') setBackupError(null);
    else setRecoveryError(null);
    try {
      const result = await window.lnwjud.purgeRecoveryData({ category, userConfirmed: true });
      await props.onRefresh();
      const message = t('settingsPage.deletedRecoveryCount', { count: result.deleted });
      if (category === 'backups') setBackupMessage(message);
      else setRecoveryMessage(message);
    } catch (cause: unknown) {
      const message = cause instanceof Error ? cause.message : t('settingsPage.deleteRecoveryFailed');
      if (category === 'backups') setBackupError(message);
      else setRecoveryError(message);
    } finally {
      setPurgeBusyCategory(null);
    }
  }

  async function createBackupNow(): Promise<void> {
    setBackupBusy(true);
    setBackupError(null);
    try {
      await props.onCreateBackup();
      setBackupMessage(t('settingsPage.backupCompleted'));
    } catch (cause: unknown) {
      setBackupError(cause instanceof Error ? cause.message : 'Backup failed');
    } finally {
      setBackupBusy(false);
    }
  }

  async function scheduleRestore(backupId: string): Promise<void> {
    setBackupBusy(true);
    setBackupError(null);
    try {
      // The host shows its own restore confirmation, so this path must not add
      // a second one. A declined dialog resolves here instead of rejecting, and
      // `restoreScheduleOutcome` is what keeps it from reading as success.
      const outcome = restoreScheduleOutcome(await props.onScheduleRestoreBackup(backupId));
      if (outcome === 'not-scheduled') {
        setBackupError(t('settingsPage.restoreNotScheduled'));
        return;
      }
      setBackupMessage(t(outcome === 'scheduled-restart' ? 'settingsPage.restoreScheduledRestart' : 'settingsPage.restoreScheduled'));
    } catch (cause: unknown) {
      setBackupError(cause instanceof Error ? cause.message : 'Could not schedule restore');
    } finally {
      setBackupBusy(false);
    }
  }

  async function runRemoteMcpAction(action: 'install' | 'save' | 'domain' | 'start' | 'stop' | 'resetOauth'): Promise<void> {
    if (action === 'resetOauth') {
      const confirmed = await confirmAction(t('settingsPage.reconnectChatgptConfirm'), props.locale);
      if (!confirmed) return;
    }
    setRemoteMcpBusy(true);
    setRemoteMcpMessage(null);
    try {
      if (action === 'install') await window.lnwjud.installRemoteMcpProvider();
      if (action === 'save') {
        await window.lnwjud.saveRemoteMcpAuthtoken({ authtoken: remoteMcpAuthtoken });
        setRemoteMcpAuthtoken('');
      }
      if (action === 'domain') {
        const status = await window.lnwjud.setRemoteMcpPublicOrigin({ publicOrigin: remoteMcpPublicOrigin });
        applyRemoteMcpOrigin(status.configuredPublicOrigin);
      }
      if (action === 'start') await window.lnwjud.startRemoteMcp();
      if (action === 'stop') await window.lnwjud.stopRemoteMcp();
      if (action === 'resetOauth') await window.lnwjud.resetRemoteMcpOAuth();
      await props.onRefresh();
      setRemoteMcpMessage(t('settingsPage.remoteUpdated'));
    } catch (cause: unknown) {
      setRemoteMcpMessage(cause instanceof Error ? cause.message : 'Remote MCP action failed');
    } finally {
      setRemoteMcpBusy(false);
    }
  }

  async function setRemoteMcpTransport(transport: RemoteMcpTransport): Promise<void> {
    setRemoteMcpBusy(true);
    setRemoteMcpMessage(null);
    try {
      const status = await window.lnwjud.setRemoteMcpTransport({ transport });
      applyRemoteMcpOrigin(status.configuredPublicOrigin);
      await props.onRefresh();
      setRemoteMcpMessage(t('settingsPage.remoteTransportUpdated'));
    } catch (cause: unknown) {
      setRemoteMcpMessage(cause instanceof Error ? cause.message : 'Remote MCP transport update failed');
    } finally {
      setRemoteMcpBusy(false);
    }
  }

  /** Values the host returned for the origin field; keeps the draft in sync. */
  function applyRemoteMcpOrigin(origin: string | null): void {
    remoteMcpOriginSyncedRef.current = origin ?? '';
    setRemoteMcpPublicOrigin(origin ?? '');
  }

  function failureMessage(cause: unknown, fallback: string): string {
    return cause instanceof Error && cause.message.trim().length > 0 ? cause.message : fallback;
  }

  async function openExternalSetupPage(target: ExternalSetupTarget, report: (message: string) => void): Promise<void> {
    try {
      await props.onOpenExternalSetupPage(target);
    } catch (cause: unknown) {
      report(failureMessage(cause, t('error.openExternalPage')));
    }
  }

  async function startTunnel(): Promise<void> {
    setTunnelMessage(null);
    try {
      await props.onStartTunnel();
    } catch (cause: unknown) {
      setTunnelMessage(failureMessage(cause, t('error.tunnelStart')));
    }
  }

  async function cancelOAuthLogin(): Promise<void> {
    try {
      setOauthLogin(await props.onCancelTunnelOAuthLogin());
    } catch (cause: unknown) {
      setTunnelMessage(failureMessage(cause, t('error.desktopService')));
    }
  }

  async function saveTunnelApiKey(): Promise<void> {
    try {
      await props.onSaveTunnelApiKey(apiKey);
      setApiKey('');
      setSavedMessage(t('settings.saved'));
    } catch (cause: unknown) {
      setTunnelMessage(failureMessage(cause, t('error.desktopService')));
    }
  }

  async function copyRemoteMcpUrl(): Promise<void> {
    const value = remoteMcpCopyUrl;
    if (value === null) return;
    if (!(await copyTextToClipboard(value))) {
      setRemoteMcpMessage(t('error.copyFailed'));
      return;
    }
    setRemoteMcpMessage(t('settingsPage.remoteUrlCopied'));
  }

  async function openNgrokAuthtokenPage(): Promise<void> {
    setRemoteMcpMessage(null);
    try {
      await props.onOpenExternalSetupPage('ngrok_authtoken');
    } catch (cause: unknown) {
      const detail = cause instanceof Error ? cause.message : '';
      setRemoteMcpMessage(`ERROR: ${t('settingsPage.ngrokOpenFailed', { detail: detail.length === 0 ? '' : ` — ${detail}` })}`);
    }
  }

  const navItems: readonly { id: SettingsSection; icon: string; title: string; description: string }[] = [
    { id: 'general', icon: '⌘', title: t('settingsPage.nav.general'), description: t('settingsPage.nav.generalDesc') },
    { id: 'security', icon: '◇', title: t('settingsPage.nav.security'), description: t('settingsPage.nav.securityDesc') },
    { id: 'engineering', icon: '⌘', title: t('settingsPage.nav.engineering'), description: t('settingsPage.nav.engineeringDesc') },
    { id: 'tools', icon: '◎', title: t('settingsPage.nav.tools'), description: t('settingsPage.nav.toolsDesc') },
    { id: 'mcp', icon: '⬡', title: 'MCP & Extensions', description: t('settingsPage.nav.mcpDesc') },
    { id: 'tunnel', icon: '↗', title: t('settingsPage.nav.tunnel'), description: t('settingsPage.nav.tunnelDesc') },
    { id: 'backup', icon: '▣', title: t('settingsPage.nav.backup'), description: t('settingsPage.nav.backupDesc') },
  ];

  const userConfigSection: UserConfigSection | null = activeSection === 'backup' || activeSection === 'tunnel' ? null : activeSection;
  const currentNav = navItems.find((item) => item.id === activeSection) ?? navItems[0]!;

  return (
    <div className="page-content settings-page-v2">
      <PageHeading
        className="settings-page-heading"
        eyebrow="CONTROL CENTER"
        eyebrowClassName="settings-eyebrow"
        title={t('settings.title')}
        subtitle={t('settingsPage.subtitle')}
        actions={<div className="settings-health-chip"><span className="status-dot online" />{t('settingsPage.localSettings')}</div>}
      />

      <div className="settings-shell-v2">
        <aside className="settings-subnav" aria-label={t('settingsPage.sectionsAria')}>
          {navItems.map((item) => (
            <ActionButton
              type="button"
              key={item.id}
              className={`settings-nav-item ${activeSection === item.id ? 'is-active' : ''}`}
              aria-current={activeSection === item.id ? 'page' : undefined}
              onClick={() => setActiveSection(item.id)}
            >
              <span className="settings-nav-icon" aria-hidden="true">{item.icon}</span>
              <span className="settings-nav-copy"><strong>{item.title}</strong><small>{item.description}</small></span>
              <span className="settings-nav-chevron" aria-hidden="true">›</span>
            </ActionButton>
          ))}
        </aside>

        <div className="settings-content-v2">
          <header className="settings-section-header">
            <span className="settings-section-kicker">SETTINGS / {currentNav.title.toUpperCase()}</span>
            <h2>{currentNav.title}</h2>
            <p>{currentNav.description}</p>
          </header>

          {activeSection === 'general' ? (
            <>
            <section className="panel settings-card settings-card-polished" aria-label={t('settings.generalTitle')}>
              <SettingsCardHeading icon="A" title={t('settings.generalTitle')} subtitle={t('settingsPage.languageSubtitle')} badge={props.locale.toUpperCase()} />
              <div className="setting-field max-field-width">
                <label className="field-label" htmlFor="locale-select">{t('settings.locale')}</label>
                <FormSelect id="locale-select" className="settings-select" value={props.locale} onChange={(event) => { void props.onLocaleChange(event.target.value as UiLocale); }}>
                  <option value="th">🇹🇭 {t('language.th')}</option>
                  <option value="en">🇺🇸 {t('language.en')}</option>
                </FormSelect>
              </div>
              <p className="hint">{t('settingsPage.languageHint')}</p>
            </section>
            {props.portableMigration?.isPortable && props.portableMigration.candidates.length > 0 && props.onImportPortableProfile ? (
              <section className="panel settings-card settings-card-polished" aria-label={t('portableMigration.settingsTitle')}>
                <SettingsCardHeading icon="⇄" title={t('portableMigration.settingsTitle')} subtitle={t('portableMigration.settingsSubtitle')} badge="PORTABLE" />
                <div className="setting-field max-field-width">
                  <label className="field-label" htmlFor="portable-migration-source-select">{t('portableMigration.selectSource')}</label>
                  <FormSelect
                    id="portable-migration-source-select"
                    className="settings-select"
                    disabled={portableImportBusy}
                    value={portableSourcePath}
                    onChange={(event) => setPortableSourcePath(event.target.value)}
                  >
                    {props.portableMigration.candidates.map((candidate) => (
                      <option key={candidate.dataPath} value={candidate.dataPath}>
                        {t(candidate.flavor === 'native-setup' ? 'portableMigration.flavorNative' : 'portableMigration.flavorLegacy')} — {candidate.dataPath} ({t('portableMigration.stats', { workspaces: candidate.workspaceCount, settings: candidate.settingsCount })})
                      </option>
                    ))}
                  </FormSelect>
                </div>
                {portableImportMessage === null ? null : <StatusMessage tone="success" role="status">{portableImportMessage}</StatusMessage>}
                {portableImportError === null ? null : <StatusMessage tone="warning" role="alert" prefix="⚠️ ">{portableImportError}</StatusMessage>}
                <div className="inline-actions">
                  <ActionButton type="button" disabled={portableImportBusy || portableSourcePath.length === 0} onClick={() => { void handlePortableImport(); }}>
                    {portableImportBusy ? t('portableMigration.importing') : t('portableMigration.importButton')}
                  </ActionButton>
                </div>
              </section>
            ) : null}
            <section className="panel settings-card settings-card-polished" aria-label={t('settingsPage.factoryResetTitle')}>
              <SettingsCardHeading icon="↻" title={t('settingsPage.factoryResetTitle')} subtitle={t('settingsPage.factoryResetSubtitle')} badge="RESET" />
              <StatusMessage tone="warning" role="note" prefix="⚠️ ">{t('settingsPage.factoryResetWarning')}</StatusMessage>
              {factoryResetError === null ? null : <StatusMessage tone="warning" role="alert" prefix="⚠️ ">{factoryResetError}</StatusMessage>}
              <div className="inline-actions factory-reset-actions">
                <ActionButton type="button" disabled={factoryResetBusy} onClick={() => { void factoryReset(); }}>
                  {factoryResetBusy ? t('settingsPage.factoryResetWorking') : t('settingsPage.factoryResetButton')}
                </ActionButton>
              </div>
            </section>
            </>
          ) : null}

          {activeSection === 'security' ? (
            <>
              <section className="panel settings-card settings-card-polished" aria-label={t('settings.securityTitle')} data-settings-focus="security-profile" tabIndex={-1}>
                <SettingsCardHeading icon="◇" title={t('settings.securityTitle')} subtitle={profileHint(t, props.dashboard.permissionProfile)} badge={props.dashboard.permissionProfile.toUpperCase()} />
                <div className="setting-field max-field-width">
                  <label className="field-label" htmlFor="permission-profile">{t('settings.permissions')}</label>
                  <FormSelect id="permission-profile" aria-label={t('settings.permissions')} className="settings-select" value={props.dashboard.permissionProfile} onChange={(event) => { void props.onPermissionProfileChange(event.target.value as PermissionProfileName); }}>
                    <option value="safe">🛡️ {t('permission.safe')}</option>
                    <option value="balanced">⚖️ {t('permission.balanced')}</option>
                    <option value="full">⚡ {t('permission.full')}</option>
                    <option value="custom">🔧 {t('permission.custom')}</option>
                  </FormSelect>
                </div>
              </section>

              <UserConfigPanel
                locale={props.locale}
                hostPlatform={hostPlatform}
                hostArch={hostArch}
                permissionProfile={props.dashboard.permissionProfile}
                stdioPermissionProfile={props.dashboard.stdioPermissionProfile}
                settings={props.dashboard.settings}
                section="security"
                unrestricted={props.dashboard.unrestricted}
                onUnrestrictedChange={props.onUnrestrictedChange}
                onSave={props.onUserSettingsChange}
                onInstallPdfProvider={props.onInstallPdfProvider}
              />

              <section className="panel settings-card settings-card-polished" aria-label={t('settingsPage.destructiveTitle')}>
                <SettingsCardHeading
                  icon="⌫"
                  title={t('settingsPage.destructiveTitle')}
                  subtitle={t('settingsPage.destructiveSubtitle')}
                  badge={`${Object.values(props.dashboard.destructiveDeletePolicy.approvals).filter(Boolean).length}/9`}
                />
                <StatusMessage tone="warning" role="note" prefix="⚠️ ">{t(nativeDestructivePreferences ? 'settingsPage.nativeDestructivePreferencesNotice' : 'settingsPage.destructiveBypassNotice')}</StatusMessage>
                <div className="setting-grid two-col align-center">
                  <SettingSwitch checked disabled label={t('settingsPage.criticalFilesLabel')} description={t('settingsPage.criticalFilesDesc')} onChange={() => undefined} />
                  <SettingSwitch checked disabled label={t('settingsPage.recoveryTrashLabel')} description={t('settingsPage.recoveryTrashDesc')} onChange={() => undefined} />
                </div>

                <div className="settings-mini-heading"><strong>{t('settingsPage.structuredDelete')}</strong><span>{t('settingsPage.hostActiveProject')}</span></div>
                <SettingSwitch checked={props.dashboard.destructiveDeletePolicy.approvals.delete_file} label="delete_file" description={t('settingsPage.deleteFileDesc')} onChange={(enabled) => setDestructiveApproval('delete_file', enabled)} />

                <div className="settings-mini-heading"><strong>{t('settingsPage.gitDestructiveFamilies')}</strong><span>{t('settingsPage.exactScopedOnly')}</span></div>
                <div className="setting-grid two-col align-center">
                  <SettingSwitch checked={props.dashboard.destructiveDeletePolicy.approvals.git_rm} label="git_rm" description={t('settingsPage.gitRmDesc')} onChange={(enabled) => setDestructiveApproval('git_rm', enabled)} />
                  <SettingSwitch checked={props.dashboard.destructiveDeletePolicy.approvals.git_clean} label="git_clean" description={t('settingsPage.gitCleanDesc')} onChange={(enabled) => setDestructiveApproval('git_clean', enabled)} />
                  <SettingSwitch checked={props.dashboard.destructiveDeletePolicy.approvals.git_reset_restore} label="git_reset_restore" description={t('settingsPage.gitResetDesc')} onChange={(enabled) => setDestructiveApproval('git_reset_restore', enabled)} />
                </div>

                <div className="settings-mini-heading"><strong>{t('settingsPage.shellFamilies')}</strong><span>{t('settingsPage.notRecoveryTrashBacked')}</span></div>
                <div className="setting-grid two-col align-center">
                  <SettingSwitch checked={props.dashboard.destructiveDeletePolicy.approvals.shell_rm_unlink} label="shell_rm_unlink" description={t('settingsPage.shellRmDesc')} onChange={(enabled) => setDestructiveApproval('shell_rm_unlink', enabled)} />
                  <SettingSwitch checked={props.dashboard.destructiveDeletePolicy.approvals.shell_rmdir} label="shell_rmdir" description={t('settingsPage.shellRmdirDesc')} onChange={(enabled) => setDestructiveApproval('shell_rmdir', enabled)} />
                  <SettingSwitch checked={props.dashboard.destructiveDeletePolicy.approvals.shell_del_erase} label="shell_del_erase" description={t('settingsPage.shellDelDesc')} onChange={(enabled) => setDestructiveApproval('shell_del_erase', enabled)} />
                </div>

                {hostPlatform === 'win32' ? (
                  <>
                    <div className="settings-mini-heading"><strong>{t('settingsPage.wslDestructiveFamilies')}</strong><span>{t('settingsPage.exactScopedOnly')}</span></div>
                    <div className="setting-grid two-col align-center">
                      <SettingSwitch checked={props.dashboard.destructiveDeletePolicy.approvals.wsl_rm_unlink} label="wsl_rm_unlink" description={t('settingsPage.wslRmDesc')} onChange={(enabled) => setDestructiveApproval('wsl_rm_unlink', enabled)} />
                      <SettingSwitch checked={props.dashboard.destructiveDeletePolicy.approvals.wsl_rmdir} label="wsl_rmdir" description={t('settingsPage.wslRmdirDesc')} onChange={(enabled) => setDestructiveApproval('wsl_rmdir', enabled)} />
                    </div>
                  </>
                ) : null}

                <p className="hint">{t('settingsPage.fullProfileHint')}</p>
              </section>

              <section className="panel settings-card settings-card-polished" aria-label={t('settingsPage.stdioTitle')}>
                <SettingsCardHeading icon="▦" title={t('settingsPage.stdioTitle')} subtitle={t('settingsPage.stdioSubtitle')} badge={props.dashboard.stdioPermissionProfile.toUpperCase()} />
                <div className="setting-grid two-col align-center">
                  <div className="setting-field">
                    <label className="field-label" htmlFor="stdio-profile">{t('settingsPage.stdioPermissionProfile')}</label>
                    <FormSelect id="stdio-profile" className="settings-select" value={stdioProfile} onChange={(event) => { setStdioProfile(event.target.value as PermissionProfileName); setStdioDirty(true); }}>
                      <option value="safe">{t('profile.safe')}</option><option value="balanced">{t('profile.balanced')}</option><option value="full">{t('profile.full')}</option><option value="custom">{t('profile.custom')}</option>
                    </FormSelect>
                  </div>
                  <SettingSwitch checked={strictRoots} label={t('settingsPage.stdioStrictLabel')} description={t('settingsPage.stdioStrictDesc')} onChange={(enabled) => { setStrictRoots(enabled); setStdioDirty(true); }} />
                </div>
                <div className="setting-field">
                  <label className="field-label" htmlFor="stdio-roots">{t('settingsPage.stdioRootsLabel')}</label>
                  <FormTextarea id="stdio-roots" className="settings-textarea" rows={5} value={allowedRootsText} placeholder={hostPlatform === 'win32' ? 'E:\\Projects\\MyApp\nD:\\Shared\\Source' : '/Users/name/Projects\n/home/name/Source'} onChange={(event) => { setAllowedRootsText(event.target.value); setStdioDirty(true); }} />
                </div>
                <div className="inline-actions"><ActionButton type="button" className="btn-save-gold" disabled={!stdioDirty} onClick={() => { void saveStdioPolicy(); }}>{t('settingsPage.stdioSave')}</ActionButton></div>
                {policyError === null ? null : <StatusMessage tone="warning" role="alert" prefix="⚠️ ">{policyError}</StatusMessage>}
                {stdioMessage === null ? null : <StatusMessage tone="success" prefix="✓ ">{stdioMessage}</StatusMessage>}
              </section>
            </>
          ) : null}

          {userConfigSection === null || userConfigSection === 'security' ? null : (
            <UserConfigPanel
              locale={props.locale}
              hostPlatform={hostPlatform}
              hostArch={hostArch}
              permissionProfile={props.dashboard.permissionProfile}
              stdioPermissionProfile={props.dashboard.stdioPermissionProfile}
              settings={props.dashboard.settings}
              selectedWorkspace={props.dashboard.selectedWorkspace}
              engineeringStatus={props.dashboard.engineeringHarnessStatus}
              section={userConfigSection}
              updatesUnavailable={props.updatesUnavailable ?? false}
              unrestricted={props.dashboard.unrestricted}
              onUnrestrictedChange={props.onUnrestrictedChange}
              onSave={props.onUserSettingsChange}
              onInstallPdfProvider={props.onInstallPdfProvider}
            />
          )}

          {activeSection === 'tunnel' ? (
            <>
              <div className="connection-choice-intro" role="note">
                <div>
                  <strong>{t('settingsPage.chooseConnection')}</strong>
                  <p>{t('settingsPage.chooseConnectionDesc')}</p>
                </div>
                <span className={`connection-count-chip ${activeRemoteConnections > 1 ? 'is-dual' : activeRemoteConnections === 1 ? 'is-online' : ''}`}>{activeRemoteConnections} {t('settingsPage.onlineConnections')}</span>
              </div>

              <details
                className="connection-method-stack is-recommended"
                open={remoteMethodOpen}
                onToggle={(event) => setRemoteMethodOpen(event.currentTarget.open)}
              >
                <summary className="connection-method-summary">
                  <div className="connection-method-summary-copy">
                    <span className="connection-method-kicker">{t('settingsPage.remoteRecommended')}</span>
                    <strong>{t('settingsPage.remoteMcpTitle')}</strong>
                    <span>{t('settingsPage.remoteSummary')}</span>
                  </div>
                  <div className="connection-method-summary-status">
                    <span className={`connection-method-live-dot ${remoteMcpOnline ? 'is-online' : ''}`} aria-hidden="true" />
                    <span>{remoteMcpOnline ? t('status.online') : remoteMcpStartReady ? t('status.ready') : t('status.setup')}</span>
                    <span className="connection-method-chevron" aria-hidden="true">⌄</span>
                  </div>
                </summary>
                <section className="panel settings-card settings-card-polished guided-tunnel-launch-card connection-method-panel" aria-label={t('settingsPage.remoteMcpAria')}>
                <SettingsCardHeading
                  icon="◎"
                  title={t('settingsPage.remoteMcpTitle')}
                  subtitle={t('settingsPage.remoteSubtitle')}
                  badge={remoteMcp.state === 'running' ? t('status.running') : remoteMcpStartReady ? t('status.ready') : t('status.setup')}
                />
                <div className="setting-field remote-mcp-transport-field">
                  <label className="field-label" htmlFor="remote-mcp-transport">{t('settingsPage.remoteTransportLabel')}</label>
                  <FormSelect id="remote-mcp-transport" value={remoteMcp.transport} disabled={remoteMcpBusy || remoteMcpOnline || remoteMcp.state === 'starting'} onChange={(event) => { void setRemoteMcpTransport(event.target.value as RemoteMcpTransport); }}>
                    <option value="ngrok">{t('settingsPage.remoteTransportNgrok')}</option>
                    <option value="cloudflare">{t('settingsPage.remoteTransportCloudflare')}</option>
                    <option value="custom">{t('settingsPage.remoteTransportCustom')}</option>
                    <option value="local">{t('settingsPage.remoteTransportLocal')}</option>
                  </FormSelect>
                  <p className="hint">{t('settingsPage.remoteTransportHint')}</p>
                </div>
                <div className="setting-grid two-col">
                  <div className="setting-field">
                    <span className="field-label">{t('settingsPage.localMcp')}</span>
                    <code className="settings-path-display">{remoteMcp.localMcpUrl ?? props.dashboard.mcp.url ?? t('settingsPage.localMcpAutoPending')}</code>
                    <p className="hint">{t('settingsPage.remoteLoopbackHint')}</p>
                  </div>
                  {remoteMcp.transport === 'local' ? null : (
                    <div className="setting-field">
                      <span className="field-label">{t('settingsPage.publicMcpUrl')}</span>
                      <code className="settings-path-display">{remoteMcp.publicMcpUrl ?? '—'}</code>
                      <p className="hint">{remoteMcp.transport === 'ngrok' ? t('settingsPage.remotePublicUrlHint') : t('settingsPage.externalPublicMcpUrlHint')}</p>
                    </div>
                  )}
                </div>
                {remoteMcp.transport === 'ngrok' ? (
                <div className="tunnel-setup-box">
                  <div className="settings-mini-heading"><strong>{t('settingsPage.prepareNgrok')}</strong><span>{ngrokReady ? t('status.ready') : remoteMcp.state === 'installing' ? t('status.installing') : t('status.notReady')}</span></div>
                  <p className="hint">{t('settingsPage.ngrokVerifyHint')}</p>
                  <div className={`${ngrokReady ? 'toast-success-banner' : 'alert-box-warning'} ngrok-readiness-banner`} role="status">
                    <strong>{ngrokReady ? t('settingsPage.ngrokReady') : t('settingsPage.ngrokMissing')}</strong>
                    {ngrokReady && remoteMcp.ngrokPath !== null ? <code className="ngrok-ready-path">{remoteMcp.ngrokPath}</code> : null}
                  </div>
                  <div className="inline-actions">
                    {ngrokAutoInstallAvailable ? (
                      <ActionButton type="button" className="btn-save-gold" disabled={remoteMcpBusy || remoteMcp.state === 'running' || ngrokReady} onClick={() => { void runRemoteMcpAction('install'); }}>
                        {ngrokReady
                          ? t('settingsPage.ngrokReadyButton')
                          : remoteMcp.state === 'installing'
                            ? t('settingsPage.ngrokInstalling')
                            : remoteMcp.automaticInstallMethod === 'homebrew'
                              ? t('settingsPage.ngrokInstallHomebrew')
                              : remoteMcp.state === 'error'
                                ? t('settingsPage.ngrokRepair')
                                : t('settingsPage.ngrokInstall')}
                      </ActionButton>
                    ) : null}
                    {!ngrokReady && !ngrokAutoInstallAvailable ? <ActionButton type="button" disabled={remoteMcpBusy} onClick={() => { void openExternalSetupPage('ngrok_download', setRemoteMcpMessage); }}>{t('settingsPage.ngrokDownload')}</ActionButton> : null}
                    <ActionButton type="button" disabled={remoteMcpBusy} onClick={() => { void openNgrokAuthtokenPage(); }}>{t('settingsPage.ngrokAuthtokenPage')}</ActionButton>
                  </div>
                  <label className="field-label" htmlFor="remote-mcp-domain">{t('settingsPage.ngrokDomainLabel')}</label>
                  <div className="form-row"><FormInput id="remote-mcp-domain" type="text" autoComplete="off" placeholder="example.ngrok-free.app" value={remoteMcpPublicOrigin} onChange={(event) => setRemoteMcpPublicOrigin(event.target.value)} /><ActionButton type="button" disabled={remoteMcpBusy || remoteMcpOnline || remoteMcp.state === 'starting'} onClick={() => { void runRemoteMcpAction('domain'); }}>{t('settingsPage.ngrokDomainSave')}</ActionButton></div>
                  <p className="hint">{t('settingsPage.ngrokDomainHint')}</p>
                  <label className="field-label" htmlFor="remote-mcp-authtoken">{t('settingsPage.ngrokAuthtokenLabel')}</label>
                  <div className="form-row"><FormInput id="remote-mcp-authtoken" type="password" autoComplete="off" placeholder={remoteMcp.hasAuthtoken ? '••••••••••••••••' : '2abc...'} value={remoteMcpAuthtoken} onChange={(event) => setRemoteMcpAuthtoken(event.target.value)} /><ActionButton type="button" className="btn-save-gold" disabled={remoteMcpBusy || remoteMcpAuthtoken.trim().length === 0} onClick={() => { void runRemoteMcpAction('save'); }}>{t('settingsPage.saveSecurely')}</ActionButton></div>
                  <p className="hint">{remoteMcp.hasAuthtoken ? t('settingsPage.ngrokStored', { storage: secureStorageLabel }) : t('settingsPage.ngrokPlaintextHint')}</p>
                </div>
                ) : null}
                {(remoteMcp.transport === 'cloudflare' || remoteMcp.transport === 'custom') ? (
                  <div className="tunnel-setup-box">
                    <div className="settings-mini-heading"><strong>{remoteMcp.transport === 'cloudflare' ? t('settingsPage.cloudflareSetup') : t('settingsPage.customUrlSetup')}</strong><span>{remoteMcp.configuredPublicOrigin === null ? t('status.setup') : t('status.ready')}</span></div>
                    {remoteMcp.transport === 'cloudflare' && remoteMcp.cloudflaredVersions !== undefined ? (
                      <TunnelVersionInfo versions={remoteMcp.cloudflaredVersions} t={t} />
                    ) : null}
                    <p className="hint">{t('settingsPage.externalProxyHint')}</p>
                    <label className="field-label" htmlFor="remote-mcp-public-origin">{t('settingsPage.externalPublicOriginLabel')}</label>
                    <div className="form-row"><FormInput id="remote-mcp-public-origin" type="text" autoComplete="off" placeholder="https://mcp.example.com" value={remoteMcpPublicOrigin} onChange={(event) => setRemoteMcpPublicOrigin(event.target.value)} /><ActionButton type="button" disabled={remoteMcpBusy || remoteMcpOnline || remoteMcp.state === 'starting'} onClick={() => { void runRemoteMcpAction('domain'); }}>{t('settingsPage.ngrokDomainSave')}</ActionButton></div>
                    <p className="hint">{t('settingsPage.externalPublicOriginHint')}</p>
                    <span className="field-label">{t('settingsPage.externalGatewayLabel')}</span>
                    <code className="settings-path-display">{remoteMcp.configuredGatewayUrl ?? remoteMcp.localGatewayUrl ?? t('settingsPage.externalGatewayPending')}</code>
                    <p className="hint">{t('settingsPage.externalGatewayHint')}</p>
                  </div>
                ) : null}
                {remoteMcp.transport === 'local' ? (
                  <StatusMessage tone="neutral">{t('settingsPage.localDirectHint')}</StatusMessage>
                ) : null}
                <div className="tunnel-setup-box">
                  <div className="settings-mini-heading"><strong>{remoteMcp.transport === 'local' ? t('settingsPage.startLocalMcp') : t('settingsPage.startRemoteMcp')}</strong><span>{remoteMcp.transport === 'local' ? t('status.ready') : remoteMcp.oauthConnected ? t('status.linked') : remoteMcp.oauthProtected ? t('status.ready') : t('status.authRequired')}</span></div>
                  <div className="inline-actions">
                    <ActionButton type="button" className="btn-save-gold" disabled={remoteMcpBusy || cloudflaredUpdating || !remoteMcpStartReady || remoteMcp.state === 'running'} onClick={() => { void runRemoteMcpAction('start'); }}>{cloudflaredUpdating ? t('settingsPage.cloudflaredUpdating') : remoteMcpBusy && remoteMcp.state !== 'running' ? t('settingsPage.working') : remoteMcp.transport === 'local' ? t('settingsPage.startLocalMcpButton') : t('settingsPage.startRemoteMcpButton')}</ActionButton>
                    <ActionButton type="button" disabled={remoteMcpBusy || remoteMcp.state !== 'running'} onClick={() => { void runRemoteMcpAction('stop'); }}>{t('settingsPage.stop')}</ActionButton>
                    <ActionButton type="button" disabled={remoteMcpCopyUrl === null} onClick={() => { void copyRemoteMcpUrl(); }}>{t('settingsPage.copyMcpUrl')}</ActionButton>
                    {remoteMcp.transport === 'local' ? null : <ActionButton type="button" disabled={remoteMcpBusy || !remoteMcp.oauthConnected} onClick={() => { void runRemoteMcpAction('resetOauth'); }}>{t('settingsPage.reconnectChatgpt')}</ActionButton>}
                    {remoteMcp.transport === 'local' ? null : <ActionButton type="button" onClick={() => { void openExternalSetupPage('chatgpt_plugins', setRemoteMcpMessage); }}>{t('settingsPage.openChatgptPlugins')}</ActionButton>}
                  </div>
                  {remoteMcp.transport !== 'local' && remoteMcp.oauthConnected ? (
                    <StatusMessage tone="success" className="remote-mcp-auth-banner">
                      <strong>{t('settingsPage.chatgptConnected')}</strong>
                      <span>{remoteMcp.autoStartEnabled ? t('settingsPage.oauthRememberedAuto') : t('settingsPage.oauthRememberedManual')}</span>
                    </StatusMessage>
                  ) : null}
                  <p className="hint">{remoteMcp.transport === 'local' ? t('settingsPage.localFirstTimeHint') : t('settingsPage.remoteFirstTimeHint')}</p>
                  {remoteMcp.transport === 'local' ? null : <StatusMessage tone="neutral">{t('settingsPage.remoteHostBoundaryHint')}</StatusMessage>}
                  {remoteMcp.message === null ? null : <StatusMessage tone={remoteMcp.state === 'error' ? 'warning' : 'neutral'}>{remoteMcp.message}{remoteMcp.ngrokPath === null ? '' : ` · ngrok: ${remoteMcp.ngrokPath}`}</StatusMessage>}
                  {remoteMcpMessage === null ? null : <StatusMessage tone={remoteMcp.state === 'error' || /failed|error|exit|stopped unexpectedly/i.test(remoteMcpMessage) ? 'warning' : 'success'}>{remoteMcpMessage}</StatusMessage>}
                </div>
              </section>

              </details>

              <details
                className={`connection-method-stack ${remoteMcpOnline ? 'is-secondary' : ''}`}
                open={secureMethodOpen}
                onToggle={(event) => setSecureMethodOpen(event.currentTarget.open)}
              >
                <summary className="connection-method-summary">
                  <div className="connection-method-summary-copy">
                    <span className="connection-method-kicker">{remoteMcpOnline ? t('settingsPage.alternativeAdvanced') : t('settingsPage.alternative')}</span>
                    <strong>{t('settingsPage.secureTunnelName')}</strong>
                    <span>{t('settingsPage.secureTunnelSummary')}</span>
                  </div>
                  <div className="connection-method-summary-status">
                    <span className={`connection-method-live-dot ${secureTunnelOnline ? 'is-online' : ''}`} aria-hidden="true" />
                    <span>{secureTunnelOnline ? t('status.online') : guidedTunnelConfigured ? t('status.ready') : t('status.setup')}</span>
                    <span className="active-project-count">{props.dashboard.tunnel.auth?.mode === 'oauth' ? t('status.oauth') : t('status.apiKey')}</span>
                    <span className="connection-method-chevron" aria-hidden="true">⌄</span>
                  </div>
                </summary>

              <section className="panel settings-card settings-card-polished connection-method-panel" aria-label={t('settingsPage.tunnelAuthentication')}>
                <SettingsCardHeading
                  icon="◎"
                  title={t('settingsPage.secureTunnelName')}
                  subtitle={t('settingsPage.secureTunnelSubtitle')}
                  badge={props.dashboard.tunnel.auth?.mode === 'oauth' ? t('status.oauth') : t('status.apiKey')}
                />
                <UserConfigPanel
                  locale={props.locale}
                  hostPlatform={hostPlatform}
                  hostArch={hostArch}
                  permissionProfile={props.dashboard.permissionProfile}
                  stdioPermissionProfile={props.dashboard.stdioPermissionProfile}
                  settings={props.dashboard.settings}
                  section="tunnel"
                  unrestricted={props.dashboard.unrestricted}
                  onUnrestrictedChange={props.onUnrestrictedChange}
                  onSave={props.onUserSettingsChange}
                  onInstallPdfProvider={props.onInstallPdfProvider}
                  embedded
                />
                <div className="setting-grid two-col">
                  <div className="setting-field">
                    <span className="field-label">{t('settingsPage.activeMethod')}</span>
                    <strong>{props.dashboard.tunnel.auth?.mode === 'oauth' ? t('settingsPage.oauthSignInMethod') : t('settingsPage.runtimeApiKeyMethod')}</strong>
                    <p className="hint">{props.dashboard.tunnel.auth?.mode === 'oauth'
                      ? (props.dashboard.tunnel.auth.accountLabel ?? t('settingsPage.signedIn'))
                      : t('settingsPage.legacyStillSupported')}</p>
                  </div>
                  <div className="setting-field">
                    <span className="field-label">{t('settingsPage.oauthProvisioning')}</span>
                    <strong>{props.dashboard.tunnel.oauth?.available ? t('settingsPage.available') : t('settingsPage.unavailable')}</strong>
                    {props.dashboard.tunnel.oauth?.reason === null || props.dashboard.tunnel.oauth?.reason === undefined ? null : <p className="hint">{props.dashboard.tunnel.oauth.reason}</p>}
                  </div>
                </div>
                <div className="inline-actions">
                  {props.dashboard.tunnel.auth?.mode === 'oauth' ? (
                    <>
                      <ActionButton type="button" disabled={oauthBusy || !props.dashboard.tunnel.auth.hasLegacyApiKey} onClick={() => { void rollbackToLegacyAuth(); }}>{t('settingsPage.switchToApiKey')}</ActionButton>
                      <ActionButton type="button" disabled={oauthBusy} onClick={() => { void logoutOAuth(); }}>{t('settingsPage.signOutOauth')}</ActionButton>
                    </>
                  ) : (
                    <ActionButton type="button" className="btn-save-gold" disabled={oauthBusy || props.dashboard.tunnel.oauth?.available !== true} onClick={() => { void beginOAuthLogin(); }}>
                      {oauthBusy ? t('settingsPage.oauthStarting') : t('settingsPage.signInOauth')}
                    </ActionButton>
                  )}
                  {oauthLogin?.state === 'waiting_for_browser' || oauthLogin?.state === 'exchanging' ? <ActionButton type="button" onClick={() => { void cancelOAuthLogin(); }}>{t('settingsPage.cancelSignIn')}</ActionButton> : null}
                </div>
                {oauthLogin === null ? null : <p className="hint" role="status">OAuth: {oauthLogin.state}{oauthLogin.message === null ? '' : ` — ${oauthLogin.message}`}</p>}
              </section>

              {tunnelPresentation.isOAuth ? (
                <section className="panel settings-card settings-card-polished guided-tunnel-launch-card connection-method-followup-card" aria-label={t('settingsPage.oauthConnectionStatus')}>
                  <SettingsCardHeading icon="◎" title={t('settingsPage.oauthConnectionTitle')} subtitle={t('settingsPage.oauthConnectionSubtitle')} badge={guidedTunnelRunning ? t('status.running') : guidedTunnelConfigured ? t('status.ready') : t('status.oauth')} />
                  <p className="hint">{props.dashboard.tunnel.auth?.accountLabel ?? (props.dashboard.tunnel.auth?.authReady ? t('settingsPage.oauthReady') : t('settingsPage.oauthNeedsAction'))}</p>
                  {props.dashboard.tunnel.auth?.message === null || props.dashboard.tunnel.auth?.message === undefined ? null : <p className="hint">{props.dashboard.tunnel.auth.message}</p>}
                  <div className="inline-actions">
                    {!props.dashboard.tunnel.auth?.authReady ? <ActionButton type="button" className="btn-save-gold" disabled={oauthBusy || props.dashboard.tunnel.oauth?.available !== true} onClick={() => { void beginOAuthLogin(); }}>{t('settingsPage.signInOauth')}</ActionButton> : null}
                    <ActionButton type="button" disabled={tunnelControlsLocked || !guidedTunnelConfigured || tunnelAvailability.startDisabled} onClick={() => { void startTunnel(); }}>{props.tunnelClientUpdating === true ? t('settingsPage.tunnelClientUpdating') : t(tunnelPresentation.startKey)}</ActionButton>
                    <ActionButton type="button" disabled={tunnelAvailability.stopDisabled} onClick={() => { void props.onStopTunnel().catch(() => undefined); }}>{t(tunnelPresentation.stopKey)}</ActionButton>
                  </div>
                </section>
              ) : (
                <>
                  <section className="panel settings-card settings-card-polished guided-tunnel-launch-card connection-method-followup-card" aria-label={t('guidedTunnel.openGuide')}>
                    <SettingsCardHeading icon="↗" title={t('guidedTunnel.openGuide')} subtitle={t('guidedTunnel.privacy')} badge={guidedTunnelRunning ? t('status.running') : guidedTunnelConfigured ? t('status.ready') : t('status.setup')} />
                    <p className="hint">{guidedTunnelRunning ? t('guidedTunnel.localComplete') : guidedTunnelConfigured ? t('guidedTunnel.configured') : t('guidedTunnel.dismissedHint')}</p>
                    <div className="inline-actions">
                      <ActionButton type="button" className="btn-save-gold" onClick={() => props.onGuidedTunnelSetupOpenChange(true)}>{t('guidedTunnel.openGuide')}</ActionButton>
                      <ActionButton type="button" onClick={() => { void openExternalSetupPage('openai_tunnels', setTunnelMessage); }}>{t('guidedTunnel.openTunnelSettings')}</ActionButton>
                      <ActionButton type="button" onClick={() => { void openExternalSetupPage('openai_api_keys', setTunnelMessage); }}>{t('guidedTunnel.openApiKeys')}</ActionButton>
                    </div>
                  </section>

                  <GuidedTunnelSetup
                    locale={props.locale}
                    tunnel={props.dashboard.tunnel}
                    open={props.guidedTunnelSetupOpen}
                    onOpenChange={props.onGuidedTunnelSetupOpenChange}
                    onOpenExternal={props.onOpenExternalSetupPage}
                    onSaveApiKey={props.onSaveTunnelApiKey}
                    onConfigureProfile={props.onConfigureTunnelProfile}
                    onStartTunnel={props.onStartTunnel}
                    tunnelClientUpdating={props.tunnelClientUpdating === true}
                    onRefresh={props.onRefresh}
                    onLocalComplete={props.onGuidedTunnelLocalComplete}
                  />
                </>
              )}

              <details className="guided-tunnel-advanced">
                <summary>{tunnelPresentation.isOAuth ? t('settingsPage.advancedApiKeyFallback') : t('guidedTunnel.advanced')}</summary>
                <section className="panel settings-card settings-card-polished" aria-label={t('settings.tunnelTitle')}>
              <SettingsCardHeading icon="↗" title={tunnelPresentation.isOAuth ? t('settingsPage.legacyFallbackTitle') : t('settings.tunnelTitle')} subtitle={tunnelPresentation.isOAuth ? t('settingsPage.legacyFallbackSubtitle') : t('settingsPage.credentialsSubtitle')} badge={tunnelPresentation.isOAuth ? 'LEGACY' : props.dashboard.tunnel.profileExists ? t('settingsPage.ready') : t('settingsPage.setup')} />
              <div className="setting-grid two-col">
                <div className="setting-field">
                  <label className="field-label" htmlFor="tunnel-key">{t('settings.tunnelKey')}</label>
                  <div className="form-row"><div className="password-input-wrapper"><FormInput id="tunnel-key" type={showApiKey ? 'text' : 'password'} placeholder={props.dashboard.tunnel.hasApiKey ? '••••••••••••••••' : 'sk-...'} value={apiKey} onChange={(event) => setApiKey(event.target.value)} autoComplete="off" /><ActionButton type="button" className="toggle-pw-btn" onClick={() => setShowApiKey((value) => !value)}>{showApiKey ? t('common.hide') : t('common.show')}</ActionButton></div><ActionButton type="button" className="btn-save-gold" onClick={() => { void saveTunnelApiKey(); }}>{t('settings.saveKey')}</ActionButton></div>
                  <p className="hint">{props.dashboard.tunnel.hasApiKey ? t('settingsPage.secureStorageProtected') : t('tunnel.needKey')}</p>
                </div>
                <div className="setting-field">
                  <label className="field-label" htmlFor="tunnel-client-path">{t('settingsPage.tunnelClientBundled')}</label>
                  <div className="form-row"><FormInput id="tunnel-client-path" placeholder={t('settingsPage.tunnelClientBundledPlaceholder')} value={clientPath} onChange={(event) => setClientPath(event.target.value)} /><ActionButton type="button" onClick={() => { void browseTunnelClient(); }}>{t('settingsPage.browse')}</ActionButton><ActionButton type="button" className="btn-save-gold" onClick={() => { void saveTunnelClientPath(); }}>{clientPath.trim().length === 0 ? t('settingsPage.useBundled') : t('settingsPage.saveOverride')}</ActionButton></div>
                  <p className="hint">{t('settingsPage.tunnelClientHint')}</p>
                  {props.dashboard.tunnel.clientVersions === undefined ? null : (
                    <TunnelVersionInfo
                      versions={props.dashboard.tunnel.clientVersions}
                      runningVersion={isTunnelRunning(props.dashboard.tunnel) ? props.dashboard.tunnel.persistent?.clientVersion : null}
                      t={t}
                    />
                  )}
                </div>
              </div>
              <div className="tunnel-setup-box">
                <div className="settings-mini-heading"><strong>{t('settingsPage.setupWizard')}</strong><span>{t('settingsPage.setupWizardNoInit')}</span></div>
                <label className="field-label" htmlFor="tunnel-id">{t('settingsPage.openAiTunnelId')}</label>
                <div className="form-row"><FormInput id="tunnel-id" placeholder="tunnel_0123456789abcdef..." value={tunnelId} onChange={(event) => setTunnelId(event.target.value)} /><ActionButton type="button" className="btn-save-gold" disabled={tunnelControlsLocked} onClick={() => { void configureTunnel(); }}>{tunnelBusy ? t('settingsPage.configuring') : t('settingsPage.configureTunnel')}</ActionButton></div>
                <p className="hint">{t('settingsPage.tunnelIdentityHint')}</p>
              </div>
              {savedMessage === null ? null : <div className="toast-success-banner" role="status">✓ {savedMessage}</div>}
              {tunnelMessage === null ? null : <div className="alert-box-warning" role="status">{tunnelMessage}</div>}
              {props.dashboard.tunnel.persistent === null ? null : (
                <div className="tunnel-setup-box persistent-runtime-card">
                  <div className="settings-mini-heading"><strong>{t('settingsPage.persistentTunnelIdentity')}</strong><span>{props.dashboard.tunnel.persistent.runtimeAlias}</span></div>
                  <div className="setting-grid two-col">
                    <div className="setting-field"><span className="field-label">{t('settingsPage.tunnelId')}</span><code className="settings-path-display">{props.dashboard.tunnel.persistent.tunnelIdMasked ?? '—'}</code></div>
                    <div className="setting-field"><span className="field-label">{t('settingsPage.runtimeMode')}</span><strong>{props.dashboard.tunnel.persistent.mode}</strong></div>
                    <div className="setting-field"><span className="field-label">{t('common.status')}</span><strong>{props.dashboard.tunnel.persistent.state}</strong></div>
                    <div className="setting-field"><span className="field-label">{t('settingsPage.reconnectCount')}</span><strong>{props.dashboard.tunnel.persistent.reconnectCount}</strong></div>
                    <div className="setting-field"><span className="field-label">{t('settingsPage.healthReadyPoll')}</span><strong>{formatTunnelTriState(t, props.dashboard.tunnel.persistent.healthy)} / {formatTunnelTriState(t, props.dashboard.tunnel.persistent.ready)} / {formatTunnelTriState(t, props.dashboard.tunnel.persistent.pollHealthy)}</strong></div>
                    <div className="setting-field"><span className="field-label">{t('settingsPage.localMcp')}</span><code className="settings-path-display">{props.dashboard.tunnel.persistent.localMcpUrl ?? '—'}</code></div>
                    <div className="setting-field"><span className="field-label">{t('settingsPage.tunnelAdminUi')}</span><code className="settings-path-display">{props.dashboard.tunnel.persistent.uiUrl ?? '—'}</code></div>
                  </div>
                  <div className={props.dashboard.tunnel.persistent.strictZeroDowntime ? 'toast-success-banner' : 'alert-box-warning'}>
                    {props.dashboard.tunnel.persistent.strictZeroDowntime
                      ? t('settingsPage.zeroDowntimeProven')
                      : t('settingsPage.zeroDowntimeUnproven')}
                  </div>
                  <div className="inline-actions"><ActionButton type="button" className="btn-save-gold" disabled={tunnelControlsLocked || props.tunnelClientUpdating === true} onClick={() => { void reconnectSameTunnel(); }}>{t('settingsPage.reconnectSameTunnel')}</ActionButton><ActionButton type="button" disabled={tunnelAvailability.stopDisabled} onClick={() => { void stopPersistentTunnel(); }}>{t('settingsPage.stopTunnel')}</ActionButton></div>
                  {props.dashboard.tunnel.persistent.capabilityEvidence === null ? null : <p className="hint">{props.dashboard.tunnel.persistent.capabilityEvidence}</p>}
                </div>
              )}
                </section>
              </details>
              </details>
            </>
          ) : null}

          {activeSection === 'backup' ? (
            <>
              <section className="panel settings-card settings-card-polished" aria-label={t('settingsPage.recoveryTitle')}>
                <SettingsCardHeading
                  icon="↶"
                  title={t('settingsPage.recoveryTitle')}
                  subtitle={t('settingsPage.recoverySubtitle')}
                  badge={`${props.dashboard.recovery.trashItems.length + props.dashboard.recovery.checkpoints.length} ITEMS`}
                />
                <div className="setting-field">
                  <span className="field-label">{t('settingsPage.recoveryLocation')}</span>
                  <code className="settings-path-display">{props.dashboard.recovery.trashRoot ?? t('settingsPage.notConfigured')}</code>
                </div>
                <div className="recovery-retention-row">
                  <div>
                    <strong>{t('settingsPage.recoveryCleanup')}</strong>
                    <p className="hint">{t('settingsPage.recoveryCleanupHint')}</p>
                  </div>
                  <FormSelect aria-label={t('settingsPage.recoveryRetention')} disabled={retentionBusy} value={props.dashboard.settings.recoveryRetentionDays} onChange={(event) => { void setRecoveryRetentionDays(Number(event.target.value)); }}>
                    <option value={0}>{t('settingsPage.never')}</option>
                    {[3, 7, 14, 30, 60, 90, 180, 365].map((days) => <option key={days} value={days}>{days} {t('settingsPage.days')}</option>)}
                  </FormSelect>
                </div>
                {props.dashboard.unavailableSources?.includes('recovery') ? (
                  <StatusMessage tone="warning" role="alert">{t('dashboard.unavailable', { sources: t('dashboard.recovery') })}</StatusMessage>
                ) : <>
                <div className="settings-mini-heading"><strong>{t('settingsPage.deletedBackups')}</strong><div className="inline-actions"><span>{props.dashboard.recovery.trashItems.length}</span><ActionButton type="button" disabled={purgeBusyCategory !== null || recoveryBusyId !== null} onClick={() => { void purgeRecoveryData('trash'); }}>{purgeBusyCategory === 'trash' ? t('settingsPage.deleting') : t('settingsPage.deleteAllTrash')}</ActionButton></div></div>
                {props.dashboard.recovery.trashItems.length === 0 ? <EmptyState>{t('settingsPage.recoveryEmpty')}</EmptyState> : (
                  <div className="backup-list settings-backup-list recovery-scroll-list" onScroll={(event) => { if (nearScrollEnd(event)) setTrashVisibleCount((current) => Math.min(props.dashboard.recovery.trashItems.length, current + RECOVERY_PAGE_SIZE)); }}>{props.dashboard.recovery.trashItems.slice(0, trashVisibleCount).map((item) => (
                    <div key={item.recoveryId} className="backup-item">
                      <div><strong>{item.relativePath}</strong><p className="hint">{formatDateTime(item.deletedAt, '—', props.locale)} · {item.kind === 'replacement_backup' ? t('settingsPage.preReplacement') : item.isDirectory ? t('common.folder') : t('common.file')} · {item.payloadAvailable ? t('settingsPage.readyState') : t('settingsPage.payloadMissing')}</p></div>
                      <ActionButton type="button" disabled={!item.payloadAvailable || recoveryBusyId !== null} onClick={() => { void restoreTrashItem(item.workspaceId, item.recoveryId, item.relativePath, item.kind); }}>{recoveryBusyId === item.recoveryId ? t('settingsPage.restoring') : t('settingsPage.restore')}</ActionButton>
                    </div>
                  ))}</div>
                )}
                <div className="settings-mini-heading"><strong>{t('settingsPage.checkpoints')}</strong><div className="inline-actions"><span>{props.dashboard.recovery.checkpoints.length}</span><ActionButton type="button" disabled={purgeBusyCategory !== null || recoveryBusyId !== null} onClick={() => { void purgeRecoveryData('checkpoints'); }}>{purgeBusyCategory === 'checkpoints' ? t('settingsPage.deleting') : t('settingsPage.deleteAllCheckpoints')}</ActionButton></div></div>
                {props.dashboard.recovery.checkpoints.length === 0 ? <EmptyState>{t('settingsPage.noCheckpoints')}</EmptyState> : (
                  <div className="backup-list settings-backup-list recovery-scroll-list" onScroll={(event) => { if (nearScrollEnd(event)) setCheckpointVisibleCount((current) => Math.min(props.dashboard.recovery.checkpoints.length, current + RECOVERY_PAGE_SIZE)); }}>{props.dashboard.recovery.checkpoints.slice(0, checkpointVisibleCount).map((checkpoint) => {
                    const paths = checkpoint.files.map((file) => file.path);
                    return <div key={checkpoint.id} className="backup-item"><div><strong>{formatDateTime(checkpoint.createdAt, '—', props.locale)}</strong><p className="hint">{paths.join(', ')} · {formatBytes(checkpoint.files.reduce((total, file) => total + file.size, 0))}</p></div><ActionButton type="button" disabled={recoveryBusyId !== null} onClick={() => { void restoreCheckpoint(checkpoint.workspaceId, checkpoint.id, paths); }}>{recoveryBusyId === checkpoint.id ? t('settingsPage.restoring') : t('settingsPage.restorePoint')}</ActionButton></div>;
                  })}</div>
                )}
                </>}
                {recoveryError === null ? null : <StatusMessage tone="warning" role="alert" prefix="⚠️ ">{recoveryError}</StatusMessage>}
                {recoveryMessage === null ? null : <StatusMessage tone="success" prefix="✓ ">{recoveryMessage}</StatusMessage>}
              </section>

              <section className="panel settings-card settings-card-polished" aria-label={t('settingsPage.backupRestore')}>
                {props.dashboard.restoreNotice?.hostCompatibility === 'cross_host' ? (
                  <div className="alert-box-warning" role="status">
                    ⚠️ {t('backup.crossHostNotice')} {props.dashboard.restoreNotice.relinkRequired ? t('backup.crossHostRelink') : null} {props.dashboard.restoreNotice.incomplete ? t('backup.crossHostSecret') : null}
                  </div>
                ) : null}
                <SettingsCardHeading icon="▣" title={t('settingsPage.databaseBackup')} subtitle={t('settingsPage.sqliteSnapshots')} action={<div className="inline-actions"><ActionButton type="button" className="btn-save-gold" disabled={backupBusy || purgeBusyCategory !== null} onClick={() => { void createBackupNow(); }}>{backupBusy ? t('settingsPage.working') : t('settingsPage.backupNow')}</ActionButton><ActionButton type="button" disabled={backupBusy || purgeBusyCategory !== null || !!props.dashboard.backupListError} onClick={() => { void purgeRecoveryData('backups'); }}>{purgeBusyCategory === 'backups' ? t('settingsPage.deleting') : t('settingsPage.deleteAllBackups')}</ActionButton></div>} />
                {props.dashboard.backupListError ? <StatusMessage tone="warning" role="alert" prefix="⚠️ ">{props.dashboard.backupListError}</StatusMessage> : props.dashboard.backups.length === 0 ? <EmptyState>{t('settingsPage.noBackups')}</EmptyState> : (
                  <div className="backup-list settings-backup-list recovery-scroll-list" onScroll={(event) => { if (nearScrollEnd(event)) setBackupVisibleCount((current) => Math.min(props.dashboard.backups.length, current + RECOVERY_PAGE_SIZE)); }}>{props.dashboard.backups.slice(0, backupVisibleCount).map((backup) => (
                    <div key={backup.id} className="backup-item"><div><strong>{formatDateTime(backup.createdAt, '—', props.locale)}</strong><p className="hint">{backup.reason} · {formatBytes(backup.sizeBytes)}{backup.hostCompatibility === 'cross_host' ? ` · ${t('backup.crossHostLabel')}` : ''}</p></div><ActionButton type="button" disabled={backupBusy || props.dashboard.tunnel.state === 'running' || props.dashboard.mcp.running} onClick={() => { void scheduleRestore(backup.id); }}>{t('settingsPage.restoreBackup')}</ActionButton></div>
                  ))}</div>
                )}
                {(props.dashboard.tunnel.state === 'running' || props.dashboard.mcp.running) ? <StatusMessage tone="warning" prefix="⚠️ ">{t('settingsPage.stopBeforeRestore')}</StatusMessage> : null}
                {backupError === null ? null : <StatusMessage tone="warning" role="alert" prefix="⚠️ ">{backupError}</StatusMessage>}
                {backupMessage === null ? null : <StatusMessage tone="success" prefix="✓ ">{backupMessage}</StatusMessage>}
              </section>
            </>
          ) : null}
        </div>
      </div>
    </div>
  );
}

function TunnelVersionInfo({ versions, runningVersion, t }: {
  readonly versions: TunnelClientVersions;
  readonly runningVersion?: string | null | undefined;
  readonly t: Translator;
}): ReactElement {
  const source = versions.selection === 'manual'
    ? t('settingsPage.clientSourceManual')
    : versions.selection === 'bundled' ? t('settingsPage.clientSourceBundled') : t('settingsPage.clientSourceAuto');
  return (
    <p className="hint" aria-live="polite">
      {t('settingsPage.clientSelectedVersion', { version: versions.selected ?? t('settingsPage.clientVersionUnavailable') })} · {source}
      {runningVersion ? ` · ${t('settingsPage.clientRunningVersion', { version: runningVersion })}` : ''}
      {versions.latest === null ? '' : ` · ${t('settingsPage.clientLatestVersion', { version: versions.latest })}`}
    </p>
  );
}

function nearScrollEnd(event: UIEvent<HTMLDivElement>): boolean {
  const element = event.currentTarget;
  return element.scrollHeight - element.scrollTop - element.clientHeight <= 320;
}

function profileHint(t: Translator, profile: PermissionProfileName): string {
  if (profile === 'safe') return t('settingsPage.profile.safe');
  if (profile === 'balanced') return t('settingsPage.profile.balanced');
  if (profile === 'full') return t('settingsPage.profile.full');
  return t('settingsPage.profile.custom');
}

function formatTunnelTriState(t: Translator, value: boolean | null): string {
  return value === null ? '—' : value ? t('status.ok') : t('status.fail');
}

function formatBytes(value: number): string {
  if (!Number.isFinite(value) || value < 0) return '0 B';
  if (value < 1024) return value + ' B';
  if (value < 1024 * 1024) return (value / 1024).toFixed(1) + ' KB';
  return (value / (1024 * 1024)).toFixed(1) + ' MB';
}
