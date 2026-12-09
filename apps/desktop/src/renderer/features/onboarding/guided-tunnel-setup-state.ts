import type { TunnelStatus } from '@lnwjud/ipc-contracts';
import { tunnelRuntimeCredentialAvailable } from '../../tunnel-auth-readiness.js';

export type GuidedTunnelSetupState = 'not_started' | 'in_progress' | 'dismissed' | 'completed';
export type GuidedTunnelLaunchDecision = 'none' | 'show_tip' | 'resume_settings';
export type GuidedTunnelStep = 'create_tunnel' | 'save_key' | 'configure' | 'start' | 'connect_chatgpt';
export type GuidedTunnelStartOutcome = 'running' | 'starting' | 'error';

export function classifyGuidedTunnelStartOutcome(status: TunnelStatus): GuidedTunnelStartOutcome {
  if (isTunnelRunning(status)) return 'running';
  if (isTunnelConfigured(status) && status.state === 'starting') return 'starting';
  return 'error';
}

export const GUIDED_TUNNEL_SETUP_STORAGE_KEY = 'lnwjud.guided-tunnel-setup.v1';

const guidedTunnelSetupStates = new Set<GuidedTunnelSetupState>([
  'not_started',
  'in_progress',
  'dismissed',
  'completed',
]);

export function isFreshTunnelSetup(tunnel: TunnelStatus): boolean {
  return !tunnelRuntimeCredentialAvailable(tunnel) && !tunnel.profileExists;
}

export function isTunnelConfigured(tunnel: TunnelStatus): boolean {
  return tunnelRuntimeCredentialAvailable(tunnel) && tunnel.profileExists;
}

export function isTunnelRunning(tunnel: TunnelStatus): boolean {
  // A managed persistent runtime intentionally survives Desktop restarts and
  // installer/update handoffs. During that detached window TunnelController may
  // report source=external even though this is the same configured lnwjud tunnel.
  // Runtime usability is therefore defined by the saved prerequisites + live
  // state, not by which process currently owns the child handle.
  return isTunnelConfigured(tunnel) && tunnel.state === 'running';
}

export interface TunnelActionActivity {
  readonly clientUpdating?: boolean;
  readonly startPending: boolean;
  readonly stopPending: boolean;
}

export interface TunnelControlAvailability {
  readonly startDisabled: boolean;
  readonly stopDisabled: boolean;
}

export function tunnelControlAvailability(
  tunnel: TunnelStatus,
  activity: TunnelActionActivity,
): TunnelControlAvailability {
  const persistentAliasMayBeActive = tunnel.persistent !== null
    && (tunnel.persistent.runtimeAliasActive === true || tunnel.persistent.state !== 'stopped');
  const runtimeMayBeActive = tunnel.state !== 'stopped' || persistentAliasMayBeActive;

  return {
    startDisabled: activity.clientUpdating === true || activity.startPending
      || activity.stopPending
      || tunnel.state === 'starting'
      || tunnel.state === 'running'
      || persistentAliasMayBeActive,
    stopDisabled: activity.stopPending || (!activity.startPending && !runtimeMayBeActive),
  };
}

export function guidedTunnelPrerequisiteSignature(tunnel: TunnelStatus): string {
  const runtime = isTunnelRunning(tunnel) ? 'running' : 'not-running';
  return `${tunnelRuntimeCredentialAvailable(tunnel) ? 'key' : 'no-key'}:${tunnel.profileExists ? 'profile' : 'no-profile'}:${runtime}`;
}

export function guidedTunnelLaunchDecision(
  tunnel: TunnelStatus,
  state: GuidedTunnelSetupState,
): GuidedTunnelLaunchDecision {
  // OAuth mode is managed by the authentication card in Settings. Never route an
  // OAuth user into the legacy Tunnel ID + Runtime API key wizard.
  if (tunnel.auth?.mode === 'oauth') return 'none';
  // Existing configured users must never be redirected back into onboarding on
  // update/reinstall/restart. The persistent runtime may still be reconciling for
  // a moment, but the saved Tunnel ID/profile + protected key are already sufficient.
  if (isTunnelConfigured(tunnel)) return 'none';
  if (state === 'dismissed') return isFreshTunnelSetup(tunnel) ? 'none' : 'resume_settings';
  if (state === 'completed') return isFreshTunnelSetup(tunnel) ? 'show_tip' : 'resume_settings';
  if (state === 'in_progress') return 'resume_settings';
  return isFreshTunnelSetup(tunnel) ? 'show_tip' : 'resume_settings';
}

export function initialGuidedTunnelStep(tunnel: TunnelStatus): GuidedTunnelStep {
  if (!tunnel.profileExists) return 'create_tunnel';
  if (!tunnelRuntimeCredentialAvailable(tunnel)) return 'save_key';
  if (isTunnelRunning(tunnel)) return 'connect_chatgpt';
  return 'start';
}

export function readGuidedTunnelSetupState(storage: Pick<Storage, 'getItem'>): GuidedTunnelSetupState {
  try {
    const value = storage.getItem(GUIDED_TUNNEL_SETUP_STORAGE_KEY);
    return guidedTunnelSetupStates.has(value as GuidedTunnelSetupState)
      ? (value as GuidedTunnelSetupState)
      : 'not_started';
  } catch {
    return 'not_started';
  }
}

export function writeGuidedTunnelSetupState(
  storage: Pick<Storage, 'setItem'>,
  state: GuidedTunnelSetupState,
): void {
  storage.setItem(GUIDED_TUNNEL_SETUP_STORAGE_KEY, state);
}

/**
 * Drop the guided-tunnel progress marker. The host profile wipe of a factory
 * reset cannot reach this webview's localStorage, and a remembered
 * `'dismissed'`/`'completed'` would hide the first-run tip on the fresh
 * install. Unavailable storage never fails the reset: onboarding just re-runs.
 */
export function clearGuidedTunnelSetupState(storage: Pick<Storage, 'removeItem'>): void {
  try {
    storage.removeItem(GUIDED_TUNNEL_SETUP_STORAGE_KEY);
  } catch {
    /* A stale marker only re-opens onboarding. */
  }
}
