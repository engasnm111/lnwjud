import type { DoctorReport } from '@lnwjud/ipc-contracts';
import type { Screen } from '../shell/AppShell.js';

export const STARTUP_DOCTOR_STORAGE_KEY = 'lnwjud.startup-doctor.passed-version.v1';

export const STARTUP_CORE_CHECK_IDS = ['os', 'database', 'executable_ripgrep', 'mcp-port'] as const;
const startupCoreCheckIdSet = new Set<string>(STARTUP_CORE_CHECK_IDS);

export function startupDoctorCorePassed(report: Pick<DoctorReport, 'checks'>): boolean {
  if (report.checks.some(({ id }) => id === 'native_search')) {
    const expected = ['os', 'database', 'native_search', 'mcp-port'];
    return expected.every((id) => report.checks.some((check) => check.id === id
      && check.required && check.status !== 'fail' && check.status !== 'unknown'));
  }
  const coreChecks = report.checks.filter((check) => startupCoreCheckIdSet.has(check.id));
  return coreChecks.length === STARTUP_CORE_CHECK_IDS.length
    && coreChecks.every((check) => check.required && check.status !== 'fail' && check.status !== 'unknown');
}

export function startupDoctorRequired(storage: Pick<Storage, 'getItem'>, appVersion: string): boolean {
  if (appVersion.trim().length === 0) return true;
  try {
    return storage.getItem(STARTUP_DOCTOR_STORAGE_KEY) !== appVersion;
  } catch {
    return true;
  }
}

export function markStartupDoctorPassed(storage: Pick<Storage, 'setItem'>, appVersion: string): void {
  if (appVersion.trim().length === 0) return;
  storage.setItem(STARTUP_DOCTOR_STORAGE_KEY, appVersion);
}

/**
 * Drop the "this version already passed" marker. A factory reset wipes the
 * host profile but not this webview's localStorage, so without this the fresh
 * install on the same version skips Startup Doctor entirely.
 */
export function clearStartupDoctorPassed(storage: Pick<Storage, 'removeItem'>): void {
  try {
    storage.removeItem(STARTUP_DOCTOR_STORAGE_KEY);
  } catch {
    /* Unavailable storage only means the Doctor re-runs: never fail the reset. */
  }
}

export function startupDoctorNavigationTarget(_ready: boolean, requested: Screen): Screen {
  return requested;
}
