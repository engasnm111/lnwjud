import type { DoctorReport } from '@lnwjud/ipc-contracts';
import type { Screen } from '../shell/AppShell.js';

export const STARTUP_DOCTOR_STORAGE_KEY = 'lnwjud.startup-doctor.passed-version.v1';

export const STARTUP_CORE_CHECK_IDS = ['os', 'database', 'executable_ripgrep', 'mcp-port'] as const;
export function startupDoctorCorePassed(report: Pick<DoctorReport, 'checks'>): boolean {
  const expected = report.checks.some(({ id }) => id === 'native_search')
    ? ['os', 'database', 'native_search', 'mcp-port']
    : STARTUP_CORE_CHECK_IDS;
  return expected.every((id) => {
    const matches = report.checks.filter((check) => check.id === id);
    const check = matches[0];
    return matches.length === 1 && check !== undefined
      && check.required && check.status !== 'fail' && check.status !== 'unknown';
  });
}

export function startupDoctorRequired(storage: Pick<Storage, 'getItem'> | null, appVersion: string): boolean {
  if (storage === null || appVersion.trim().length === 0) return true;
  try {
    return storage.getItem(STARTUP_DOCTOR_STORAGE_KEY) !== appVersion;
  } catch {
    return true;
  }
}

export type StartupDoctorOperation = 'runDoctor' | 'getToolCatalog' | 'recheckToolCatalog';

export class StartupDoctorRequestError extends Error {
  constructor(readonly operation: StartupDoctorOperation, cause: unknown) {
    const detail = cause instanceof Error && cause.message.trim().length > 0
      ? cause.message : 'Startup Doctor request failed';
    super(detail + ' [startup:' + operation + ']', { cause });
  }
}

export async function startupDoctorRequest<T>(operation: StartupDoctorOperation, invoke: () => Promise<T>): Promise<T> {
  try {
    return await invoke();
  } catch (cause: unknown) {
    throw new StartupDoctorRequestError(operation, cause);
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
