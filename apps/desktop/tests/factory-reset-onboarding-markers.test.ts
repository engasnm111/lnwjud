import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import {
  GUIDED_TUNNEL_SETUP_STORAGE_KEY,
  clearGuidedTunnelSetupState,
} from '../src/renderer/features/onboarding/guided-tunnel-setup-state.js';
import {
  STARTUP_DOCTOR_STORAGE_KEY,
  clearStartupDoctorPassed,
} from '../src/renderer/features/onboarding/startup-doctor-state.js';

const APP_SOURCE = path.resolve(import.meta.dirname, '..', 'src', 'renderer', 'App.tsx');

/** Web Storage is only touched through these two methods in this path. */
class FakeStorage {
  readonly store = new Map<string, string>();

  removeItem(key: string): void {
    this.store.delete(key);
  }
}

function filledStorage(): FakeStorage {
  const storage = new FakeStorage();
  storage.store.set(STARTUP_DOCTOR_STORAGE_KEY, '6.0.3');
  storage.store.set(GUIDED_TUNNEL_SETUP_STORAGE_KEY, 'dismissed');
  storage.store.set('unrelated', 'keep');
  return storage;
}

describe('factory reset onboarding markers', () => {
  it('drops the startup-doctor version marker so the fresh install runs Doctor', () => {
    const storage = filledStorage();
    clearStartupDoctorPassed(storage);
    expect(storage.store.has(STARTUP_DOCTOR_STORAGE_KEY)).toBe(false);
    expect(storage.store.get(GUIDED_TUNNEL_SETUP_STORAGE_KEY)).toBe('dismissed');
    expect(storage.store.get('unrelated')).toBe('keep');
  });

  it('drops a remembered guided-tunnel state so first-run onboarding can open', () => {
    const storage = filledStorage();
    clearGuidedTunnelSetupState(storage);
    expect(storage.store.has(GUIDED_TUNNEL_SETUP_STORAGE_KEY)).toBe(false);
    expect(storage.store.get(STARTUP_DOCTOR_STORAGE_KEY)).toBe('6.0.3');
  });

  it('never throws when storage refuses the removal', () => {
    const refusing = {
      removeItem: (): void => {
        throw new Error('SecurityError: storage is not available');
      },
    };
    expect(() => clearStartupDoctorPassed(refusing)).not.toThrow();
    expect(() => clearGuidedTunnelSetupState(refusing)).not.toThrow();
  });

  it('clears both markers only after the host accepted the reset', async () => {
    const source = await readFile(APP_SOURCE, 'utf8');
    const hostCall = source.indexOf('const result = await window.lnwjud.factoryReset();');
    const acceptedGate = source.indexOf('if (result.accepted) {');
    const doctorClear = source.indexOf('clearStartupDoctorPassed(window.localStorage);');
    const tunnelClear = source.indexOf('clearGuidedTunnelSetupState(window.localStorage);');

    expect(hostCall).toBeGreaterThan(-1);
    expect(acceptedGate).toBeGreaterThan(hostCall);
    expect(doctorClear).toBeGreaterThan(acceptedGate);
    expect(tunnelClear).toBeGreaterThan(acceptedGate);
    // One call each: a cancelled reset must leave both markers untouched.
    expect(source.split('clearStartupDoctorPassed(window.localStorage);').length - 1).toBe(1);
    expect(source.split('clearGuidedTunnelSetupState(window.localStorage);').length - 1).toBe(1);
  });
});
