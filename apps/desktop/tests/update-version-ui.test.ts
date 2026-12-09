import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import { OperatorUpdateIntent, UpdateStatusEventRevision } from '../src/renderer/operator-update-intent.js';
import { findPlatformReleaseDownload } from '../src/main/platform-release-update.js';

describe('titlebar update notification', () => {
  it('keeps the Windows one-click chain out of standard platform updates', () => {
    for (const mode of ['platform', 'download'] as const) {
      const intent = new OperatorUpdateIntent();
      expect(intent.start()).toBe(true);
      expect(intent.onStatus({ phase: 'available', mode })).toBe('none');
      expect(intent.onStatus({ phase: 'ready', canInstall: true, mode })).toBe('none');
      expect(intent.start()).toBe(true);
    }
  });

  it('relaunches the installed AppImage after Desktop shutdown rather than starting it during package replacement', async () => {
    const main = await readFile(path.resolve(import.meta.dirname, '../src/main/main.ts'), 'utf8');
    const appImage = main.slice(main.indexOf("if (updaterDistribution === 'linux-appimage') {"), main.indexOf('if (desktopShutdownCoordinator === null)'));
    const close = main.slice(main.indexOf('function handleDesktopBeforeQuit('), main.indexOf('function configureDesktopSessionDiagnostics('));
    expect(appImage).toContain("nativeElectronAutoUpdater.once('before-quit-for-update', onInstallAccepted)");
    expect(appImage).toContain('autoUpdater.quitAndInstall(true, false)');
    expect(close).toMatch(/coordinator\.requestQuit\(\(\) => \{\s+relaunchInstalledAppImage\(\)/);
    expect(close).toContain('app.relaunch({ execPath: executable })');
  });

  it.each(['dmg', 'deb'] as const)('offers only a newer published official %s for the exact architecture', (extension) => {
    const name = `lnwjud-5.10.0-arm64.${extension}`;
    const url = `https://github.com/engasnm111/lnwjud/releases/download/v5.10.0/${name}`;
    const asset = { name, browser_download_url: url, state: 'uploaded', size: 42 };
    const release = { tag_name: 'v5.10.0', draft: false, prerelease: false, assets: [asset] };
    expect(findPlatformReleaseDownload(release, '5.9.5', 'arm64', extension)).toEqual({ version: '5.10.0', url });
    expect(findPlatformReleaseDownload(release, '5.10.0', 'arm64', extension)).toBeNull();
    expect(findPlatformReleaseDownload(release, '5.11.0', 'arm64', extension)).toBeNull();
    expect(findPlatformReleaseDownload(release, '5.9.5', 'x64', extension)).toBeNull();
    expect(findPlatformReleaseDownload({ ...release, prerelease: true }, '5.9.5', 'arm64', extension)).toBeNull();
    expect(findPlatformReleaseDownload({ ...release, assets: [{ ...asset, browser_download_url: 'https://example.invalid/update' }] },
      '5.9.5', 'arm64', extension)).toBeNull();
  });

  it('offers the newer official Windows x64 Setup as a download', () => {
    const name = 'lnwjud-Setup-6.0.1.exe';
    const url = `https://github.com/engasnm111/lnwjud/releases/download/v6.0.1/${name}`;
    const asset = { name, browser_download_url: url, state: 'uploaded', size: 42 };
    const release = { tag_name: 'v6.0.1', draft: false, prerelease: false, assets: [asset] };
    expect(findPlatformReleaseDownload(release, '6.0.0', 'x64', 'exe')).toEqual({ version: '6.0.1', url });
    expect(findPlatformReleaseDownload(release, '6.0.1', 'x64', 'exe')).toBeNull();
    expect(findPlatformReleaseDownload(release, '6.0.0', 'arm64', 'exe')).toBeNull();
    expect(findPlatformReleaseDownload({ ...release, assets: [{ ...asset, name: 'lnwjud-Portable-6.0.1.exe' }] },
      '6.0.0', 'x64', 'exe')).toBeNull();
  });

  it('ignores a second titlebar click while update intent is pending and never installs from ordinary status events', () => {
    const intent = new OperatorUpdateIntent();
    expect(intent.onStatus({ phase: 'ready' })).toBe('none');
    expect(intent.start()).toBe(true);
    expect(intent.onStatus({ phase: 'checking' })).toBe('none');
    expect(intent.onStatus({ phase: 'available' })).toBe('request-download');
    expect(intent.start()).toBe(false);
    expect(intent.onStatus({ phase: 'available' })).toBe('none');
    expect(intent.onStatus({ phase: 'downloading' })).toBe('none');
    expect(intent.onStatus({ phase: 'ready', canInstall: true })).toBe('confirm-install');
    expect(intent.onStatus({ phase: 'ready' })).toBe('none');
    intent.start();
    expect(intent.onStatus({ phase: 'unavailable' })).toBe('none');
    expect(intent.onStatus({ phase: 'ready' })).toBe('none');
    intent.start();
    expect(intent.onStatus({ phase: 'error' })).toBe('none');
    expect(intent.onStatus({ phase: 'ready' })).toBe('none');
  });

  it('never requests native installation without verified canInstall permission', () => {
    const intent = new OperatorUpdateIntent();
    expect(intent.start()).toBe(true);
    expect(intent.onStatus({ phase: 'available' })).toBe('request-download');
    expect(intent.onStatus({ phase: 'ready', canInstall: false })).toBe('none');
    expect(intent.start()).toBe(true);
    intent.cancel();
  });

  it('allows a fresh user-initiated check after an unavailable native download declines the offered update', () => {
    const intent = new OperatorUpdateIntent();
    expect(intent.start()).toBe(true);
    expect(intent.onStatus({ phase: 'available' })).toBe('request-download');
    expect(intent.onStatus({ phase: 'unavailable' })).toBe('none');
    expect(intent.start()).toBe(true);
    intent.cancel();
  });

  it('allows another click when updater initialization returned idle without starting a check', () => {
    const intent = new OperatorUpdateIntent();
    expect(intent.start()).toBe(true);
    expect(intent.onStatus({ phase: 'idle' })).toBe('none');
    expect(intent.start()).toBe(true);
    expect(intent.onStatus({ phase: 'checking' })).toBe('none');
    expect(intent.onStatus({ phase: 'available' })).toBe('request-download');
  });

  it('rejects stale check replies and failures without cancelling a newer attempt', () => {
    const intent = new OperatorUpdateIntent();
    const revisions = new UpdateStatusEventRevision();
    expect(intent.start()).toBe(true);
    const attempt = intent.currentAttempt();
    const request = revisions.capture();
    revisions.event('checking');
    expect(revisions.isCurrent(request)).toBe(false);
    expect(revisions.isCurrentFailure(request)).toBe(true);
    revisions.event('available');
    expect(intent.onStatus({ phase: 'available' })).toBe('request-download');
    expect(revisions.isCurrentFailure(request)).toBe(false);
    intent.onStatus({ phase: 'unavailable' });
    expect(intent.start()).toBe(true);
    expect(intent.isCurrentAttempt(attempt)).toBe(false);
  });

  it('gates in-app installation on a packaged operator confirmation while zero-click stays off', async () => {
    const main = await readFile(path.resolve(import.meta.dirname, '../src/main/main.ts'), 'utf8');
    expect(main).not.toContain('MANUAL_RELEASE_ONLY');
    // The native zero-click authority is still probed and logged, but it can never
    // stand in for the operator-confirmed install path.
    expect(main).toContain('verifiedAutomaticUpdateAuthority = hasVerifiedAutomaticUpdateAuthority(authority)');
    expect(main).toContain('function operatorUpdateInstallAvailable(): boolean {');
    expect(main).toContain('autoUpdater.autoDownload = operatorUpdateInstallAvailable() && desktopUserSettings.updateAutoDownload');
    expect(main).toContain('autoUpdater.autoDownload = operatorUpdateInstallAvailable() && settings.updateAutoDownload');
    expect(main).toContain('autoUpdater.autoInstallOnAppQuit = false;');
    expect(main).toContain("if (!operatorUpdateInstallAvailable() || currentUpdateStatus.phase !== 'ready'");
    expect(main).toContain("if (!operatorUpdateInstallAvailable() || currentUpdateStatus.phase !== 'installing'");
    expect(main).toContain('const accepted = await consent.requestInstall();');
    expect(main).toContain("return patchUpdateStatus({ phase: 'unavailable', message: messages.updaterUnavailableTransactionAuthority, canInstall: false });");
    expect(main).toContain('autoUpdater.checkForUpdates()');
    const downloadedHandler = main.slice(main.indexOf("autoUpdater.on('update-downloaded', async (info) => {"), main.indexOf("autoUpdater.on('error', (err) => {"));
    expect(downloadedHandler).toContain('if (!operatorUpdateInstallAvailable()) {');
    expect(downloadedHandler.indexOf('if (!operatorUpdateInstallAvailable()) {')).toBeLessThan(downloadedHandler.indexOf("phase: 'ready'"));
    expect(downloadedHandler).toContain("phase: 'unavailable'");
    const initializer = main.slice(main.indexOf('async function initAutoUpdater('));
    const authority = initializer.indexOf('verifiedAutomaticUpdateAuthority = hasVerifiedAutomaticUpdateAuthority(authority)');
    const configured = initializer.indexOf('configureUpdaterForPlatform(autoUpdater, updaterDistribution)');
    expect(authority).toBeGreaterThan(0);
    expect(configured).toBeGreaterThan(authority);
    expect(initializer.slice(authority, configured)).not.toContain('return;');
  });

  it('uses the top-left badge as the only update action with one later install confirmation', async () => {
    const root = path.resolve(import.meta.dirname, '..');
    const app = await readFile(path.join(root, 'src/renderer/App.tsx'), 'utf8');
    const settings = await readFile(path.join(root, 'src/renderer/features/settings/SettingsPage.tsx'), 'utf8');
    const userConfig = await readFile(path.join(root, 'src/renderer/features/settings/UserConfigPanel.tsx'), 'utf8');
    const action = app.slice(app.indexOf('async function handleUpdateAction()'), app.indexOf('async function addWorkspace('));
    expect(action).toContain('if (!operatorUpdateIntentRef.current.start()) return;');
    expect(action).toContain('const status = await window.lnwjud.checkForUpdates();');
    expect(action).toContain('advanceOperatorUpdate(status);');
    expect(app).toContain("if (action === 'request-download')");
    expect(app).toContain("else if (action === 'confirm-install')");
    expect(app).not.toContain('onTestNativeUpdate=');
    expect(settings).not.toContain('onTestNativeUpdate');
    expect(userConfig).not.toContain('manualUpdateAction');
    expect(userConfig).not.toContain('testNativeUpdate()');
  });

  it('turns the top-left version chip into an update action with visual states', async () => {
    const root = path.resolve(import.meta.dirname, '..');
    const shell = await readFile(path.join(root, 'src', 'renderer', 'features', 'shell', 'AppShell.tsx'), 'utf8');
    const app = await readFile(path.join(root, 'src', 'renderer', 'App.tsx'), 'utf8');
    const main = await readFile(path.join(root, 'src', 'main', 'main.ts'), 'utf8');


    expect(shell).toContain("className={`titlebar-version update-${props.updateStatus?.phase ?? 'idle'}`}");
    expect(shell).toContain('onClick={props.onUpdateAction}');
    expect(shell).toContain("status.phase === 'ready'");
    expect(shell).toContain("status.phase === 'downloading'");
    expect(app).toContain('window.lnwjud.onUpdateStatus');
    expect(app).toContain('window.lnwjud.installUpdate()');
    expect(app).toContain("t('shell.confirmInstallUpdate'");
    expect(app).toContain("openExternalSetupPage('lnwjud_releases')");
    // The fallback label lives with the banner that renders it; App.tsx only
    // supplies the action and reports a failed browser open.
    const banner = await readFile(path.join(root, 'src', 'renderer', 'features', 'shell', 'ErrorBanner.tsx'), 'utf8');
    expect(banner).toContain("t('shell.openReleasesFallback')");
    expect(app).toContain('onOpenReleases={openReleasesPage}');
    expect(app).toContain("void openExternalSetupPage('lnwjud_releases').catch(");
    expect(app).toContain("updateStatus?.phase === 'installing'");
    expect(app).toContain('updateInstallTransitionRef.current');
    expect(app).toContain('await refreshQueue.current.run(reconcileDashboard);');
    expect(main).toContain('new UpdateInstallConsentController');
    expect(main).toContain('messages.updaterInstallConfirmMessage(version)');
    expect(main).toContain('currentDownloadedUpdateOffer: DownloadedUpdateOffer | null = null');
    expect(main).toContain('return services.stopTunnelFromUser();');
    expect(main).toContain('const status = await runtime.pauseTunnelForUpdate();');
    const installFlowStart = main.indexOf('async function installDownloadedUpdate');
    const installFlowEnd = main.indexOf('function initAutoUpdater', installFlowStart);
    const installFlow = main.slice(installFlowStart, installFlowEnd);
    const drainIndex = installFlow.indexOf('await desktopIpcDrainBarrier.beginDrain()');
    const tunnelStopIndex = installFlow.indexOf('await stopTunnelForUpdateInstall(runtime)');
    const backupHandoffIndex = installFlow.indexOf('await installAfterPreUpdateBackup(');
    const installerIndex = installFlow.indexOf('installWindowsUpdate(autoUpdater)');
    expect(drainIndex).toBeGreaterThanOrEqual(0);
    expect(tunnelStopIndex).toBeGreaterThan(drainIndex);
    expect(backupHandoffIndex).toBeGreaterThan(tunnelStopIndex);
    expect(installFlow.slice(backupHandoffIndex, installerIndex)).toContain("() => runtime.createBackup('pre-update')");
    expect(installerIndex).toBeGreaterThan(backupHandoffIndex);
    expect(installFlow).toContain('launchPortableReplacement(prepared)');
    expect(main).toContain('usesElectronUpdaterInstall(updaterDistribution)');
    expect(main).toContain("currentUpdateStatus.phase === 'installing'");
    expect(main).toContain("phase: 'ready'");

  });

  it('blocks the whole app behind one installation/update progress surface for every lnwjud-owned machine installer', async () => {
    const root = path.resolve(import.meta.dirname, '..');
    const app = await readFile(path.join(root, 'src', 'renderer', 'App.tsx'), 'utf8');
    const preload = await readFile(path.join(root, 'src', 'preload', 'index.ts'), 'utf8');
    const main = await readFile(path.join(root, 'src', 'main', 'main.ts'), 'utf8');
    const desktopServices = await readFile(path.join(root, 'src', 'main', 'desktop-services.ts'), 'utf8');

    const contracts = await readFile(path.resolve(root, '..', '..', 'packages', 'ipc-contracts', 'src', 'index.ts'), 'utf8');

    expect(contracts).toContain("getInstallActivity: 'lnwjud:get-install-activity'");
    expect(contracts).toContain("installActivity: 'lnwjud:event:install-activity'");
    expect(contracts).toContain("'app_update' | 'ngrok' | 'pdf_provider'");
    expect(preload).toContain('onInstallActivity');
    expect(app).toContain('window.lnwjud.onInstallActivity');
    expect(app).toContain('let eventSeen = false');
    expect(app).toContain('if (!disposed && !eventSeen) setInstallActivity(snapshot)');
    expect(app).toContain('eventSeen = true');
    expect(app).toContain('<GlobalInstallProgressModal');
    expect(app).toContain('inert={installBusy ? true : undefined}');
    expect(desktopServices).toContain("phase: 'preparing', progressPercent: null, message");
    expect(desktopServices).toContain("withInstallActivity('ngrok'");
    expect(desktopServices).toContain("withInstallActivity('pdf_provider'");
    expect(main).toContain("kind: 'app_update'");

  });
});
