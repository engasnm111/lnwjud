import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { EMPTY_REMOTE_MCP_STATUS, EMPTY_TUNNEL_STATUS, type DashboardSnapshot } from '@lnwjud/ipc-contracts';
import { SettingsPage } from '../src/renderer/features/settings/SettingsPage.js';

const noop = async (): Promise<void> => undefined;

function dashboardFor(hostPlatform: 'win32' | 'darwin'): DashboardSnapshot {
  return {
    selectedWorkspace: null,
    activeWorkspaces: [],
    gitSummary: { branch: null, changedFiles: 0, stagedFiles: 0, message: '' },
    mcp: { running: false, url: null, workspaceId: null },
    codex: { installed: false, version: null },
    managedProcessCount: 0,
    auditEventCount: 0,
    recentAuditEvents: [],
    permissionProfile: 'safe',
    capabilities: [],
    agentState: 'stopped',
    mode: 'WORK',
    locale: 'en',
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
    stdioPermissionProfile: 'full',
    stdioStrictRoots: false,
    stdioAllowedRoots: [],
    backups: [],
    recovery: { trashRoot: null, trashItems: [], checkpoints: [] },
    connectionModes: { httpUrl: null, stdioCommand: 'lnwjud --mcp-stdio' },
    workLog: [],
    inFlight: [],
    tunnel: EMPTY_TUNNEL_STATUS,
    remoteMcp: EMPTY_REMOTE_MCP_STATUS,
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
      mcpHttpPort: 18_765,
      mcpAllowedHostnames: [],
      codexToolsEnabled: false,
      ponytailMode: 'off',
      updateAutoCheck: true,
      updateCheckOnStartup: true,
      updateIntervalMinutes: 30,
      updateAutoDownload: true,
      closeBehavior: 'tray',
      launchAtStartup: false,
      startMinimized: false,
      tunnelAutoReconnect: true,
      tunnelMaxAutoRestarts: 5,
      recoveryRetentionDays: 0,
      extensions: { mode: 'enable_all', disabledServers: [], enabledServers: [], disabledSkillRoots: [], extraSkillRoots: [], extraMcpServers: [] },
    },
    engineeringHarnessStatus: {
      workspaceId: null,
      enabled: false,
      source: 'global',
      profile: 'senior',
      policyDigest: null,
      reasons: [],
      diagnostic: null,
      task: null,
    },
    hostPlatform,
    hostArch: 'x64',
    appVersion: '6.0.4',
  };
}

function renderGeneral(hostPlatform: 'win32' | 'darwin'): string {
  return renderToStaticMarkup(createElement(SettingsPage, {
    locale: 'en',
    initialSection: 'general',
    dashboard: dashboardFor(hostPlatform),
    onLocaleChange: noop,
    onFactoryReset: async () => ({ accepted: false }),
    onPermissionProfileChange: noop,
    onUnrestrictedChange: async (): Promise<boolean> => false,
    onDestructiveDeletePolicyChange: noop,
    onStdioPolicyChange: async (): Promise<boolean> => false,
    onCreateBackup: noop,
    onScheduleRestoreBackup: async (): Promise<boolean> => true,
    onRestoreRecoveryItem: noop,
    onRestoreCheckpoint: noop,
    onSaveTunnelApiKey: noop,
    onSetTunnelClientPath: noop,
    onUserSettingsChange: async (): Promise<boolean> => false,
    onInstallPdfProvider: noop as never,
    onChooseTunnelClientPath: async (): Promise<string | null> => null,
    onConfigureTunnelProfile: async (): Promise<string> => '',
    onStartTunnel: noop as never,
    onStopTunnel: noop,
    onBeginTunnelOAuthLogin: noop as never,
    onGetTunnelOAuthLoginStatus: noop as never,
    onCancelTunnelOAuthLogin: noop as never,
    onSwitchTunnelAuthToLegacy: noop as never,
    onLogoutTunnelOAuth: noop as never,
    onOpenExternalSetupPage: noop,
    onRefresh: noop,
    guidedTunnelSetupOpen: false,
    onGuidedTunnelSetupOpenChange: () => undefined,
    onGuidedTunnelLocalComplete: () => undefined,
  }));
}

/** The opening tag of the switch whose label is `label`. */
function switchControl(markup: string, label: string): string {
  const labelAt = markup.indexOf(`<strong>${label}</strong>`);
  expect(labelAt).toBeGreaterThan(-1);
  const start = markup.lastIndexOf('<button', labelAt);
  expect(start).toBeGreaterThan(-1);
  return markup.slice(start, markup.indexOf('>', start) + 1);
}

describe('UserConfigPanel start-with-host switch', () => {
  it('disables launch-at-startup where the host rejects it and keeps it usable on Windows', () => {
    // `apply_launch_at_startup` returns
    // "Start with the host is only implemented for the Windows desktop" on
    // macOS/Linux, and that error rolls back every other setting saved in the
    // same batch, so the control must not be offered there.
    const macOS = renderGeneral('darwin');
    expect(switchControl(macOS, 'Start with the host')).toContain('disabled');
    expect(macOS).toContain('Only available in the Windows desktop app');
    expect(macOS).not.toContain('Launch lnwjud automatically after sign in');

    const windows = renderGeneral('win32');
    expect(switchControl(windows, 'Start with the host')).not.toContain('disabled');
    expect(windows).toContain('Launch lnwjud automatically after sign in');
    expect(windows).not.toContain('Only available in the Windows desktop app');
  });
});

describe('UserConfigPanel permission draft', () => {
  it('reconciles a dirty Full Bypass draft whenever the saved profile changes', async () => {
    // The panel's own sync effect is skipped while it has unsaved edits, so the
    // profile props have to drive the reconcile or a stale `true` is posted back
    // and the host rewrites the profile to `full`.
    const source = await readFile(
      path.resolve(import.meta.dirname, '..', 'src', 'renderer', 'features', 'settings', 'UserConfigPanel.tsx'),
      'utf8',
    );
    expect(source).toContain("import { clearStaleFullBypass, type PermissionProfiles } from './permission-draft.js';");
    expect(source).toContain('setDraft((current) => clearStaleFullBypass(current, next));');
    expect(source).toContain('}, [permissionProfile, stdioPermissionProfile]);');
  });
});
