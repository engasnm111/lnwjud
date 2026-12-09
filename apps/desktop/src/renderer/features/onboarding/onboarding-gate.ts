import type { PortableMigrationStatus, TunnelStatus } from '@lnwjud/ipc-contracts';
import { isTunnelConfigured } from './guided-tunnel-setup-state.js';

export interface OnboardingGateInput {
  readonly startupDoctorReady: boolean;
  /** The portable-migration status read has settled at least once. */
  readonly portableMigrationLoaded: boolean;
  readonly portablePromptPending: boolean;
}

export type OnboardingGateDecision = 'wait' | 'run';

/**
 * Decide whether tunnel onboarding may run now.
 *
 * A portable build starts with an empty profile beside the EXE and offers to
 * import one from an existing install. That offer comes from an asynchronous
 * host read, so until the read settles `portableMigration === null` looks
 * exactly like "this host has no candidate". Deciding tunnel onboarding in that
 * window opened the first-run tip at the same moment the migration modal
 * appeared, and the operator got two overlays fighting for the same backdrop.
 * While the import prompt owns the screen, tunnel onboarding stays deferred and
 * re-evaluates after the operator imports or chooses to keep profiles separate.
 */
export function onboardingGate(input: OnboardingGateInput): OnboardingGateDecision {
  if (!input.startupDoctorReady) return 'wait';
  if (!input.portableMigrationLoaded) return 'wait';
  if (input.portablePromptPending) return 'wait';
  return 'run';
}

/** One predicate for both the modal and the gate, so they cannot drift apart. */
export function portableMigrationPromptPending(
  status: PortableMigrationStatus | null,
  dismissed: boolean,
): boolean {
  if (status === null) return false;
  return status.isPortable
    && !status.promptDismissed
    && !status.alreadyImported
    && status.currentWorkspaceCount === 0
    && status.candidates.length > 0
    && !dismissed;
}

/**
 * The first-run tip is an entry point, not a notification. It must disappear
 * once the host reports a configured tunnel (an update, reinstall or portable
 * import restores the prerequisites outside this renderer's localStorage) and
 * must not compete with the migration prompt for the same backdrop.
 */
export function firstRunTunnelTipVisible(
  open: boolean,
  tunnel: TunnelStatus | null,
  portablePromptPending: boolean,
): boolean {
  if (!open || portablePromptPending) return false;
  return tunnel === null || !isTunnelConfigured(tunnel);
}
