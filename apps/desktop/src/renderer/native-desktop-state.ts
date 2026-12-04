import {
  EMPTY_REMOTE_MCP_STATUS,
  EMPTY_TUNNEL_STATUS,
  type DashboardSnapshot,
  type DestructiveDeletePolicy,
  type InstallActivitySnapshot,
  type InstallOperationKind,
  type McpConnectionStatus,
  type PermissionProfileName,
  type TunnelClientVersions,
  type TunnelRunState,
  type TunnelStatus,
  type UiLocale,
  type UserSettings,
  type WorkspaceSummary,
} from '@lnwjud/ipc-contracts';

export type NativeDependency = 'tunnel_client' | 'cloudflare';

type DependencySelection =
  | { readonly mode: 'auto' }
  | { readonly mode: 'manual'; readonly path: string; readonly present: boolean };

type VerifiedDependency = { readonly version: string; readonly path: string };
type DependencyBinding = Extract<DependencySelection, { mode: 'manual' }>
  | { readonly mode: 'auto'; readonly staged: VerifiedDependency };
type DependencyStatus =
  | { readonly state: 'checking' }
  | { readonly state: 'available'; readonly binding: DependencyBinding }
  | { readonly state: 'retryPending'; readonly cached: DependencyBinding | null; readonly code: string };

type NativeTunnelUpdate =
  | { readonly state: 'restartRequired'; readonly approval: string; readonly from: string; readonly to: string }
  | { readonly state: 'rolledBack'; readonly version: string }
  | { readonly state: 'current' | 'restarted' | 'deferred' | 'readyOnNextStart' | 'waitingForExternalTunnel' | 'previouslyFailed'; readonly version: string }
  | { readonly state: 'manual' | 'checkFailed' };

export interface NativeTunnel {
  readonly provider: NativeDependency;
  readonly phase: { readonly state: 'preparing' | 'connecting' | 'connected' | 'restarting' | 'waitingForDownload' | 'stopped' }
    | { readonly state: 'failed'; readonly code: string };
  readonly update?: NativeTunnelUpdate;
  readonly selectedVersion: string | null;
}

export interface NativeDesktopSnapshot {
  readonly version: string;
  readonly platform: 'windows' | 'macos' | 'linux';
  readonly architecture: 'x86_64' | 'aarch64';
  readonly locale: UiLocale;
  readonly selectedWorkspaceId: string | null;
  readonly activeWorkspaces: readonly string[];
  readonly workspaces: readonly WorkspaceSummary[];
  readonly archivedWorkspaces: readonly WorkspaceSummary[];
  readonly userSettings: UserSettings;
  readonly permissionProfile?: PermissionProfileName;
  readonly unrestricted?: boolean;
  readonly allowAiDelete?: boolean;
  readonly destructiveDeletePolicy?: DestructiveDeletePolicy;
  readonly stdioPermissionProfile?: PermissionProfileName;
  readonly stdioStrictRoots?: boolean;
  readonly stdioAllowedRoots?: readonly string[];
  readonly mcpUrl: string | null;
  readonly mcpWorkspaceId?: string | null;
  readonly stdioCommand?: string | null;
  readonly dependencySettings: Readonly<Record<NativeDependency, DependencySelection>>;
  readonly dependencies: Partial<Readonly<Record<NativeDependency, DependencyStatus>>>;
  readonly tunnel: NativeTunnel | null;
  readonly tunnelCredentialPresent?: boolean;
  readonly openaiTunnelId: string | null;
  readonly pendingApprovals?: readonly {
    readonly approvalId: string;
    readonly workspaceId: string;
    readonly actor: string;
    readonly action: string;
    readonly target: string;
  }[];
}

const runStates: Readonly<Record<NativeTunnel['phase']['state'], TunnelRunState>> = {
  preparing: 'starting',
  connecting: 'starting',
  connected: 'running',
  restarting: 'starting',
  waitingForDownload: 'starting',
  stopped: 'stopped',
  failed: 'error',
};

function bindingFor(snapshot: NativeDesktopSnapshot, provider: NativeDependency): DependencyBinding | null {
  const status = snapshot.dependencies[provider];
  return status?.state === 'available' ? status.binding : status?.state === 'retryPending' ? status.cached : null;
}

function versionsFor(snapshot: NativeDesktopSnapshot, provider: NativeDependency, tunnel?: NativeTunnel): TunnelClientVersions {
  const selected = bindingFor(snapshot, provider);
  const checked = snapshot.dependencies[provider];
  const latest = checked?.state === 'available' && selected?.mode === 'auto' ? selected.staged.version : null;
  const update = tunnel?.update;
  const running = update?.state === 'restartRequired' ? update.from
    : update?.state === 'current' || update?.state === 'restarted' || update?.state === 'rolledBack' ? update.version
      : null;
  return {
    selection: snapshot.dependencySettings[provider].mode,
    selected: tunnel?.selectedVersion ?? running ?? (selected?.mode === 'auto' ? selected.staged.version : null),
    latest,
  };
}

export function nativeTunnelStatus(snapshot: NativeDesktopSnapshot): TunnelStatus {
  const provider = 'tunnel_client';
  const tunnel = snapshot.tunnel?.provider === provider ? snapshot.tunnel : null;
  const selection = snapshot.dependencySettings[provider];
  const binding = bindingFor(snapshot, provider);
  const state = tunnel === null ? 'stopped' : runStates[tunnel.phase.state];
  const hasApiKey = snapshot.tunnelCredentialPresent === true;
  return {
    ...EMPTY_TUNNEL_STATUS,
    state,
    hasApiKey,
    authReady: hasApiKey,
    runtimeCredentialAvailable: hasApiKey,
    profileExists: snapshot.openaiTunnelId !== null,
    configuredClientPath: selection.mode === 'manual' ? selection.path : null,
    clientPath: selection.mode === 'manual' ? selection.present ? selection.path : null
      : binding?.mode === 'auto' ? binding.staged.path : null,
    clientVersions: versionsFor(snapshot, provider, tunnel ?? undefined),
    message: tunnel?.phase.state === 'failed' ? tunnel.phase.code : null,
  };
}

export function nativeMcpStatus(snapshot: NativeDesktopSnapshot): McpConnectionStatus {
  return {
    running: snapshot.mcpUrl !== null,
    url: snapshot.mcpUrl,
    workspaceId: snapshot.mcpWorkspaceId ?? (snapshot.mcpUrl === null ? null : snapshot.selectedWorkspaceId),
  };
}

export function nativeDashboard(snapshot: NativeDesktopSnapshot): DashboardSnapshot {
  const selected = snapshot.workspaces.find(({ id }) => id === snapshot.selectedWorkspaceId) ?? null;
  const enabled = new Set(snapshot.activeWorkspaces);
  const mcp = nativeMcpStatus(snapshot);
  const harness = snapshot.userSettings.engineeringHarness;
  return {
    selectedWorkspace: selected,
    activeWorkspaces: snapshot.workspaces.filter(({ id }) => enabled.has(id)),
    gitSummary: { branch: null, changedFiles: 0, stagedFiles: 0, message: '' },
    mcp,
    codex: { installed: false, version: null },
    managedProcessCount: 0,
    auditEventCount: 0,
    recentAuditEvents: [],
    permissionProfile: snapshot.permissionProfile ?? 'safe',
    capabilities: [],
    agentState: mcp.running ? 'idle' : 'stopped',
    mode: 'WORK',
    locale: snapshot.locale,
    unrestricted: snapshot.unrestricted === true,
    allowAiDelete: snapshot.destructiveDeletePolicy?.approvals.delete_file ?? false,
    destructiveDeletePolicy: snapshot.destructiveDeletePolicy ?? {
      protectCriticalFiles: true,
      recoverableDelete: true,
      approvals: {
        delete_file: false, git_rm: false, git_clean: false, git_reset_restore: false,
        shell_rm_unlink: false, shell_rmdir: false, shell_del_erase: false, wsl_rm_unlink: false, wsl_rmdir: false,
      },
    },
    stdioPermissionProfile: snapshot.stdioPermissionProfile ?? 'safe',
    stdioStrictRoots: snapshot.stdioStrictRoots ?? true,
    stdioAllowedRoots: snapshot.stdioAllowedRoots ?? [],
    backups: [],
    recovery: { trashRoot: null, trashItems: [], checkpoints: [] },
    connectionModes: { httpUrl: mcp.url, stdioCommand: snapshot.stdioCommand ?? '' },
    workLog: [],
    inFlight: [],
    tunnel: nativeTunnelStatus(snapshot),
    remoteMcp: { ...EMPTY_REMOTE_MCP_STATUS, cloudflaredVersions: versionsFor(snapshot, 'cloudflare') },
    settings: snapshot.userSettings,
    engineeringHarnessStatus: {
      workspaceId: selected?.id ?? null,
      enabled: harness?.enabled === true,
      source: harness === undefined ? 'unavailable' : 'global',
      profile: harness?.profile ?? 'senior',
      policyDigest: null,
      reasons: [],
      diagnostic: snapshot.userSettings.engineeringHarnessDiagnostic ?? null,
      task: null,
    },
    hostPlatform: snapshot.platform === 'windows' ? 'win32' : snapshot.platform === 'macos' ? 'darwin' : 'linux',
    hostArch: snapshot.architecture === 'aarch64' ? 'arm64' : 'x64',
    appVersion: snapshot.version,
  };
}

const providerLabels: ReadonlyArray<readonly [NativeDependency, InstallOperationKind]> = [
  ['tunnel_client', 'tunnel-client'],
  ['cloudflare', 'cloudflared'],
];

export function nativeInstallActivity(snapshot: NativeDesktopSnapshot, observedAt: string): InstallActivitySnapshot {
  return {
    operations: providerLabels.flatMap(([provider, kind]) => snapshot.dependencies[provider]?.state === 'checking'
      && snapshot.dependencySettings[provider].mode === 'auto'
      ? [{ kind, phase: 'preparing', progressPercent: null, message: null, startedAt: observedAt, updatedAt: observedAt }]
      : []),
  };
}
