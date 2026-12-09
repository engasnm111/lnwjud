import type { UpdatePhase } from '@lnwjud/ipc-contracts';

export type ErrorSource = 'general' | 'update';

/** A banner message plus the subsystem that reported it. */
export interface ErrorBannerState {
  readonly message: string;
  readonly source: ErrorSource;
}

/**
 * A failed in-app update is the only failure with a manual fallback, the
 * GitHub releases page. `UpdateStatus` outlives the failure that raised the
 * message, so the fallback follows the message's own source instead of the
 * live phase; a stale `phase: 'error'` would otherwise advertise a download
 * page next to an unrelated log, workspace or settings failure.
 */
export function releasesFallbackVisible(state: ErrorBannerState | null): boolean {
  return state?.source === 'update';
}

/**
 * `installUpdate()` publishes `phase: 'downloading'` before it starts, and
 * that phase covers the download, the up-to-60s preparation loop and the
 * staged launch wait. Treating it as "no longer installing" lets a background
 * poll reach the host update guard, which answers
 * `CONFLICT: lnwjud is preparing to update` and flashes a red boot banner, so
 * an armed handoff stays latched across it until a terminal phase arrives.
 */
export function updateHandoffActive(previous: boolean, phase: UpdatePhase): boolean {
  return phase === 'installing' || (phase === 'downloading' && previous);
}
