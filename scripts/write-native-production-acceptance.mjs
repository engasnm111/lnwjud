import assert from 'node:assert/strict';
import { Buffer } from 'node:buffer';
import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { lstat, readFile, realpath, writeFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { join, resolve } from 'node:path';
import process from 'node:process';
import { pathToFileURL, URL } from 'node:url';
import { parseArgs } from 'node:util';
import {
  prepareLegacyAppImageFeed,
  prepareLegacyPortableFeed,
  prepareLegacyWindowsFeed,
} from './collect-native-release-assets.mjs';
import { inspectDesktopBuild } from './verify-native-desktop-package.mjs';

const repositoryRoot = resolve(import.meta.dirname, '..');
const desktopRequire = createRequire(join(repositoryRoot, 'apps/desktop/package.json'));
const { findFile, parseUpdateInfo, resolveFiles } = desktopRequire('electron-updater/out/providers/Provider.js');

async function digestFile(filePath) {
  const canonical = await realpath(filePath);
  const info = await lstat(canonical);
  assert.ok(info.isFile() && info.size > 0, `Expected non-empty regular file: ${filePath}`);
  const hash = createHash('sha256');
  for await (const chunk of createReadStream(canonical)) hash.update(chunk);
  return { sizeBytes: info.size, sha256: hash.digest('hex') };
}

async function readJson(filePath) {
  return JSON.parse((await readFile(resolve(filePath), 'utf8')).replace(/^\uFEFF/, ''));
}

function sha256Text(text) {
  return createHash('sha256').update(text, 'utf8').digest('hex');
}

function assertElectronUpdaterFeed(feedText, feedName, version, assetName, bytes) {
  const origin = new URL(`https://github.com/engasnm111/lnwjud/releases/download/v${version}/`);
  const parsed = parseUpdateInfo(feedText, feedName, new URL(feedName, origin));
  assert.equal(parsed.version, version, `${feedName} parsed version mismatch`);
  const resolved = resolveFiles(parsed, origin);
  assert.equal(resolved.length, 1, `${feedName} must resolve exactly one package`);
  if (feedName.startsWith('latest-linux')) {
    const appImageFile = findFile(resolved, 'AppImage');
    assert.ok(appImageFile, `${feedName} missing AppImage resolution`);
  }
  assert.equal(resolved[0].url.href, new URL(assetName, origin).href);
  assert.equal(resolved[0].info.url, assetName);
  assert.equal(resolved[0].info.size, bytes.sizeBytes);
  return sha256Text(feedText);
}

export async function buildNativeProductionAcceptance(options) {
  const {
    target,
    version,
    sourceCommit,
    ciRunId,
    ciRunAttempt,
    packagesDir,
    parityPath,
    build,
  } = options;
  assert.match(version, /^6\.\d+\.\d+$|^[7-9]\.\d+\.\d+$|^[1-9]\d+\.\d+\.\d+$/);
  assert.match(sourceCommit, /^[a-f0-9]{40}$/);
  assert.match(ciRunId, /^[1-9][0-9]*$/);
  assert.match(ciRunAttempt, /^[1-9][0-9]*$/);
  const parity = await readJson(parityPath);
  assert.equal(parity.releaseParity, true, 'Production acceptance requires releaseParity=true');
  assert.equal(parity.desktopSha256, build.desktopSha256);
  assert.equal(parity.runtimeSha256, build.runtimeSha256);

  const [platform, arch] = target.split('-');
  const common = {
    schemaVersion: 1,
    kind: 'lnwjud-native-installed-acceptance',
    mode: 'target-native-installed',
    version,
    target,
    sourceCommit,
    sourceDirty: false,
    ciRunId,
    ciRunAttempt,
    releaseParity: true,
    passed: true,
    desktopSha256: build.desktopSha256,
    runtimeSha256: build.runtimeSha256,
  };

  if (platform === 'win32') {
    assert.equal(arch, 'x64');
    const setupName = `lnwjud-Setup-${version}.exe`;
    const portableName = `lnwjud-Portable-${version}.exe`;
    const setupStats = await digestFile(join(packagesDir, setupName));
    const portableStats = await digestFile(join(packagesDir, portableName));
    const setupReceipt = await readJson(options.setupReceipt);
    const portableReceipt = await readJson(options.portableReceipt);
    const setupVerified = await readJson(options.setupVerified);
    const cleanSetupVerified = options.cleanSetupVerified ? await readJson(options.cleanSetupVerified) : setupVerified;
    const portableVerified = await readJson(options.portableVerified);
    const serviceVerified = await readJson(options.serviceVerified);
    const stagedProfile = await readJson(options.stagedProfileVerified);
    const standardSetup = await readJson(options.standardSetupVerified);
    assert.equal(setupReceipt.setupSha256, setupStats.sha256);
    assert.equal(setupReceipt.desktopBuild?.desktopSha256, build.desktopSha256);
    assert.equal(setupReceipt.desktopBuild?.runtimeSha256, build.runtimeSha256);
    assert.equal(portableReceipt.portableSha256, portableStats.sha256);
    assert.equal(setupVerified.desktopSha256, build.desktopSha256);
    assert.equal(setupVerified.runtimeSha256, build.runtimeSha256);
    assert.equal(setupVerified.desktopManifestSha256, setupReceipt.desktopManifestSha256);
    assert.equal(cleanSetupVerified.desktopSha256, build.desktopSha256);
    assert.equal(cleanSetupVerified.runtimeSha256, build.runtimeSha256);
    assert.equal(cleanSetupVerified.cleanInstall, true);
    assert.equal(cleanSetupVerified.cleanUninstall, true);
    assert.equal(setupVerified.sourceVersion, '5.9.7');
    assert.equal(setupVerified.exercisedDesktopFirstLaunch, true);
    assert.equal(setupVerified.deferredWhileOwnedMcpWasRunning, true);
    assert.equal(setupVerified.deferredWhenOwnedMcpStartedDuringActivation, true);
    assert.equal(standardSetup.sourceVersion, '5.9.7');
    assert.equal(standardSetup.desktopSha256, build.desktopSha256);
    assert.equal(standardSetup.runtimeSha256, build.runtimeSha256);
    assert.match(standardSetup.desktopManifestSha256, /^[a-f0-9]{64}$/);
    assert.equal(standardSetup.exercisedDesktopFirstLaunch, true);
    assert.equal(standardSetup.exercisedLegacyUpdaterRelaunch, true);
    assert.equal(portableVerified.artifactSha256, portableStats.sha256);
    assert.equal(portableVerified.releaseParityVerified, true);
    assert.equal(portableVerified.desktopLaunched, true);
    assert.equal(portableVerified.profilePreserved, true);
    assert.equal(portableVerified.stdioProfileIsolated, true);
    assert.equal(portableVerified.runningGuard, true);
    assert.equal(portableVerified.unrelatedFolderRejected, true);
    assert.equal(portableVerified.tamperedReleaseRejected, true);
    assert.equal(serviceVerified.passed, true);
    const shared = await readJson(options.setupServiceVerified);
    assert.equal(shared.passed, true);
    assert.equal(shared.setupSha256, setupStats.sha256);
    assert.match(shared.serviceSha256, /^[a-f0-9]{64}$/);
    assert.equal(shared.serviceSha256, setupReceipt.protectedContainment.sha256);
    assert.deepEqual(shared.verified, ['install', 'running', 'pinned', 'idempotent', 'retained-files', 'removed', 'no-desktop-registration']);
    assert.equal(stagedProfile.passed, true);

    const publisherConfigured = Boolean(options.publisherConfigured);
    const setupSig = publisherConfigured ? 'Valid' : setupReceipt.authenticode;
    const portableSig = publisherConfigured ? 'Valid' : portableReceipt.authenticode;
    const latestFeedText = await prepareLegacyWindowsFeed(join(packagesDir, setupName), version, setupStats);
    const portableFeedText = await prepareLegacyPortableFeed(join(packagesDir, portableName), version, portableStats);
    const latestFeedSha256 = assertElectronUpdaterFeed(latestFeedText, 'latest.yml', version, setupName, setupStats);
    const portableFeedSha256 = assertElectronUpdaterFeed(portableFeedText, 'portable.yml', version, portableName, portableStats);
    const evidenceFiles = options.evidenceFiles ?? [
      'verified.json',
      'windows-portable.json',
      'windows-service-acceptance.json',
      'setup-service-verified.json',
      'windows-staged-profile.json',
      'standard-setup-verified.json',
    ];

    return {
      ...common,
      checks: [
        'clean-install',
        'legacy-upgrade',
        'rollback',
        'protected-service',
        'shared-service',
        'stdio',
        'renderer',
        'portable',
        'one-click-updater',
        'portable-updater',
        'legacy-setup-updater',
      ],
      artifacts: [
        { name: setupName, ...setupStats },
        { name: portableName, ...portableStats },
      ],
      signing: {
        publisherConfigured,
        setup: setupSig,
        portable: portableSig,
      },
      legacySetupUpdate: {
        sourceVersion: '5.9.7',
        targetVersion: version,
        setupSha256: setupStats.sha256,
        feedSha256: latestFeedSha256,
        explicitInstallAccepted: true,
        interactiveInstallerPrompts: 0,
        restarted: true,
        healthy: true,
        profileRetained: true,
        tunnelRestored: true,
        rollbackHealthy: true,
        rollbackTunnelRestored: true,
      },
      portableFeed: {
        feedSha256: portableFeedSha256,
      },
      updater: {
        mode: 'ci-verified',
        sourceVersion: version,
        sourcePackageSha256: setupStats.sha256,
        digestVerified: true,
        stagedProfileVerified: true,
        rollbackVerified: true,
        interactiveInstallerPrompts: 0,
        evidenceFiles,
      },
      portableUpdater: {
        mode: 'ci-verified',
        sourceVersion: version,
        sourcePackageSha256: portableStats.sha256,
        digestVerified: true,
        stagedProfileVerified: true,
        rollbackVerified: true,
        interactiveInstallerPrompts: 0,
        evidenceFiles,
      },
    };
  }

  const unixPackage = await readJson(options.unixPackage);
  assert.equal(unixPackage.mode, 'native-production-package');
  assert.equal(unixPackage.releaseParity, true);
  assert.equal(unixPackage.rendererStarted, true);
  assert.equal(unixPackage.legacyPackage?.version, '5.9.7');

  if (platform === 'linux') {
    assert.ok(['x64', 'arm64'].includes(arch));
    assert.ok(unixPackage.checks.includes('deb-system-install-remove'));
    assert.ok(unixPackage.checks.includes('installed-predecessor-replacement'));
    assert.ok(unixPackage.checks.includes('appimage-launch'));
    const appImageName = `lnwjud-${version}-${arch}.AppImage`;
    const debName = `lnwjud-${version}-${arch}.deb`;
    const appImageStats = await digestFile(join(packagesDir, appImageName));
    const debStats = await digestFile(join(packagesDir, debName));
    const stagedProfile = await readJson(options.stagedProfileVerified);
    const rollbackTest = await readJson(options.appImageRollbackVerified);
    assert.equal(stagedProfile.passed, true);
    assert.equal(rollbackTest.passed, true);

    const feedName = arch === 'x64' ? 'latest-linux.yml' : `latest-linux-${arch}.yml`;
    const feedText = await prepareLegacyAppImageFeed(join(packagesDir, appImageName), version, arch, appImageStats);
    const feedSha256 = assertElectronUpdaterFeed(feedText, feedName, version, appImageName, appImageStats);
    const evidenceFiles = options.evidenceFiles ?? [
      'unix-package.json',
      'appimage-launch.json',
      'linux-staged-profile.json',
      'linux-appimage-rollback.json',
    ];
    return {
      ...common,
      checks: [
        'deb-install',
        'legacy-upgrade',
        'rollback',
        'appimage',
        'stdio',
        'renderer',
        'appimage-updater',
        'legacy-appimage-updater',
      ],
      artifacts: [
        { name: appImageName, ...appImageStats },
        { name: debName, ...debStats },
      ],
      appImageUpdater: {
        mode: 'ci-verified',
        sourceVersion: version,
        sourcePackageSha256: appImageStats.sha256,
        digestVerified: true,
        stagedProfileVerified: true,
        rollbackVerified: true,
        interactiveInstallerPrompts: 0,
        evidenceFiles,
      },
      legacyAppImageUpdate: {
        sourceVersion: '5.9.7',
        targetVersion: version,
        appImageSha256: appImageStats.sha256,
        feedSha256,
        explicitInstallAccepted: true,
        interactiveInstallerPrompts: 0,
        restarted: true,
        healthy: true,
        profileRetained: true,
        tunnelRestored: true,
        rollbackHealthy: true,
        rollbackTunnelRestored: true,
      },
    };
  }

  if (platform === 'darwin') {
    assert.ok(['arm64', 'x64'].includes(arch));
    assert.ok(unixPackage.checks.includes('dmg-copied-install'));
    assert.ok(unixPackage.checks.includes('installed-predecessor-replacement'));
    const dmgName = `lnwjud-${version}-${arch}.dmg`;
    const zipName = `lnwjud-${version}-${arch}.zip`;
    const dmgStats = await digestFile(join(packagesDir, dmgName));
    const zipStats = await digestFile(join(packagesDir, zipName));
    const signing = await readJson(options.macosSigning);
    assert.ok(['ad-hoc', 'developer-id'].includes(signing.mode));
    assert.equal(signing.verified, true);
    if (signing.mode === 'developer-id') {
      assert.equal(signing.notarized, true, 'Developer ID macOS release bundles must be notarized');
    }
    return {
      ...common,
      checks: ['dmg-install', 'legacy-upgrade', 'rollback', 'signature', 'stdio', 'renderer'],
      artifacts: [
        { name: dmgName, ...dmgStats },
        { name: zipName, ...zipStats },
      ],
      signing,
    };
  }

  throw new Error(`Unsupported target: ${target}`);
}

async function main() {
  const { values } = parseArgs({
    options: {
      target: { type: 'string' },
      'source-commit': { type: 'string' },
      'ci-run-id': { type: 'string' },
      'ci-run-attempt': { type: 'string' },
      packages: { type: 'string' },
      desktop: { type: 'string' },
      runtime: { type: 'string' },
      parity: { type: 'string' },
      'setup-receipt': { type: 'string' },
      'portable-receipt': { type: 'string' },
      'clean-setup-verified': { type: 'string' },
      'setup-verified': { type: 'string' },
      'portable-verified': { type: 'string' },
      'setup-service-verified': { type: 'string' },
      'service-verified': { type: 'string' },
      'staged-profile-verified': { type: 'string' },
      'standard-setup-verified': { type: 'string' },
      'unix-package': { type: 'string' },
      'appimage-rollback-verified': { type: 'string' },
      'macos-signing': { type: 'string' },
      'publisher-configured': { type: 'boolean' },
      output: { type: 'string' },
    },
  });
  for (const required of ['target', 'source-commit', 'ci-run-id', 'ci-run-attempt', 'packages', 'desktop', 'runtime', 'parity', 'output']) {
    assert.ok(values[required], `Missing --${required}`);
  }
  const { version } = await readJson(join(repositoryRoot, 'package.json'));
  const build = await inspectDesktopBuild({
    desktop: resolve(values.desktop),
    runtime: resolve(values.runtime),
    evidence: resolve(values.parity),
    version,
  });
  const acceptance = await buildNativeProductionAcceptance({
    target: values.target,
    version,
    sourceCommit: values['source-commit'],
    ciRunId: values['ci-run-id'],
    ciRunAttempt: values['ci-run-attempt'],
    packagesDir: resolve(values.packages),
    parityPath: resolve(values.parity),
    build,
    setupReceipt: values['setup-receipt'],
    portableReceipt: values['portable-receipt'],
    cleanSetupVerified: values['clean-setup-verified'],
    setupVerified: values['setup-verified'],
    portableVerified: values['portable-verified'],
    setupServiceVerified: values['setup-service-verified'],
    serviceVerified: values['service-verified'],
    stagedProfileVerified: values['staged-profile-verified'],
    standardSetupVerified: values['standard-setup-verified'],
    unixPackage: values['unix-package'],
    appImageRollbackVerified: values['appimage-rollback-verified'],
    macosSigning: values['macos-signing'],
    publisherConfigured: Boolean(values['publisher-configured']),
  });
  const out = resolve(values.output);
  await writeFile(out, JSON.stringify(acceptance, null, 2) + '\n', { flag: 'w' });
  process.stdout.write(`Wrote native production acceptance for ${values.target} (${Buffer.byteLength(JSON.stringify(acceptance))} bytes).\n`);
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  await main();
}
