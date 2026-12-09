import { describe, expect, it } from 'vitest';
import type { UserSettings } from '@lnwjud/ipc-contracts';
import { clearStaleFullBypass } from '../src/renderer/features/settings/permission-draft.js';

const settings: UserSettings = {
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

describe('clearStaleFullBypass', () => {
  it('drops a desktop Full Bypass the host already disabled when the profile left full', () => {
    // Sequence: the Security tab drafts `desktopFullBypassAll: true` while the
    // profile is `full`, SettingsPage then saves `safe`, and the host clears
    // `desktop_full_bypass_all`. The panel keeps its dirty draft, so it still
    // holds the old `true` and would post it back: `host/settings.rs` treats an
    // enabled bypass flag with a non-full profile as a request to rewrite the
    // profile to `full`, silently undoing the change.
    const dirty: UserSettings = { ...settings, desktopFullBypassAll: true };
    const reconciled = clearStaleFullBypass(dirty, { desktop: 'safe', stdio: 'full' });
    expect(reconciled.desktopFullBypassAll).toBe(false);
    // The stdio profile is still `full`, so its own draft must be untouched.
    expect(reconciled.stdioFullBypassAll).toBe(false);
  });

  it('drops a stdio Full Bypass when only the stdio profile leaves full', () => {
    const dirty: UserSettings = { ...settings, stdioFullBypassAll: true };
    const reconciled = clearStaleFullBypass(dirty, { desktop: 'full', stdio: 'balanced' });
    expect(reconciled.stdioFullBypassAll).toBe(false);
    expect(reconciled.desktopFullBypassAll).toBe(false);
  });

  it('clears both flags when both profiles leave full at once', () => {
    const dirty: UserSettings = { ...settings, desktopFullBypassAll: true, stdioFullBypassAll: true };
    const reconciled = clearStaleFullBypass(dirty, { desktop: 'custom', stdio: 'safe' });
    expect(reconciled.desktopFullBypassAll).toBe(false);
    expect(reconciled.stdioFullBypassAll).toBe(false);
  });

  it('keeps a drafted bypass while its profile is still full', () => {
    // Full Bypass is a deliberate draft edit here, so the profile change of the
    // other scope must not touch it.
    const dirty: UserSettings = { ...settings, desktopFullBypassAll: true };
    const reconciled = clearStaleFullBypass(dirty, { desktop: 'full', stdio: 'safe' });
    expect(reconciled.desktopFullBypassAll).toBe(true);
    expect(reconciled).toBe(dirty);
  });

  it('returns the same draft when nothing needs clearing', () => {
    // Identity keeps React from re-rendering the panel for a no-op transition.
    const clean = clearStaleFullBypass(settings, { desktop: 'safe', stdio: 'safe' });
    expect(clean).toBe(settings);
  });

  it('never sets a flag back on when the profile returns to full', () => {
    const dirty: UserSettings = { ...settings, desktopFullBypassAll: true };
    const cleared = clearStaleFullBypass(dirty, { desktop: 'custom', stdio: 'full' });
    const restored = clearStaleFullBypass(cleared, { desktop: 'full', stdio: 'full' });
    expect(restored.desktopFullBypassAll).toBe(false);
  });
});
