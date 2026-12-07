/* global process */
import { readFile } from 'node:fs/promises';
import path from 'node:path';

const root = path.resolve(import.meta.dirname, '..');
const readJson = async (relativePath) => JSON.parse(await readFile(path.join(root, relativePath), 'utf8'));
const [scope, packageJson, updateTrust] = await Promise.all([
  readJson('config/release-scope.json'),
  readJson('package.json'),
  readJson('config/update-release-policy.json'),
]);
const expected = ['win32-x64', 'darwin-arm64', 'darwin-x64', 'linux-x64', 'linux-arm64'];
if (scope.schemaVersion !== 1
  || scope.version !== packageJson.version
  || scope.installationMode !== 'in-app'
  || scope.automaticUpdaterEnabled !== false
  || JSON.stringify(scope.targets) !== JSON.stringify(expected)
  || JSON.stringify(scope.deferredTargets) !== '[]') {
  throw new Error('RELEASE_SCOPE_INVALID: current-version release must include every supported native target');
}
if (updateTrust.protocol !== 1
  || !Array.isArray(updateTrust.roots) || updateTrust.roots.length === 0
  || !Array.isArray(updateTrust.authorities)
  || updateTrust.authorities.some((authority) => authority?.repository !== 'https://github.com/engasnm111/lnwjud'
    || authority?.ref !== 'refs/heads/main')) {
  throw new Error('RELEASE_SCOPE_INVALID: update trust roots must stay pinned to this repository and main');
}
const native = Number(packageJson.version.split('.')[0]) >= 6;
if (native) {
  const [renderer, desktop, worker] = await Promise.all([
    readFile(path.join(root, 'apps/desktop/src/renderer/native-desktop-api.ts'), 'utf8'),
    readFile(path.join(root, 'native/desktop/src/main.rs'), 'utf8'),
    readFile(path.join(root, 'native/runtime/src/app_update_windows.rs'), 'utf8'),
  ]);
  // This source wiring gate complements (never substitutes for) installed
  // acceptance of the exact production packages. Scheduled checks must not
  // install updates; only an explicit operator action enters the install path.
  const backgroundCheck = renderer.split('function scheduleAppChecks(startup: boolean): void {')[1]
    ?.split('const logListeners =')[0];
  const checkForUpdatesBody = renderer.split('checkForUpdates: async () => {')[1]
    ?.split('getInstallActivity:')[0];
  if (!backgroundCheck?.includes('void checkAppRelease(current).finally(')
    || /installNativeUpdate|installAppUpdate|checkForUpdates/.test(backgroundCheck)
    || !checkForUpdatesBody
    || /installNativeUpdate|installAppUpdate/.test(checkForUpdatesBody)
    || !renderer.includes("if (previous?.mode !== 'platform' || previous.phase !== 'available' || previous.availableVersion === null)")
    || !renderer.includes("('installAppUpdate', { version })")
    || !desktop.includes('args.profile.isolated_root().is_none() && app_updates::windows::supported()')
    || !desktop.includes('args.profile.isolated_root().is_none() && app_updates::appimage::supported()')
    || !desktop.includes('app_updates::appimage::stage(&version, progress)')
    || !desktop.includes('if !desktop.automatic_update_supported {')
    || !desktop.includes('app_updates::windows::stage(&version, |percent|')
    || !desktop.includes('quit_for_update(window.app_handle(), marker);')
    || !worker.includes('if verified_active_slot(&root, env!("CARGO_PKG_VERSION"))? != previous {')
    || !worker.includes('if !same_package(&latest, &manifest.package) {')
    || !worker.includes('silent_setup(&package, &manifest.root)?;')) {
    throw new Error('RELEASE_SCOPE_INVALID: native updater must require an installed operator-selected update and keep background checks non-installing');
  }
} else {
  const main = await readFile(path.join(root, 'apps/desktop/src/main/main.ts'), 'utf8');
  if (!main.includes('function operatorUpdateInstallAvailable(): boolean {')
    || !main.includes('autoUpdater.autoDownload = operatorUpdateInstallAvailable() &&')
    || !main.includes("if (!operatorUpdateInstallAvailable() || currentUpdateStatus.phase !== 'ready'")
    || !main.includes("if (!operatorUpdateInstallAvailable() || currentUpdateStatus.phase !== 'installing'")
    || !main.includes('autoUpdater.autoInstallOnAppQuit = false;')) {
    throw new Error('RELEASE_SCOPE_INVALID: Desktop must gate installation on a packaged operator confirmation and keep zero-click installation off');
  }
}
const workflow = await readFile(path.join(root, '.github/workflows/release.yml'), 'utf8');
if (workflow.includes('signed-update-e2e-') || expected.some((target) => {
  const [platform, arch] = target.split('-');
  const artifact = platform === 'win32' ? 'windows-release' : `native-${target}`;
  return !workflow.includes(`${target}|${artifact}-$sha`) || !workflow.includes(`${target}|${platform}|${arch}`);
})) {
  throw new Error('RELEASE_SCOPE_INVALID: release workflow contradicts the supported target policy');
}
process.stdout.write(`RELEASE_SCOPE_VERIFIED v${packageJson.version} Windows x64 + macOS and Linux x64/arm64, operator-confirmed platform updates\n`);
