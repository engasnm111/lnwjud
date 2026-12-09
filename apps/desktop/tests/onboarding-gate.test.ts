import { describe, expect, it } from 'vitest';
import type { PortableMigrationCandidate, PortableMigrationStatus, TunnelStatus } from '@lnwjud/ipc-contracts';
import {
  firstRunTunnelTipVisible,
  onboardingGate,
  portableMigrationPromptPending,
} from '../src/renderer/features/onboarding/onboarding-gate.js';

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

function migrationStatus(overrides: Partial<PortableMigrationStatus> = {}): PortableMigrationStatus {
  return {
    isPortable: true,
    promptDismissed: false,
    alreadyImported: false,
    currentWorkspaceCount: 0,
    currentSettingsCount: 1,
    candidates,
    ...overrides,
  };
}

function tunnel(overrides: Partial<TunnelStatus> = {}): TunnelStatus {
  return {
    state: 'stopped',
    source: 'desktop',
    hasApiKey: false,
    clientPath: null,
    profileExists: false,
    message: null,
    logPath: null,
    persistent: null,
    ...overrides,
  };
}

describe('onboarding gate', () => {
  it('waits for the portable migration status before deciding tunnel onboarding', () => {
    // On a portable host the import prompt is decided by a host round-trip. An
    // unloaded status used to read as "no candidates", so the first-run tip
    // opened and the migration modal appeared on the same backdrop a moment
    // later.
    expect(onboardingGate({ startupDoctorReady: true, portableMigrationLoaded: false, portablePromptPending: false })).toBe('wait');
    expect(onboardingGate({ startupDoctorReady: true, portableMigrationLoaded: true, portablePromptPending: false })).toBe('run');
  });

  it('keeps tunnel onboarding deferred while the import prompt owns the screen', () => {
    expect(onboardingGate({ startupDoctorReady: true, portableMigrationLoaded: true, portablePromptPending: true })).toBe('wait');
  });

  it('does not decide before the startup doctor has finished', () => {
    expect(onboardingGate({ startupDoctorReady: false, portableMigrationLoaded: true, portablePromptPending: false })).toBe('wait');
  });
});

describe('portable migration prompt', () => {
  it('prompts only for a fresh portable profile with a recognized candidate', () => {
    expect(portableMigrationPromptPending(migrationStatus(), false)).toBe(true);
  });

  it('never prompts once the profile has data, was imported, or the prompt was answered', () => {
    expect(portableMigrationPromptPending(null, false)).toBe(false);
    expect(portableMigrationPromptPending(migrationStatus({ isPortable: false }), false)).toBe(false);
    expect(portableMigrationPromptPending(migrationStatus({ currentWorkspaceCount: 3 }), false)).toBe(false);
    expect(portableMigrationPromptPending(migrationStatus({ alreadyImported: true }), false)).toBe(false);
    expect(portableMigrationPromptPending(migrationStatus({ promptDismissed: true }), false)).toBe(false);
    expect(portableMigrationPromptPending(migrationStatus({ candidates: [] }), false)).toBe(false);
    expect(portableMigrationPromptPending(migrationStatus(), true)).toBe(false);
  });
});

describe('first-run tunnel tip', () => {
  it('disappears once the host reports a configured tunnel', () => {
    // Update, reinstall and portable import all restore the Tunnel ID/profile
    // and the protected key outside this renderer's localStorage.
    expect(firstRunTunnelTipVisible(true, tunnel({ hasApiKey: true, profileExists: true }), false)).toBe(false);
    expect(firstRunTunnelTipVisible(true, tunnel(), false)).toBe(true);
  });

  it('yields to the portable migration prompt instead of stacking overlays', () => {
    expect(firstRunTunnelTipVisible(true, tunnel(), true)).toBe(false);
  });

  it('stays hidden while the operator has not opened it', () => {
    expect(firstRunTunnelTipVisible(false, tunnel(), false)).toBe(false);
    expect(firstRunTunnelTipVisible(false, null, false)).toBe(false);
  });
});
