import type { MessageKey } from '../../i18n/messages.js';
import nativeRelease from './v6.0.0.json' with { type: 'json' };
import patchRelease from './v6.0.1.json' with { type: 'json' };
import patch602Release from './v6.0.2.json' with { type: 'json' };
import patch603Release from './v6.0.3.json' with { type: 'json' };
import patch604Release from './v6.0.4.json' with { type: 'json' };
import patch605Release from './v6.0.5.json' with { type: 'json' };
import patch606Release from './v6.0.6.json' with { type: 'json' };
import patch607Release from './v6.0.7.json' with { type: 'json' };
import patch6010Release from './v6.0.10.json' with { type: 'json' };
import patch609Release from './v6.0.9.json' with { type: 'json' };
import patch608Release from './v6.0.8.json' with { type: 'json' };

export interface ReleaseNoteItem {
  readonly id: string;
  readonly titleKey: MessageKey;
  readonly descriptionKey: MessageKey;
  readonly badge?: 'new' | 'improved' | 'fixed';
  readonly tags?: readonly string[];
}

export interface ReleaseNoteCategory {
  readonly id: 'office' | 'safety' | 'experience';
  readonly titleKey: MessageKey;
  readonly items: readonly ReleaseNoteItem[];
}

export interface ReleaseNote {
  readonly version: string;
  readonly categories: readonly ReleaseNoteCategory[];
}

const nativeCategories: readonly ReleaseNoteCategory[] = [
  {
    id: 'experience',
    titleKey: 'whatsNew.category.experience',
    items: [
      { id: 'windows-desktop', titleKey: 'whatsNew.600.runtime.title', descriptionKey: 'whatsNew.600.runtime.description', badge: 'improved' },
      { id: 'removed-extensions', titleKey: 'whatsNew.600.extensions.title', descriptionKey: 'whatsNew.600.extensions.description', badge: 'improved' },
    ],
  },
  {
    id: 'safety',
    titleKey: 'whatsNew.category.safety',
    items: [
      { id: 'native-tunnel-updates', titleKey: 'whatsNew.600.tunnel.title', descriptionKey: 'whatsNew.600.tunnel.description', badge: 'improved' },
      { id: 'windows-upgrade', titleKey: 'whatsNew.600.windowsUpgrade.title', descriptionKey: 'whatsNew.600.windowsUpgrade.description', badge: 'fixed' },
      { id: 'durable-goals', titleKey: 'whatsNew.600.durableGoals.title', descriptionKey: 'whatsNew.600.durableGoals.description', badge: 'improved' },
    ],
  },
];

const patch604Categories: readonly ReleaseNoteCategory[] = [
  {
    id: 'safety',
    titleKey: 'whatsNew.category.safety',
    items: [
      { id: 'staged-update-activation', titleKey: 'whatsNew.604.stagedUpdateActivation.title', descriptionKey: 'whatsNew.604.stagedUpdateActivation.description', badge: 'fixed' },
      { id: 'profile-copy-dependencies', titleKey: 'whatsNew.604.profileCopyAndDependencies.title', descriptionKey: 'whatsNew.604.profileCopyAndDependencies.description', badge: 'fixed' },
      { id: 'single-instance-ipc', titleKey: 'whatsNew.604.singleInstanceIpc.title', descriptionKey: 'whatsNew.604.singleInstanceIpc.description', badge: 'fixed' },
      { id: 'tunnel-remote-mcp', titleKey: 'whatsNew.604.tunnelAndRemoteMcp.title', descriptionKey: 'whatsNew.604.tunnelAndRemoteMcp.description', badge: 'fixed' },
      { id: 'windows-installer-startup', titleKey: 'whatsNew.604.windowsInstallerAndStartup.title', descriptionKey: 'whatsNew.604.windowsInstallerAndStartup.description', badge: 'fixed' },
    ],
  },
  {
    id: 'experience',
    titleKey: 'whatsNew.category.experience',
    items: [
      { id: 'desktop-refresh-logs', titleKey: 'whatsNew.604.desktopExperience.title', descriptionKey: 'whatsNew.604.desktopExperience.description', badge: 'improved' },
    ],
  },
];

const patch603Categories: readonly ReleaseNoteCategory[] = [
  {
    id: 'safety',
    titleKey: 'whatsNew.category.safety',
    items: [
      { id: 'single-instance-activation', titleKey: 'whatsNew.603.singleInstanceActivation.title', descriptionKey: 'whatsNew.603.singleInstanceActivation.description', badge: 'fixed' },
      { id: 'startup-profile-resilience', titleKey: 'whatsNew.603.startupProfileResilience.title', descriptionKey: 'whatsNew.603.startupProfileResilience.description', badge: 'fixed' },
    ],
  },
  {
    id: 'experience',
    titleKey: 'whatsNew.category.experience',
    items: [
      { id: 'boot-recovery-experience', titleKey: 'whatsNew.603.bootRecoveryExperience.title', descriptionKey: 'whatsNew.603.bootRecoveryExperience.description', badge: 'improved' },
    ],
  },
];

const patch602Categories: readonly ReleaseNoteCategory[] = [
  {
    id: 'experience',
    titleKey: 'whatsNew.category.experience',
    items: [
      { id: 'portable-profile-migration', titleKey: 'whatsNew.602.portableMigration.title', descriptionKey: 'whatsNew.602.portableMigration.description', badge: 'new' },
      { id: 'cross-os-releases', titleKey: 'whatsNew.602.crossOsReleases.title', descriptionKey: 'whatsNew.602.crossOsReleases.description', badge: 'improved' },
    ],
  },
  {
    id: 'safety',
    titleKey: 'whatsNew.category.safety',
    items: [
      { id: 'updater-and-setup-fixes', titleKey: 'whatsNew.602.updaterFixes.title', descriptionKey: 'whatsNew.602.updaterFixes.description', badge: 'fixed' },
    ],
  },
];

const RELEASE_NOTES: readonly ReleaseNote[] = [
  { version: patch6010Release.version, categories: [
    { id: 'safety', titleKey: 'whatsNew.category.safety', items: [
      { id: 'native-mcp-schemas-6010', titleKey: 'whatsNew.6010.mcpSchemas.title', descriptionKey: 'whatsNew.6010.mcpSchemas.description', badge: 'fixed' },
      { id: 'native-browser-inspect-6010', titleKey: 'whatsNew.6010.browserInspect.title', descriptionKey: 'whatsNew.6010.browserInspect.description', badge: 'fixed' },
    ] },
    { id: 'experience', titleKey: 'whatsNew.category.experience', items: [
      { id: 'native-live-catalog-6010', titleKey: 'whatsNew.6010.liveCatalog.title', descriptionKey: 'whatsNew.6010.liveCatalog.description', badge: 'improved' },
    ] },
  ] },
  { version: patch609Release.version, categories: [
    { id: 'experience', titleKey: 'whatsNew.category.experience', items: [
      { id: 'native-workflows-609', titleKey: 'whatsNew.609.workflows.title', descriptionKey: 'whatsNew.609.workflows.description', badge: 'new' },
      { id: 'native-git-609', titleKey: 'whatsNew.609.git.title', descriptionKey: 'whatsNew.609.git.description', badge: 'new' },
      { id: 'native-doctor-609', titleKey: 'whatsNew.609.doctor.title', descriptionKey: 'whatsNew.609.doctor.description', badge: 'improved' },
      { id: 'native-logs-609', titleKey: 'whatsNew.609.logs.title', descriptionKey: 'whatsNew.609.logs.description', badge: 'improved' },
      { id: 'native-status-609', titleKey: 'whatsNew.609.status.title', descriptionKey: 'whatsNew.609.status.description', badge: 'fixed' },
    ] },
    { id: 'safety', titleKey: 'whatsNew.category.safety', items: [
      { id: 'native-projects-609', titleKey: 'whatsNew.609.projects.title', descriptionKey: 'whatsNew.609.projects.description', badge: 'fixed' },
      { id: 'native-recovery-609', titleKey: 'whatsNew.609.recovery.title', descriptionKey: 'whatsNew.609.recovery.description', badge: 'fixed' },
      { id: 'native-runtime-609', titleKey: 'whatsNew.609.runtime.title', descriptionKey: 'whatsNew.609.runtime.description', badge: 'fixed' },
    ] },
    { id: 'office', titleKey: 'whatsNew.category.office', items: [
      { id: 'native-office-609', titleKey: 'whatsNew.609.office.title', descriptionKey: 'whatsNew.609.office.description', badge: 'new' },
    ] },
  ] },
  { version: patch608Release.version, categories: [
    { id: 'experience', titleKey: 'whatsNew.category.experience', items: [
      { id: 'native-live-processes', titleKey: 'whatsNew.608.liveProcesses.title', descriptionKey: 'whatsNew.608.liveProcesses.description', badge: 'new' },
      { id: 'native-project-tools', titleKey: 'whatsNew.608.projectTools.title', descriptionKey: 'whatsNew.608.projectTools.description', badge: 'fixed' },
      { id: 'native-desktop-tools', titleKey: 'whatsNew.608.desktopTools.title', descriptionKey: 'whatsNew.608.desktopTools.description', badge: 'improved' },
      { id: 'native-tool-preview', titleKey: 'whatsNew.608.preview.title', descriptionKey: 'whatsNew.608.preview.description', badge: 'new' },
    ] },
    { id: 'safety', titleKey: 'whatsNew.category.safety', items: [
      { id: 'native-dependency-security', titleKey: 'whatsNew.608.dependencySecurity.title', descriptionKey: 'whatsNew.608.dependencySecurity.description', badge: 'fixed' },
      { id: 'native-mcp-contract', titleKey: 'whatsNew.608.mcpContract.title', descriptionKey: 'whatsNew.608.mcpContract.description', badge: 'fixed' },
    ] },
  ] },
  { version: patch607Release.version, categories: [
    { id: 'experience', titleKey: 'whatsNew.category.experience', items: [
      { id: 'workspace-writer-removal', titleKey: 'whatsNew.607.writerRemoval.title', descriptionKey: 'whatsNew.607.writerRemoval.description', badge: 'improved' },
      { id: 'setup-finish-launch', titleKey: 'whatsNew.607.setupLaunch.title', descriptionKey: 'whatsNew.607.setupLaunch.description', badge: 'fixed' },
      { id: 'remote-mcp-403', titleKey: 'whatsNew.607.remoteMcp403.title', descriptionKey: 'whatsNew.607.remoteMcp403.description', badge: 'fixed' },
    ] },
  ] },
  { version: patch606Release.version, categories: [
    { id: 'experience', titleKey: 'whatsNew.category.experience', items: [
      { id: 'startup-backup-warning', titleKey: 'whatsNew.606.startup.title', descriptionKey: 'whatsNew.606.startup.description', badge: 'fixed' },
      { id: 'windows-scope-shortcuts', titleKey: 'whatsNew.606.installer.title', descriptionKey: 'whatsNew.606.installer.description', badge: 'improved' },
    ] },
    { id: 'safety', titleKey: 'whatsNew.category.safety', items: [
      { id: 'profile-pointer-recovery', titleKey: 'whatsNew.606.profiles.title', descriptionKey: 'whatsNew.606.profiles.description', badge: 'fixed' },
    ] },
  ] },
  { version: patch605Release.version, categories: [
    { id: 'experience', titleKey: 'whatsNew.category.experience', items: [
      { id: 'git-status-junctions', titleKey: 'whatsNew.605.gitStatus.title', descriptionKey: 'whatsNew.605.gitStatus.description', badge: 'fixed' },
      { id: 'startup-error-diagnostics', titleKey: 'whatsNew.605.startupDiagnostics.title', descriptionKey: 'whatsNew.605.startupDiagnostics.description', badge: 'improved' },
    ] },
  ] },
  { version: patch604Release.version, categories: patch604Categories },
  { version: patch603Release.version, categories: patch603Categories },
  { version: patch602Release.version, categories: patch602Categories },
  { version: patchRelease.version, categories: nativeCategories },
  { version: nativeRelease.version, categories: nativeCategories },
  {
    version: '5.9.7',
    categories: [
      {
        id: 'safety',
        titleKey: 'whatsNew.category.safety',
        items: [
          { id: 'windows-writer-registration', titleKey: 'whatsNew.597.writerRegistration.title', descriptionKey: 'whatsNew.597.writerRegistration.description', badge: 'fixed' },
        ],
      },
    ],
  },
  {
    version: '5.9.6',
    categories: [
      {
        id: 'safety',
        titleKey: 'whatsNew.category.safety',
        items: [
          { id: 'writer-recovery', titleKey: 'whatsNew.596.writerRecovery.title', descriptionKey: 'whatsNew.596.writerRecovery.description', badge: 'fixed' },
          { id: 'worktree-handoff', titleKey: 'whatsNew.596.worktreeHandoff.title', descriptionKey: 'whatsNew.596.worktreeHandoff.description', badge: 'improved' },
        ],
      },
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          { id: 'platform-updates', titleKey: 'whatsNew.596.platformUpdates.title', descriptionKey: 'whatsNew.596.platformUpdates.description', badge: 'new' },
        ],
      },
    ],
  },
  {
    version: '5.9.5',
    categories: [
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          { id: 'update-install-wait', titleKey: 'whatsNew.595.updateInstallWait.title', descriptionKey: 'whatsNew.595.updateInstallWait.description', badge: 'fixed', tags: ['updates', 'install wait', 'shared activity'] },
        ],
      },
    ],
  },
  {
    version: '5.9.4',
    categories: [
      {
        id: 'safety',
        titleKey: 'whatsNew.category.safety',
        items: [
          { id: 'post-reboot-writer-recovery', titleKey: 'whatsNew.594.postRebootWriterRecovery.title', descriptionKey: 'whatsNew.594.postRebootWriterRecovery.description', badge: 'fixed', tags: ['writer reservations', 'Windows restart', 'recovery'] },
        ],
      },
    ],
  },
  {
    version: '5.9.3',
    categories: [
      {
        id: 'safety',
        titleKey: 'whatsNew.category.safety',
        items: [
          { id: 'launcher-slot-fallback', titleKey: 'whatsNew.593.launcherFallback.title', descriptionKey: 'whatsNew.593.launcherFallback.description', badge: 'fixed', tags: ['launcher', 'startup', 'hash verified'] },
        ],
      },
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          { id: 'one-click-update', titleKey: 'whatsNew.593.oneClick.title', descriptionKey: 'whatsNew.593.oneClick.description', badge: 'improved', tags: ['updates', 'one confirmation'] },
        ],
      },
    ],
  },
  {
    version: '5.9.2',
    categories: [
      {
        id: 'safety',
        titleKey: 'whatsNew.category.safety',
        items: [
          { id: 'updater-install-scope', titleKey: 'whatsNew.592.updateScope.title', descriptionKey: 'whatsNew.592.updateScope.description', badge: 'improved', tags: ['Updates', 'release scope', 'macOS held'] },
          { id: 'updater-status-truthful', titleKey: 'whatsNew.592.updateStatus.title', descriptionKey: 'whatsNew.592.updateStatus.description', badge: 'fixed', tags: ['Updates', 'status', 'SHA-256'] },
        ],
      },
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          { id: 'in-app-update-install', titleKey: 'whatsNew.592.updateInstall.title', descriptionKey: 'whatsNew.592.updateInstall.description', badge: 'new', tags: ['Updates', 'version badge', 'confirmation'] },
        ],
      },
    ],
  },
  {
    version: '5.9.1',
    categories: [
      {
        id: 'safety',
        titleKey: 'whatsNew.category.safety',
        items: [
          { id: 'writer-lease-idle-recovery', titleKey: 'whatsNew.591.lease.title', descriptionKey: 'whatsNew.591.lease.description', badge: 'fixed', tags: ['writer lease', 'same-client', 'fencing'] },
          { id: 'recovered-goal-successor-lease', titleKey: 'whatsNew.591.goalRecovery.title', descriptionKey: 'whatsNew.591.goalRecovery.description', badge: 'fixed', tags: ['Goal', 'recovery', 'continuation'] },
          { id: 'signed-update-acceptance-pending', titleKey: 'whatsNew.591.updater.title', descriptionKey: 'whatsNew.591.updater.description', badge: 'improved', tags: ['Windows', 'updater', 'signed acceptance'] },
        ],
      },
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          { id: 'settings-operator-update-test', titleKey: 'whatsNew.591.operator.title', descriptionKey: 'whatsNew.591.operator.description', badge: 'improved', tags: ['Settings', 'Titlebar', 'Updates', 'native'] },
          { id: 'mcp-denial-diagnostics', titleKey: 'whatsNew.591.diagnostics.title', descriptionKey: 'whatsNew.591.diagnostics.description', badge: 'improved', tags: ['MCP', 'logs', 'diagnostics'] },
          { id: 'authenticated-goal-events', titleKey: 'whatsNew.591.goalEvents.title', descriptionKey: 'whatsNew.591.goalEvents.description', badge: 'new', tags: ['Goal', 'companion', 'workspace consent'] },
        ],
      },
    ],
  },
  {
    version: '5.9.0',
    categories: [
      {
        id: 'safety',
        titleKey: 'whatsNew.category.safety',
        items: [
          { id: 'managed-task-lifetime-proof', titleKey: 'whatsNew.590.tasks.title', descriptionKey: 'whatsNew.590.tasks.description', badge: 'improved', tags: ['Windows', 'Restricted', 'native containment', 'writer admission'] },
          { id: 'writer-lease-orphan-recovery', titleKey: 'whatsNew.590.recovery.title', descriptionKey: 'whatsNew.590.recovery.description', badge: 'fixed', tags: ['Goal', 'writer lease', 'fencing', 'continuation'] },
          { id: 'native-service-pipe-access', titleKey: 'whatsNew.590.pipeAccess.title', descriptionKey: 'whatsNew.590.pipeAccess.description', badge: 'fixed', tags: ['Windows', 'native service', 'IPC'] },
          { id: 'repository-import-publication', titleKey: 'whatsNew.590.import.title', descriptionKey: 'whatsNew.590.import.description', badge: 'improved', tags: ['Git import', 'publication identity', 'recovery'] },
          { id: 'update-recovery-and-availability', titleKey: 'whatsNew.590.updater.title', descriptionKey: 'whatsNew.590.updater.description', badge: 'improved', tags: ['Updates', 'handoff recovery', 'acceptance gate'] },
          { id: 'manual-update-in-settings', titleKey: 'whatsNew.590.manualUpdates.title', descriptionKey: 'whatsNew.590.manualUpdates.description', badge: 'new', tags: ['Settings', 'manual update', 'Windows', 'Linux'] },
          { id: 'file-publication-limits', titleKey: 'whatsNew.590.publication.title', descriptionKey: 'whatsNew.590.publication.description', badge: 'improved', tags: ['write_file', 'documentation', 'durability'] },
        ],
      },
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          { id: 'engineering-gate-applicability', titleKey: 'whatsNew.590.engineering.title', descriptionKey: 'whatsNew.590.engineering.description', badge: 'improved', tags: ['Engineering Harness', 'applicability', 'evidence', 'readiness'] },
          { id: 'wsl-workspace-paths', titleKey: 'whatsNew.590.wsl.title', descriptionKey: 'whatsNew.590.wsl.description', badge: 'fixed', tags: ['WSL', 'workspace', 'UNC'] },
          { id: 'managed-writer-capacity', titleKey: 'whatsNew.590.capacity.title', descriptionKey: 'whatsNew.590.capacity.description', badge: 'fixed', tags: ['macOS', 'Linux', 'reservations', 'recovery', 'diagnostics'] },
          { id: 'native-tooling-intent', titleKey: 'whatsNew.590.nativeTools.title', descriptionKey: 'whatsNew.590.nativeTools.description', badge: 'fixed', tags: ['Engineering Harness', 'platform intent'] },
          { id: 'dashboard-unresolved-startup', titleKey: 'whatsNew.590.startup.title', descriptionKey: 'whatsNew.590.startup.description', badge: 'fixed', tags: ['Dashboard', 'startup', 'IPC'] },
          { id: 'tunnel-stop-history', titleKey: 'whatsNew.590.tunnelStop.title', descriptionKey: 'whatsNew.590.tunnelStop.description', badge: 'fixed', tags: ['Tunnel', 'Stop', 'history'] },
          { id: 'tunnel-stale-alias-recovery', titleKey: 'whatsNew.590.staleAlias.title', descriptionKey: 'whatsNew.590.staleAlias.description', badge: 'fixed', tags: ['Windows', 'Tunnel', 'Stop', 'Reset', 'ownership'] },
          { id: 'ponytail-stable-skills', titleKey: 'whatsNew.590.ponytail.title', descriptionKey: 'whatsNew.590.ponytail.description', badge: 'improved', tags: ['Ponytail', 'v5.3.2', 'six skills', 'GitHub'] },
        ],
      },
    ],
  },
  {
    version: '5.8.7',
    categories: [
      {
        id: 'safety',
        titleKey: 'whatsNew.category.safety',
        items: [
          { id: 'safe-git-import', titleKey: 'whatsNew.587.import.title', descriptionKey: 'whatsNew.587.import.description', badge: 'new', tags: ['Git', 'HTTPS', 'NTFS', 'exact SHA'] },
          { id: 'workspace-writer-safety', titleKey: 'whatsNew.587.writers.title', descriptionKey: 'whatsNew.587.writers.description', badge: 'improved', tags: ['write safety', 'lease', 'preflight'] },
        ],
      },
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          { id: 'mcp-connector-identity', titleKey: 'whatsNew.587.connector.title', descriptionKey: 'whatsNew.587.connector.description', badge: 'fixed', tags: ['MCP', 'host approval', 'connector'] },
          { id: 'scheduled-continuation-truth', titleKey: 'whatsNew.587.scheduled.title', descriptionKey: 'whatsNew.587.scheduled.description', badge: 'improved', tags: ['Scheduled Tasks', 'Goal', 'watcher'] },
          { id: 'direct-mcp-passthrough', titleKey: 'whatsNew.587.mcpDirect.title', descriptionKey: 'whatsNew.587.mcpDirect.description', badge: 'fixed', tags: ['MCP', 'Playwright', 'Context7', 'structured output'] },
          { id: 'tunnel-reset-alias', titleKey: 'whatsNew.587.tunnelReset.title', descriptionKey: 'whatsNew.587.tunnelReset.description', badge: 'fixed', tags: ['Tunnel', 'Reset All Settings', 'runtime alias', 'ownership'] },
        ],
      },
    ],
  },
  {
    version: '5.8.6',
    categories: [
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          { id: 'engineering-checkpoint-schema-compatibility', titleKey: 'whatsNew.586.schema.title', descriptionKey: 'whatsNew.586.schema.description', badge: 'improved', tags: ['MCP', 'checkpoint_goal_engineering', 'Engineering Gates', 'schema compatibility'] },
        ],
      },
    ],
  },
  {
    version: '5.8.5',
    categories: [
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          { id: 'engineering-audit-routing', titleKey: 'whatsNew.585.audit.title', descriptionKey: 'whatsNew.585.audit.description', badge: 'fixed', tags: ['Engineering Harness', 'audit', 'delivery scope'] },
          { id: 'mcp-live-tool-availability', titleKey: 'whatsNew.585.inventory.title', descriptionKey: 'whatsNew.585.inventory.description', badge: 'fixed', tags: ['MCP', 'HTTP', 'tools/list', 'availability'] },
          { id: 'mcp-checkpoint-schema-evidence', titleKey: 'whatsNew.585.schema.title', descriptionKey: 'whatsNew.585.schema.description', badge: 'improved', tags: ['MCP', 'checkpoint_goal', 'schema digest'] },
        ],
      },
      {
        id: 'safety',
        titleKey: 'whatsNew.category.safety',
        items: [
          { id: 'engineering-goal-reconciliation', titleKey: 'whatsNew.585.goal.title', descriptionKey: 'whatsNew.585.goal.description', badge: 'fixed', tags: ['Engineering Harness', 'Durable Goal', 'lease', 'evidence'] },
        ],
      },
    ],
  },
  {
    version: '5.8.4',
    categories: [
      {
        id: 'safety',
        titleKey: 'whatsNew.category.safety',
        items: [
          { id: 'durable-shell-ownership', titleKey: 'whatsNew.584.shell.title', descriptionKey: 'whatsNew.584.shell.description', badge: 'fixed', tags: ['Shell', 'HTTP', 'task result', 'ownership'] },
          { id: 'checked-workflows', titleKey: 'whatsNew.584.workflow.title', descriptionKey: 'whatsNew.584.workflow.description', badge: 'improved', tags: ['Workflows', 'Goal lease', 'permission', 'recovery'] },
        ],
      },
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          { id: 'agent-swarm-stdin', titleKey: 'whatsNew.584.swarm.title', descriptionKey: 'whatsNew.584.swarm.description', badge: 'fixed', tags: ['Agent Swarm', 'Codex', 'stdin', 'results'] },
          { id: 'tool-provider-readiness', titleKey: 'whatsNew.584.tools.title', descriptionKey: 'whatsNew.584.tools.description', badge: 'improved', tags: ['Tools', 'Doctor', 'providers', 'availability'] },
        ],
      },
    ],
  },
  {
    version: '5.8.3',
    categories: [{
      id: 'experience',
      titleKey: 'whatsNew.category.experience',
      items: [
        { id: 'doctor-tables-copy', titleKey: 'whatsNew.583.tables.title', descriptionKey: 'whatsNew.583.tables.description', badge: 'improved', tags: ['Doctor', 'MCP history', 'Results', 'copy JSON'] },
        { id: 'doctor-resources-visibility', titleKey: 'whatsNew.583.resources.title', descriptionKey: 'whatsNew.583.resources.description', badge: 'fixed', tags: ['Resources', 'Task', 'ownership', 'cancel'] },
        { id: 'workflow-guided-choices', titleKey: 'whatsNew.583.workflow.title', descriptionKey: 'whatsNew.583.workflow.description', badge: 'improved', tags: ['Workflows', 'Excel', 'CSV', 'choices', 'mapping'] },
        { id: 'ponytail-goal-context', titleKey: 'whatsNew.583.ponytail.title', descriptionKey: 'whatsNew.583.ponytail.description', badge: 'fixed', tags: ['Ponytail', 'Goal', 'skill_load', 'goalLease'] },
      ],
    }],
  },
  {
    version: '5.8.2',
    categories: [{
      id: 'safety',
      titleKey: 'whatsNew.category.safety',
      items: [
        { id: 'macos-signed-update-safety', titleKey: 'whatsNew.582.macos.title', descriptionKey: 'whatsNew.582.macos.description', badge: 'fixed', tags: ['macOS', 'Squirrel.Mac', 'Developer ID', 'manual migration'] },
        { id: 'linux-appimage-recovery', titleKey: 'whatsNew.582.linux.title', descriptionKey: 'whatsNew.582.linux.description', badge: 'fixed', tags: ['Linux', 'AppImage', 'rollback', 'IPC'] },
      ],
    }],
  },
  {
    version: '5.8.1',
    categories: [{
      id: 'experience',
      titleKey: 'whatsNew.category.experience',
      items: [
        { id: 'dropdown-overlay', titleKey: 'whatsNew.581.dropdown.title', descriptionKey: 'whatsNew.581.dropdown.description', badge: 'fixed', tags: ['dropdown', 'Work Log', 'overlay', 'scroll'] },
        { id: 'tunnel-filter', titleKey: 'whatsNew.581.tunnelFilter.title', descriptionKey: 'whatsNew.581.tunnelFilter.description', badge: 'fixed', tags: ['Live Logs', 'Tunnel', 'workspace', 'session'] },
      ],
    }],
  },
  {
    version: '5.8.0',
    categories: [
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          { id: 'git-expanded', titleKey: 'whatsNew.580.git.title', descriptionKey: 'whatsNew.580.git.description', badge: 'improved', tags: ['Git', 'untracked files', 'search', 'binary'] },
          { id: 'ui-controls', titleKey: 'whatsNew.580.ui.title', descriptionKey: 'whatsNew.580.ui.description', badge: 'fixed', tags: ['Prompt', 'Doctor', 'Tools', 'dropdown', 'validation', 'Git tree'] },
          { id: 'workflow-templates', titleKey: 'whatsNew.580.workflows.title', descriptionKey: 'whatsNew.580.workflows.description', badge: 'new', tags: ['workflows', 'Thai', 'English', 'AI handoff'] },
          { id: 'dialog-close', titleKey: 'whatsNew.580.dialog.title', descriptionKey: 'whatsNew.580.dialog.description', badge: 'fixed', tags: ['What’s New', 'Tool Detail', 'Tunnel guide', 'modal', 'close'] },
          { id: 'worklog-filters', titleKey: 'whatsNew.580.worklog.title', descriptionKey: 'whatsNew.580.worklog.description', badge: 'improved', tags: ['Work Log', 'Live Logs', 'workspace', 'filter'] },
        ],
      },
      {
        id: 'office',
        titleKey: 'whatsNew.category.office',
        items: [
          { id: 'file-audit', titleKey: 'whatsNew.580.office.title', descriptionKey: 'whatsNew.580.office.description', badge: 'new', tags: ['CSV', 'XLSX', 'audit', 'report preview'] },
        ],
      },
      {
        id: 'safety',
        titleKey: 'whatsNew.category.safety',
        items: [
          { id: 'observability', titleKey: 'whatsNew.580.observability.title', descriptionKey: 'whatsNew.580.observability.description', badge: 'improved', tags: ['MCP', 'Goal', 'resource', 'audit'] },
          { id: 'history', titleKey: 'whatsNew.580.history.title', descriptionKey: 'whatsNew.580.history.description', badge: 'new', tags: ['MCP', 'history', 'latency', 'Goal filters'] },
          { id: 'results', titleKey: 'whatsNew.580.results.title', descriptionKey: 'whatsNew.580.results.description', badge: 'new', tags: ['Goal', 'checkpoints', 'artifacts', 'permissions'] },
          { id: 'resources', titleKey: 'whatsNew.580.resources.title', descriptionKey: 'whatsNew.580.resources.description', badge: 'improved', tags: ['Windows', 'PID', 'CPU', 'memory', 'Context Economy'] },
          { id: 'tunnel-reconnect', titleKey: 'whatsNew.580.tunnel.title', descriptionKey: 'whatsNew.580.tunnel.description', badge: 'fixed', tags: ['Secure MCP Tunnel', 'readiness', 'reconnect', 'backoff'] },
          { id: 'runtime-dependencies', titleKey: 'whatsNew.580.dependencies.title', descriptionKey: 'whatsNew.580.dependencies.description', badge: 'improved', tags: ['tunnel-client 0.0.16', 'dependabot', 'CI', 'PR'] },
          { id: 'release-evidence', titleKey: 'whatsNew.580.release.title', descriptionKey: 'whatsNew.580.release.description', badge: 'improved', tags: ['release', 'SHA256', 'provenance', 'tests'] },
        ],
      },
    ],
  },

  {
    version: '5.7.4',
    categories: [
      {
        id: 'safety',
        titleKey: 'whatsNew.category.safety',
        items: [
          {
            id: 'scrollable-high-risk-approval',
            titleKey: 'whatsNew.574.mutationApproval.title',
            descriptionKey: 'whatsNew.574.mutationApproval.description',
            badge: 'fixed',
            tags: ['mutation approval', 'scrollable', 'Windows', 'macOS', 'Linux'],
          },
        ],
      },
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          {
            id: 'bounded-native-alert-text',
            titleKey: 'whatsNew.574.nativeDialogs.title',
            descriptionKey: 'whatsNew.574.nativeDialogs.description',
            badge: 'improved',
            tags: ['native dialogs', 'long errors', 'screen fit'],
          },
        ],
      },
    ],
  },
  {
    version: '5.7.3',
    categories: [
      {
        id: 'safety',
        titleKey: 'whatsNew.category.safety',
        items: [
          {
            id: 'engineering-evidence-and-windows-signing',
            titleKey: 'whatsNew.573.engineeringEvidence.title',
            descriptionKey: 'whatsNew.573.engineeringEvidence.description',
            badge: 'improved',
            tags: ['Engineering Harness', 'exact SHA', 'cross-platform', 'Authenticode'],
          },
          {
            id: 'durable-goal-continuity',
            titleKey: 'whatsNew.573.goalContinuity.title',
            descriptionKey: 'whatsNew.573.goalContinuity.description',
            badge: 'fixed',
            tags: ['Durable Goal', 'Ponytail', 'skill activation', 'finish_goal', 'CAS'],
          },
          {
            id: 'external-mcp-session-lifecycle',
            titleKey: 'whatsNew.573.mcpLifecycle.title',
            descriptionKey: 'whatsNew.573.mcpLifecycle.description',
            badge: 'fixed',
            tags: ['Serena', 'External MCP', 'process reuse', 'cleanup'],
          },
        ],
      },
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          {
            id: 'linux-appimage-secure-storage-startup',
            titleKey: 'whatsNew.573.linuxStartup.title',
            descriptionKey: 'whatsNew.573.linuxStartup.description',
            badge: 'fixed',
            tags: ['Linux', 'AppImage', 'secure storage', 'FUSE'],
          },
          {
            id: 'truthful-log-severity-and-copyable-scope',
            titleKey: 'whatsNew.573.logSeverity.title',
            descriptionKey: 'whatsNew.573.logSeverity.description',
            badge: 'improved',
            tags: ['Work Log', 'Live Logs', 'INFO', 'WARN', 'ERROR', 'Workspace ID'],
          },
          {
            id: 'fresh-tunnel-and-recovery-defaults',
            titleKey: 'whatsNew.573.tunnelRecovery.title',
            descriptionKey: 'whatsNew.573.tunnelRecovery.description',
            badge: 'improved',
            tags: ['Secure MCP Tunnel', 'Portable', 'bundled tunnel-client', 'auto reconnect', 'recovery', '3 days'],
          },
          {
            id: 'browser-native-foreground-coordination',
            titleKey: 'whatsNew.573.browserCoordination.title',
            descriptionKey: 'whatsNew.573.browserCoordination.description',
            badge: 'fixed',
            tags: ['Managed Browser', 'CDP', 'native input', 'file upload', 'foreground safety'],
          },
        ],
      },
    ],
  },
  {
    version: '5.7.2',
    categories: [
      {
        id: 'safety',
        titleKey: 'whatsNew.category.safety',
        items: [
          {
            id: 'engineering-harness-developer-autonomy',
            titleKey: 'whatsNew.572.developerAutonomy.title',
            descriptionKey: 'whatsNew.572.developerAutonomy.description',
            badge: 'improved',
            tags: ['Engineering Harness', 'Full Bypass', 'Developer Autonomy', 'read-only commands'],
          },
          {
            id: 'engineering-tools-catalog-exposure',
            titleKey: 'whatsNew.572.engineeringCatalog.title',
            descriptionKey: 'whatsNew.572.engineeringCatalog.description',
            badge: 'fixed',
            tags: ['Engineering Harness', 'tool_search', 'tool_describe', 'goalLease'],
          },
        ],
      },
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          {
            id: 'engineering-harness-settings-persistence',
            titleKey: 'whatsNew.572.engineeringSettingsPersistence.title',
            descriptionKey: 'whatsNew.572.engineeringSettingsPersistence.description',
            badge: 'fixed',
            tags: ['Engineering Harness', 'Settings', 'restart', 'preload'],
          },
          {
            id: 'prosemirror-contenteditable-typing',
            titleKey: 'whatsNew.572.proseMirrorTyping.title',
            descriptionKey: 'whatsNew.572.proseMirrorTyping.description',
            badge: 'fixed',
            tags: ['dom_cdp', 'ProseMirror', 'contenteditable', 'Input.insertText'],
          },
          {
            id: 'git-image-preview',
            titleKey: 'whatsNew.572.gitImagePreview.title',
            descriptionKey: 'whatsNew.572.gitImagePreview.description',
            badge: 'new',
            tags: ['Git', 'image preview', 'binary diff', 'HEAD', 'Index', 'Working Tree'],
          },
          {
            id: 'durable-goal-progress-freshness',
            titleKey: 'whatsNew.572.goalFreshness.title',
            descriptionKey: 'whatsNew.572.goalFreshness.description',
            badge: 'improved',
            tags: ['Durable Goal', 'checkpoint', 'Watcher', 'progress', 'CI'],
          },
          {
            id: 'tunnel-transient-inventory-retry',
            titleKey: 'whatsNew.572.tunnelInventoryRetry.title',
            descriptionKey: 'whatsNew.572.tunnelInventoryRetry.description',
            badge: 'fixed',
            tags: ['Secure MCP Tunnel', 'Windows', 'PowerShell', 'retry', 'process inventory'],
          },
        ],
      },
    ],
  },
  {
    version: '5.7.1',
    categories: [
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          {
            id: 'engineering-checkpoint-gate-results',
            titleKey: 'whatsNew.571.checkpointResults.title',
            descriptionKey: 'whatsNew.571.checkpointResults.description',
            badge: 'fixed',
            tags: ['Engineering Harness', 'checkpoint', 'diff', 'docs_impact'],
          },
        ],
      },
    ],
  },
  {
    version: '5.7.0',
    categories: [
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          {
            id: 'engineering-harness-workflow',
            titleKey: 'whatsNew.570.engineeringHarness.title',
            descriptionKey: 'whatsNew.570.engineeringHarness.description',
            badge: 'new',
            tags: ['Engineering Harness', 'Durable Goals', 'workflow'],
          },
          {
            id: 'engineering-harness-settings',
            titleKey: 'whatsNew.570.engineeringSettings.title',
            descriptionKey: 'whatsNew.570.engineeringSettings.description',
            badge: 'new',
            tags: ['Settings', 'Thai', 'English'],
          },
        ],
      },
      {
        id: 'safety',
        titleKey: 'whatsNew.category.safety',
        items: [
          {
            id: 'engineering-harness-evidence',
            titleKey: 'whatsNew.570.engineeringEvidence.title',
            descriptionKey: 'whatsNew.570.engineeringEvidence.description',
            badge: 'improved',
            tags: ['Evidence', 'Review', 'Full Bypass'],
          },
        ],
      },
    ],
  },
  {
    version: '5.6.5',
    categories: [
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          {
            id: 'agent-swarm-live-exposure',
            titleKey: 'whatsNew.565.agentSwarm.title',
            descriptionKey: 'whatsNew.565.agentSwarm.description',
            badge: 'fixed',
            tags: ['Agent Swarm', 'Codex', 'MCP'],
          },
          {
            id: 'agent-swarm-setup',
            titleKey: 'whatsNew.565.agentSwarmSetup.title',
            descriptionKey: 'whatsNew.565.agentSwarmSetup.description',
            badge: 'improved',
            tags: ['Settings', 'ChatGPT'],
          },
          {
            id: 'desktop-agent-stop-status',
            titleKey: 'whatsNew.565.desktopAgentStop.title',
            descriptionKey: 'whatsNew.565.desktopAgentStop.description',
            badge: 'fixed',
            tags: ['Desktop Agent', 'Status'],
          },
        ],
      },
      {
        id: 'safety',
        titleKey: 'whatsNew.category.safety',
        items: [
          {
            id: 'checkpoint-key-startup',
            titleKey: 'whatsNew.565.checkpointKey.title',
            descriptionKey: 'whatsNew.565.checkpointKey.description',
            badge: 'fixed',
            tags: ['Recovery', 'Startup'],
          },
        ],
      },
    ],
  },
  {
    version: '5.6.4',
    categories: [
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          {
            id: 'tunnel-rebind-after-restart',
            titleKey: 'whatsNew.564.tunnelRebind.title',
            descriptionKey: 'whatsNew.564.tunnelRebind.description',
            badge: 'fixed',
            tags: ['Secure Tunnel', 'Persistent Runtime', 'restart'],
          },
          {
            id: 'chatgpt-tool-schema',
            titleKey: 'whatsNew.564.toolSchema.title',
            descriptionKey: 'whatsNew.564.toolSchema.description',
            badge: 'fixed',
            tags: ['ChatGPT', 'MCP', 'Remote MCP'],
          },
          {
            id: 'tunnel-log-timestamps',
            titleKey: 'whatsNew.564.tunnelLogs.title',
            descriptionKey: 'whatsNew.564.tunnelLogs.description',
            badge: 'fixed',
            tags: ['Tunnel', 'Live Logs'],
          },
          {
            id: 'tunnel-start-controls',
            titleKey: 'whatsNew.564.tunnelControls.title',
            descriptionKey: 'whatsNew.564.tunnelControls.description',
            badge: 'fixed',
            tags: ['Tunnel', 'Controls'],
          },
          {
            id: 'git-changed-files-height',
            titleKey: 'whatsNew.564.gitFilesHeight.title',
            descriptionKey: 'whatsNew.564.gitFilesHeight.description',
            badge: 'fixed',
            tags: ['Git', 'Desktop'],
          },
        ],
      },
    ],
  },
  {
    version: '5.6.3',
    categories: [
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          {
            id: 'secure-tunnel-discovery',
            titleKey: 'whatsNew.563.tunnelDiscovery.title',
            descriptionKey: 'whatsNew.563.tunnelDiscovery.description',
            badge: 'fixed',
            tags: ['Secure Tunnel', 'OAuth discovery', 'tunnel-client'],
          },
          {
            id: 'codex-runtime-discovery',
            titleKey: 'whatsNew.563.codexRuntime.title',
            descriptionKey: 'whatsNew.563.codexRuntime.description',
            badge: 'fixed',
            tags: ['Codex', 'Windows', 'runtime'],
          },
          {
            id: 'tunnel-client-0015',
            titleKey: 'whatsNew.563.tunnelClient.title',
            descriptionKey: 'whatsNew.563.tunnelClient.description',
            badge: 'improved',
            tags: ['Secure Tunnel', 'tunnel-client', '0.0.15'],
          },
        ],
      },
      {
        id: 'safety',
        titleKey: 'whatsNew.category.safety',
        items: [
          {
            id: 'recovery-retention',
            titleKey: 'whatsNew.563.recoveryRetention.title',
            descriptionKey: 'whatsNew.563.recoveryRetention.description',
            badge: 'fixed',
            tags: ['Recovery', 'Backup', 'retention'],
          },
          {
            id: 'recovery-delete-controls',
            titleKey: 'whatsNew.563.recoveryDelete.title',
            descriptionKey: 'whatsNew.563.recoveryDelete.description',
            badge: 'new',
            tags: ['Recovery Trash', 'checkpoints', 'backup'],
          },
        ],
      },
    ],
  },
  {
    version: '5.6.2',
    categories: [
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          {
            id: 'context-economy-http',
            titleKey: 'whatsNew.562.contextEconomy.title',
            descriptionKey: 'whatsNew.562.contextEconomy.description',
            badge: 'fixed',
            tags: ['MCP', 'Context Economy', 'HTTP'],
          },
          {
            id: 'binary-context-filter',
            titleKey: 'whatsNew.562.binaryContext.title',
            descriptionKey: 'whatsNew.562.binaryContext.description',
            badge: 'fixed',
            tags: ['Context', 'binary', '.DS_Store'],
          },
          {
            id: 'tunnel-transition-lock',
            titleKey: 'whatsNew.562.tunnelBusy.title',
            descriptionKey: 'whatsNew.562.tunnelBusy.description',
            badge: 'fixed',
            tags: ['Secure Tunnel', 'Settings', 'UI'],
          },
          {
            id: 'scheduled-claim-binding',
            titleKey: 'whatsNew.562.claimBinding.title',
            descriptionKey: 'whatsNew.562.claimBinding.description',
            badge: 'fixed',
            tags: ['Scheduled Continuation', 'MCP'],
          },
        ],
      },
    ],
  },
  {
    version: '5.6.1',
    categories: [
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          {
            id: 'watcher-observability',
            titleKey: 'whatsNew.561.watcherObservability.title',
            descriptionKey: 'whatsNew.561.watcherObservability.description',
            badge: 'improved',
            tags: ['Watcher', 'agents', 'activity', 'Git'],
          },
          {
            id: 'watcher-multi-project',
            titleKey: 'whatsNew.561.watcherMultiProject.title',
            descriptionKey: 'whatsNew.561.watcherMultiProject.description',
            badge: 'new',
            tags: ['Watcher', 'projects', 'goals', 'parallel'],
          },
          {
            id: 'git-scroll',
            titleKey: 'whatsNew.561.gitScroll.title',
            descriptionKey: 'whatsNew.561.gitScroll.description',
            badge: 'fixed',
            tags: ['Git', 'scroll', 'diff', 'UI'],
          },
          {
            id: 'watcher-pairing-ui',
            titleKey: 'whatsNew.561.pairingUi.title',
            descriptionKey: 'whatsNew.561.pairingUi.description',
            badge: 'improved',
            tags: ['Watcher', 'pairing', 'token', 'UX'],
          },
          {
            id: 'settings-scroll',
            titleKey: 'whatsNew.561.settingsScroll.title',
            descriptionKey: 'whatsNew.561.settingsScroll.description',
            badge: 'fixed',
            tags: ['Settings', 'scroll', 'Remote MCP', 'UI'],
          },
        ],
      },
    ],
  },
  {
    version: '5.6.0',
    categories: [
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          {
            id: 'watcher-runtime',
            titleKey: 'whatsNew.560.watcher.title',
            descriptionKey: 'whatsNew.560.watcher.description',
            badge: 'new',
            tags: ['Watcher', 'realtime', 'WebSocket', 'mobile'],
          },
          {
            id: 'watcher-autostart',
            titleKey: 'whatsNew.560.autostart.title',
            descriptionKey: 'whatsNew.560.autostart.description',
            badge: 'new',
            tags: ['Watcher', 'startup', 'desktop'],
          },
          {
            id: 'watcher-live-sync',
            titleKey: 'whatsNew.560.liveSync.title',
            descriptionKey: 'whatsNew.560.liveSync.description',
            badge: 'fixed',
            tags: ['Watcher', 'WebSocket', 'auth', 'snapshot'],
          },
          {
            id: 'git-diff-scroll',
            titleKey: 'whatsNew.560.gitDiff.title',
            descriptionKey: 'whatsNew.560.gitDiff.description',
            badge: 'improved',
            tags: ['Git', 'diff', 'scroll', 'desktop'],
          },
        ],
      },
      {
        id: 'safety',
        titleKey: 'whatsNew.category.safety',
        items: [
          {
            id: 'watcher-readonly-auth',
            titleKey: 'whatsNew.560.security.title',
            descriptionKey: 'whatsNew.560.security.description',
            badge: 'new',
            tags: ['Watcher', 'read-only', 'token', 'pairing'],
          },
          {
            id: 'scheduled-continuation-recovery',
            titleKey: 'whatsNew.560.schedulerRecovery.title',
            descriptionKey: 'whatsNew.560.schedulerRecovery.description',
            badge: 'fixed',
            tags: ['Scheduled Tasks', 'durable goals', 'liveness', 'recovery'],
          },
        ],
      },
    ],
  },
  {
    version: '5.5.3',
    categories: [
      {
        id: 'safety',
        titleKey: 'whatsNew.category.safety',
        items: [
          {
            id: 'scheduled-connector-binding',
            titleKey: 'whatsNew.553.connector.title',
            descriptionKey: 'whatsNew.553.connector.description',
            badge: 'fixed',
            tags: ['Scheduled Tasks', 'MCP', 'connector', 'durable goals'],
          },
        ],
      },
    ],
  },
  {
    version: '5.5.2',
    categories: [
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          {
            id: 'mcp-continuation-lifecycle',
            titleKey: 'whatsNew.552.continuation.title',
            descriptionKey: 'whatsNew.552.continuation.description',
            badge: 'fixed',
            tags: ['MCP', 'Secure Tunnel', 'continuation', 'large files'],
          },
        ],
      },
    ],
  },
  {
    version: '5.5.1',
    categories: [
      {
        id: 'safety',
        titleKey: 'whatsNew.category.safety',
        items: [
          {
            id: 'mutation-ownership',
            titleKey: 'whatsNew.551.mutationOwnership.title',
            descriptionKey: 'whatsNew.551.mutationOwnership.description',
            badge: 'fixed',
            tags: ['durable-goals', 'mutation-safety', 'scheduler'],
          },
        ],
      },
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          {
            id: 'windows-startup',
            titleKey: 'whatsNew.551.windowsStartup.title',
            descriptionKey: 'whatsNew.551.windowsStartup.description',
            badge: 'fixed',
            tags: ['Windows 10', 'startup', 'ZIP'],
          },
          {
            id: 'scheduled-bundle-freshness',
            titleKey: 'whatsNew.551.scheduledBundle.title',
            descriptionKey: 'whatsNew.551.scheduledBundle.description',
            badge: 'fixed',
            tags: ['packaging', 'scheduled-tasks', 'durable-goals'],
          },
          {
            id: 'persistent-tunnel-reconnect',
            titleKey: 'whatsNew.551.tunnelReconnect.title',
            descriptionKey: 'whatsNew.551.tunnelReconnect.description',
            badge: 'fixed',
            tags: ['Tunnel', 'reconnect', 'Persistent Runtime'],
          },
          {
            id: 'modal-centering',
            titleKey: 'whatsNew.551.modalCentering.title',
            descriptionKey: 'whatsNew.551.modalCentering.description',
            badge: 'improved',
            tags: ['release-notes', 'accessibility', 'UI'],
          },
        ],
      },
    ],
  },
  {
    version: '5.5.0',
    categories: [
      {
        id: 'office',
        titleKey: 'whatsNew.category.office',
        items: [
          {
            id: 'office-semantic-suite',
            titleKey: 'whatsNew.550.officeSuite.title',
            descriptionKey: 'whatsNew.550.officeSuite.description',
            badge: 'new',
            tags: ['Office', 'Word', 'Excel', 'PowerPoint', 'Outlook'],
          },
          {
            id: 'office-readiness',
            titleKey: 'whatsNew.550.readiness.title',
            descriptionKey: 'whatsNew.550.readiness.description',
            badge: 'improved',
            tags: ['providers', 'readiness'],
          },
        ],
      },
      {
        id: 'safety',
        titleKey: 'whatsNew.category.safety',
        items: [
          {
            id: 'office-safety',
            titleKey: 'whatsNew.550.safety.title',
            descriptionKey: 'whatsNew.550.safety.description',
            badge: 'improved',
            tags: ['dry-run', 'recovery', 'permissions'],
          },
        ],
      },
      {
        id: 'experience',
        titleKey: 'whatsNew.category.experience',
        items: [
          {
            id: 'remote-mcp-transports',
            titleKey: 'whatsNew.550.remoteMcp.title',
            descriptionKey: 'whatsNew.550.remoteMcp.description',
            badge: 'new',
            tags: ['MCP', 'Cloudflare', 'ngrok', 'Local MCP'],
          },
          {
            id: 'tunnel-auto-start',
            titleKey: 'whatsNew.550.tunnelAutoStart.title',
            descriptionKey: 'whatsNew.550.tunnelAutoStart.description',
            badge: 'improved',
            tags: ['Tunnel', 'startup', 'reconnect'],
          },
          {
            id: 'scheduled-continuation',
            titleKey: 'whatsNew.550.scheduler.title',
            descriptionKey: 'whatsNew.550.scheduler.description',
            badge: 'fixed',
            tags: ['scheduled-tasks', 'durable-goals'],
          },
          {
            id: 'reconnect-result-recovery',
            titleKey: 'whatsNew.550.reconnectRecovery.title',
            descriptionKey: 'whatsNew.550.reconnectRecovery.description',
            badge: 'fixed',
            tags: ['reconnect', 'durable-goals', 'recovery'],
          },
          {
            id: 'search-edit-recovery',
            titleKey: 'whatsNew.550.searchEdit.title',
            descriptionKey: 'whatsNew.550.searchEdit.description',
            badge: 'fixed',
            tags: ['search', 'edit-file', 'recovery'],
          },
          {
            id: 'whats-new',
            titleKey: 'whatsNew.550.modal.title',
            descriptionKey: 'whatsNew.550.modal.description',
            badge: 'new',
            tags: ['release-notes', 'i18n'],
          },
        ],
      },
    ],
  },
];

export function releaseNotesForVersion(version: string): ReleaseNote | undefined {
  return RELEASE_NOTES.find((entry) => entry.version === version.trim());
}

interface StableVersion {
  readonly major: number;
  readonly minor: number;
  readonly patch: number;
}

function parseStableVersion(version: string): StableVersion | null {
  const match = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.exec(version.trim());
  if (!match) return null;
  const [major, minor, patch] = match.slice(1).map(Number);
  if (![major, minor, patch].every(Number.isSafeInteger)) return null;
  return { major: major!, minor: minor!, patch: patch! };
}

function compareVersions(a: StableVersion, b: StableVersion): number {
  return a.major - b.major || a.minor - b.minor || a.patch - b.patch;
}

/** Show only installed-or-earlier releases in the current train, newest first.
 * v5 trains reset at every minor (5.8.x, 5.9.x); v6+ trains group by major (6.x.x).
 */
export function releaseNotesForSeries(version: string, notes: readonly ReleaseNote[] = RELEASE_NOTES): readonly ReleaseNote[] {
  const installed = parseStableVersion(version);
  if (installed === null) return [];
  return notes.flatMap((note) => {
    const candidate = parseStableVersion(note.version);
    if (candidate === null || candidate.major !== installed.major ||
      (installed.major < 6 && candidate.minor !== installed.minor) ||
      compareVersions(candidate, installed) > 0) return [];
    return [{ note, parsed: candidate }];
  }).sort((a, b) => compareVersions(b.parsed, a.parsed)).map(({ note }) => note);
}
