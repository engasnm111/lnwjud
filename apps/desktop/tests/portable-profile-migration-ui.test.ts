import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import type { DashboardSnapshot, PortableMigrationCandidate, PortableMigrationStatus } from '@lnwjud/ipc-contracts';
import { EMPTY_REMOTE_MCP_STATUS } from '@lnwjud/ipc-contracts';
import { PortableProfileMigrationModal } from '../src/renderer/features/onboarding/PortableProfileMigrationModal.js';
import { SettingsPage } from '../src/renderer/features/settings/SettingsPage.js';
import { createNativeDesktopApi } from '../src/renderer/native-desktop-api.js';

const candidates: readonly PortableMigrationCandidate[] = [
  {
    dataPath: 'C:\\Users\\Tester\\AppData\\Roaming\\lnwjud',
    flavor: 'legacy-5x',
    recognized: true,
    latestMigration: '004_goals',
    workspaceCount: 17,
    settingsCount: 42,
    modifiedAtMs: 1_765_000_000_000,
  },
];

const status: PortableMigrationStatus = {
  isPortable: true,
  promptDismissed: false,
  alreadyImported: false,
  currentWorkspaceCount: 0,
  currentSettingsCount: 1,
  candidates,
};

const dashboard: DashboardSnapshot = {
  appVersion: '6.0.1',
  dataPath: 'D:\\Portable\\lnwjud-portable\\profiles\\profile-1\\data',
  hostPlatform: 'win32',
  hostArch: 'x64',
  locale: 'th',
  unrestricted: false,
  allowAiDelete: false,
  destructiveDeletePolicy: {
    protectCriticalFiles: true,
    recoverableDelete: true,
    approvals: {
      delete_file: false,
      git_rm: false,
      git_clean: false,
      git_reset_restore: false,
      shell_rm_unlink: false,
      shell_rmdir: false,
      shell_del_erase: false,
      wsl_rm_unlink: false,
      wsl_rmdir: false,
    },
  },
  permissionProfile: 'balanced',
  stdioPermissionProfile: 'safe',
  stdioStrictRoots: true,
  stdioAllowedRoots: [],
  workspaces: [],
  activeWorkspaces: [],
  selectedWorkspace: null,
  mcp: { running: false, url: null, workspaceId: null },
  remoteMcp: { ...EMPTY_REMOTE_MCP_STATUS, localMcpUrl: null },
  tunnel: {
    state: 'stopped',
    source: 'desktop',
    hasApiKey: false,
    clientPath: null,
    profileExists: false,
    message: null,
    logPath: null,
    persistent: null,
  },
  auditEventCount: 0,
  recentAuditEvents: [],
  workLog: [],
  inFlight: [],
  agentState: 'stopped',
  managedProcessCount: 0,
  backups: [],
  recovery: { trashRoot: null, trashItems: [], checkpoints: [] },
  gitSummary: { isRepo: false, branch: null, dirty: false, ahead: 0, behind: 0, changedFiles: [], message: null },
  dataControls: { auditRetentionDays: 30, backupCount: 0 },
  engineeringHarnessStatus: {
    enabled: false,
    preset: 'senior',
    applyTo: 'coding_projects',
    workspaceEnabled: false,
    task: null,
    diagnostic: null,
  },
  settings: {
    customPermission: { read: 'ALLOW', write: 'ASK', execute: 'ASK', dangerous: 'DENY', allowedExecutables: [] },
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
  },
};

const noopAsync = async (): Promise<never> => { throw new Error('unused'); };

describe('Portable profile isolation and migration UI (Issue #284)', () => {
  it('renders clear Thai and English isolation notice and explicit import options on first Portable launch', () => {
    const th = renderToStaticMarkup(createElement(PortableProfileMigrationModal, {
      locale: 'th',
      candidates,
      busy: false,
      error: null,
      onImport: async () => undefined,
      onKeepSeparate: async () => undefined,
    }));
    const en = renderToStaticMarkup(createElement(PortableProfileMigrationModal, {
      locale: 'en',
      candidates,
      busy: false,
      error: 'Corrupt source database',
      onImport: async () => undefined,
      onKeepSeparate: async () => undefined,
    }));

    expect(th).toContain('เปิดโปรไฟล์ Portable แยกต่างหาก');
    expect(th).toContain('17 โปรเจกต์ · 42 การตั้งค่า');
    expect(th).toContain('นำเข้าจากโปรไฟล์เดิม');
    expect(th).toContain('แยกใช้งานต่างหาก (Portable เท่านั้น)');
    expect(th).toContain('AppData\\Roaming\\lnwjud');

    expect(en).toContain('Opened a separate Portable profile');
    expect(en).toContain('17 workspace(s) · 42 setting(s)');
    expect(en).toContain('Import from existing profile');
    expect(en).toContain('Keep separate (Portable only)');
    expect(en).toContain('Corrupt source database');
  });

  it('surfaces manual Portable profile import in Settings when candidates exist and invokes native IPC methods', async () => {
    const markup = renderToStaticMarkup(createElement(SettingsPage, {
      locale: 'en',
      dashboard,
      onLocaleChange: async () => undefined,
      onFactoryReset: noopAsync,
      onPermissionProfileChange: async () => undefined,
      onUnrestrictedChange: noopAsync,
      onDestructiveDeletePolicyChange: async () => undefined,
      onStdioPolicyChange: noopAsync,
      onCreateBackup: async () => undefined,
      onScheduleRestoreBackup: noopAsync,
      onRestoreRecoveryItem: async () => undefined,
      onRestoreCheckpoint: async () => undefined,
      onSaveTunnelApiKey: async () => undefined,
      onSetTunnelClientPath: async () => undefined,
      onUserSettingsChange: noopAsync,
      onInstallPdfProvider: noopAsync,
      onChooseTunnelClientPath: noopAsync,
      onConfigureTunnelProfile: noopAsync,
      onStartTunnel: noopAsync,
      onStopTunnel: async () => undefined,
      onBeginTunnelOAuthLogin: noopAsync,
      onGetTunnelOAuthLoginStatus: noopAsync,
      onCancelTunnelOAuthLogin: noopAsync,
      onSwitchTunnelAuthToLegacy: noopAsync,
      onLogoutTunnelOAuth: noopAsync,
      onOpenExternalSetupPage: async () => undefined,
      onRefresh: async () => undefined,
      guidedTunnelSetupOpen: false,
      onGuidedTunnelSetupOpenChange: () => undefined,
      onGuidedTunnelLocalComplete: () => undefined,
      portableMigration: status,
      onImportPortableProfile: async () => ({ imported: true, sourcePath: candidates[0]!.dataPath, workspaceCount: 17, settingsCount: 42 }),
    }));
    expect(markup).toContain('Import profile into Portable');
    expect(markup).toContain('17 workspace(s) · 42 setting(s)');

    const invoke = vi.fn(async (command: string, fields?: Readonly<Record<string, unknown>>) => {
      if (command === 'getPortableMigrationStatus') return status;
      if (command === 'dismissPortableMigrationPrompt') return { dismissed: true };
      if (command === 'importExistingProfileIntoPortable') {
        expect(fields).toEqual({ sourcePath: candidates[0]!.dataPath });
        return { imported: true, sourcePath: candidates[0]!.dataPath, workspaceCount: 17, settingsCount: 42 };
      }
      throw new Error(`Unexpected command: ${command}`);
    });
    const { api } = createNativeDesktopApi(<T>(command: string, fields?: Readonly<Record<string, unknown>>) =>
      invoke(command, fields).then((value) => value as T));
    expect(await api.getPortableMigrationStatus()).toEqual(status);
    expect(await api.dismissPortableMigrationPrompt()).toEqual({ dismissed: true });
    expect(await api.importExistingProfileIntoPortable({ sourcePath: candidates[0]!.dataPath })).toEqual({
      imported: true,
      sourcePath: candidates[0]!.dataPath,
      workspaceCount: 17,
      settingsCount: 42,
    });
  });
});
