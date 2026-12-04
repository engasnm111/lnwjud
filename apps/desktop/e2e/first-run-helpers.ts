import { expect, type Page } from '@playwright/test';
import { STARTUP_CORE_CHECK_IDS } from '../src/renderer/features/onboarding/startup-doctor-state.js';

const HOME_HEADING = /^(ศูนย์ควบคุม Agent|Agent Control Center)$/;
const HOME_NAV = /^(หน้าหลัก|Home)$/;
const SET_UP_LATER = /^(ไว้ทีหลัง|Set up later)$/;
const RUN_DOCTOR = /^(รัน Doctor|Run doctor)$/;
const STARTUP_DOCTOR_STORAGE_KEY = 'lnwjud.startup-doctor.passed-version.v1';
const GUIDED_TUNNEL_STORAGE_KEY = 'lnwjud.guided-tunnel-setup.v1';

/**
 * Settles the real first-run state machine instead of assuming a render order.
 * Startup Doctor may render before the onboarding effect, especially in packaged
 * builds, so this synchronizes on the persisted app-version marker first and
 * only then dismisses whichever onboarding surface the renderer actually chose.
 */
export async function settleFirstRunAndOpenHome(page: Page): Promise<void> {
  const tipDialog = page.getByRole('dialog', { name: /ตั้งค่า ChatGPT ให้ใช้ lnwjud|Set up ChatGPT to use lnwjud/ });
  const guidedSetup = page.getByTestId('guided-tunnel-setup');
  const homeHeading = page.getByRole('heading', { name: HOME_HEADING });
  const doctorHeading = page.getByRole('heading', { name: 'Doctor', exact: true });

  await expect.poll(async () => (
    await tipDialog.isVisible()
    || await guidedSetup.isVisible()
    || await homeHeading.isVisible()
    || await doctorHeading.isVisible()
  ), { timeout: 30_000, intervals: [100, 250, 500] }).toBe(true);

  // The home screen can render before the asynchronous startup Doctor decides
  // whether to redirect. Observe that decision throughout the wait, not only
  // once immediately after the initial screen becomes visible.
  let recoveryStarted = false;
  try {
    await expect.poll(async () => {
      const passed = await page.evaluate(async (key) => {
        const dashboard = await window.lnwjud.getDashboard();
        return window.localStorage.getItem(key) === dashboard.appVersion;
      }, STARTUP_DOCTOR_STORAGE_KEY);
      if (passed) return true;
      if (!recoveryStarted && await doctorHeading.isVisible() && (await startupCoreFailures(page)).length === 0) {
        recoveryStarted = true;
        // Exercise the actual UI recovery, never seed the passed marker.
        await page.getByRole('button', { name: RUN_DOCTOR }).click({ timeout: 5_000 });
      }
      return false;
    }, { timeout: 30_000, intervals: [100, 250, 500] }).toBe(true);
  } catch (cause: unknown) {
    throw new Error(`Startup Doctor did not persist acceptance: ${JSON.stringify(await startupCoreFailures(page))}`, { cause });
  }

  // Once Startup Doctor is accepted, wait for the onboarding effect itself to
  // make a decision. A fresh, unconfigured install must actually surface Tips;
  // configured/dismissed installs can legitimately proceed without a dialog.
  await expect.poll(async () => {
    if (await tipDialog.isVisible() || await guidedSetup.isVisible()) return true;
    return page.evaluate(async (guidedKey) => {
      const dashboard = await window.lnwjud.getDashboard();
      const state = window.localStorage.getItem(guidedKey);
      const configured = dashboard.tunnel.profileExists
        || dashboard.tunnel.hasApiKey
        || dashboard.tunnel.auth?.mode === 'oauth';
      return configured || state === 'dismissed';
    }, GUIDED_TUNNEL_STORAGE_KEY);
  }, { timeout: 30_000, intervals: [100, 250, 500] }).toBe(true);

  if (await tipDialog.isVisible()) {
    await tipDialog.getByRole('button', { name: SET_UP_LATER }).click({ timeout: 30_000 });
    await expect(tipDialog).toBeHidden();
  }

  if (await guidedSetup.isVisible()) {
    await guidedSetup.getByRole('button', { name: SET_UP_LATER }).click({ timeout: 30_000 });
    await expect(guidedSetup).toBeHidden();
  }

  if (!await homeHeading.isVisible()) {
    await page.getByRole('button', { name: HOME_NAV }).click({ timeout: 30_000 });
  }
  await expect(homeHeading).toBeVisible({ timeout: 30_000 });
  await expect(tipDialog).toBeHidden();
  await expect(guidedSetup).toBeHidden();
}

async function startupCoreFailures(page: Page): Promise<readonly {
  readonly id: string;
  readonly status: string;
  readonly message: string;
  readonly detail?: string;
  readonly durationMs: number;
}[]> {
  return page.evaluate(async (requiredIds) => {
    const coreIds = new Set(requiredIds);
    const { doctor: report } = await window.lnwjud.recheckToolCatalog({ locale: 'en', requirementIds: requiredIds });
    return [...coreIds].flatMap((id) => {
      const check = report.checks.find((item) => item.id === id);
      if (check === undefined) return [{ id, status: 'missing', message: 'Required core check is missing', durationMs: 0 }];
      if (check.required && check.status !== 'fail' && check.status !== 'unknown') return [];
      return [{ id, status: check.status, message: check.message,
        ...(check.detail === undefined ? {} : { detail: check.detail }), durationMs: check.durationMs }];
    });
  }, [...STARTUP_CORE_CHECK_IDS]);
}
