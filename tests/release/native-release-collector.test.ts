import { createHash } from 'node:crypto';
import { execFile } from 'node:child_process';
import { createRequire } from 'node:module';
import { promisify } from 'node:util';
import { mkdtemp, mkdir, readFile, rm, rename, writeFile, readdir, realpath } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { collectNativeReleaseAssets, prepareLegacyAppImageFeed, prepareLegacyPortableFeed, prepareLegacyWindowsFeed, stageNativeReleaseTarget, verifyPublishedNativeRelease } from '../../scripts/collect-native-release-assets.mjs';
import { buildNativeProductionAcceptance } from '../../scripts/write-native-production-acceptance.mjs';

const expected = { version: '6.0.0', commit: 'a'.repeat(40), runId: '1234', runAttempt: '2' };
const contracts = {
  ipc: 'export interface IpcRequestMap { readonly [ipcChannels.getDashboard]: undefined; }',
  mcp: '',
  nativeCatalog: { schemaVersion: 1, tools: [{ name: 'workspace_info', scope: 'default' }] },
};
const hash = (data: string | Buffer): string => createHash('sha256').update(data).digest('hex');
const targetChecks: Record<string, string[]> = {
  win32: ['clean-install', 'legacy-upgrade', 'rollback', 'protected-service', 'shared-service', 'stdio', 'renderer', 'portable', 'one-click-updater', 'portable-updater', 'legacy-setup-updater'],
  darwin: ['dmg-install', 'legacy-upgrade', 'rollback', 'signature', 'stdio', 'renderer'],
  linux: ['deb-install', 'legacy-upgrade', 'rollback', 'appimage', 'stdio', 'renderer', 'appimage-updater', 'legacy-appimage-updater'],
};

function updaterObservation(sourcePackageSha256: string, targetPackageSha256: string): Record<string, string | number | boolean> {
  return {
    mode: 'controlled-fixture', sourceVersion: expected.version, sourcePackageSha256,
    targetVersion: '6.0.1', targetPackageSha256, targetDigestVerified: true, explicitClicks: 1,
    interactiveInstallerPrompts: 0, resultVersion: '6.0.1', appClosed: true, restarted: true,
    healthy: true, profileRetained: true, tunnelRestored: true, rollbackVerified: true,
    rollbackHealthy: true, rollbackTunnelRestored: true,
  };
}

function legacyObservation(feed: string): Record<string, string | number | boolean> {
  return {
    sourceVersion: '5.9.7', targetVersion: expected.version, feedSha256: hash(feed), explicitInstallAccepted: true,
    interactiveInstallerPrompts: 0, restarted: true, healthy: true, profileRetained: true,
    tunnelRestored: true, rollbackHealthy: true, rollbackTunnelRestored: true,
  };
}

// These are deliberately synthetic metadata and bytes, not release evidence.
async function fixture(): Promise<{ root: string; staging: string; output: string }> {
  const root = await realpath(await mkdtemp(join(tmpdir(), 'lnwjud-native-collector-')));
  const staging = join(root, 'staging');
  await mkdir(staging);
  for (const target of ['win32-x64', 'darwin-arm64', 'darwin-x64', 'linux-x64', 'linux-arm64']) {
    const [platform, arch] = target.split('-');
    const dir = join(staging, target);
    await mkdir(dir);
    const base = `lnwjud-${expected.version}-${arch}`;
    const names = platform === 'win32' ? ['lnwjud-Setup-6.0.0.exe', 'lnwjud-Portable-6.0.0.exe']
      : platform === 'darwin' ? [base + '.dmg', base + '.zip'] : [base + '.AppImage', base + '.deb'];
    const artifacts = [];
    for (const name of names) {
      const data = Buffer.from('synthetic fixture: ' + name);
      await writeFile(join(dir, name), data);
      artifacts.push({ name, sha256: hash(data), sizeBytes: data.length });
    }
    let legacyFeed: string | undefined;
    let portableFeed: string | undefined;
    if (platform === 'win32') {
      const { name, sizeBytes, sha256 } = artifacts[0];
      legacyFeed = await prepareLegacyWindowsFeed(join(dir, name), expected.version, { sizeBytes, sha256 });
      await writeFile(join(dir, 'latest.yml'), legacyFeed);
      const portable = artifacts[1];
      portableFeed = await prepareLegacyPortableFeed(join(dir, portable.name), expected.version, { sizeBytes: portable.sizeBytes, sha256: portable.sha256 });
      await writeFile(join(dir, 'portable.yml'), portableFeed);
    } else if (platform === 'linux') {
      const { name, sizeBytes, sha256 } = artifacts[0];
      legacyFeed = await prepareLegacyAppImageFeed(join(dir, name), expected.version, arch, { sizeBytes, sha256 });
      await writeFile(join(dir, arch === 'x64' ? 'latest-linux.yml' : `latest-linux-${arch}.yml`), legacyFeed);
    }
    const identity = { schemaVersion: 1, version: expected.version, sourceCommit: expected.commit, sourceDirty: false,
      target, ciRunId: expected.runId, ciRunAttempt: expected.runAttempt, releaseParity: true };
    const desktopBuild = { schemaVersion: 1, product: 'lnwjud-desktop', host: 'tauri', version: expected.version,
      renderer: 'original-react', rendererEntry: 'apps/desktop/src/renderer/main.tsx', releaseReady: true,
      rendererSha256: 'b'.repeat(64), desktopSha256: 'c'.repeat(64), runtimeSha256: 'd'.repeat(64) };
    const parity = JSON.stringify({ ...identity, rendererSha256: desktopBuild.rendererSha256,
      desktopSha256: desktopBuild.desktopSha256, runtimeSha256: desktopBuild.runtimeSha256,
      rendererIpc: { required: ['getDashboard'], verified: ['getDashboard'] },
      publicMcp: { required: ['workspace_info'], verified: ['workspace_info'] } });
    await writeFile(join(dir, 'native-parity.json'), parity);
    const acceptance = JSON.stringify({ ...identity, kind: 'lnwjud-native-installed-acceptance', mode: 'target-native-installed',
      passed: true, checks: targetChecks[platform], artifacts,
      desktopSha256: desktopBuild.desktopSha256, runtimeSha256: desktopBuild.runtimeSha256,
      ...(platform === 'win32' ? {
        signing: { publisherConfigured: false, setup: 'NotSigned', portable: 'NotSigned' },
        legacySetupUpdate: { ...legacyObservation(legacyFeed!), setupSha256: artifacts[0].sha256 },
        portableFeed: { feedSha256: hash(portableFeed!) },
        updater: updaterObservation(artifacts[0].sha256, 'f'.repeat(64)),
        portableUpdater: updaterObservation(artifacts[1].sha256, 'e'.repeat(64)),
      } : platform === 'linux' ? {
        appImageUpdater: updaterObservation(artifacts[0].sha256, 'f'.repeat(64)),
        legacyAppImageUpdate: { ...legacyObservation(legacyFeed!), appImageSha256: artifacts[0].sha256 },
      } : platform === 'darwin' ? { signing: { mode: 'ad-hoc', verified: true } } : {}),
    });
    await writeFile(join(dir, 'native-acceptance.json'), acceptance);
    await writeFile(join(dir, 'NATIVE-PROVENANCE.json'), JSON.stringify({
      ...identity, kind: 'lnwjud-native-production', mode: 'release', desktopBuild, artifacts,
      parity: { sha256: hash(parity), sizeBytes: Buffer.byteLength(parity) },
      acceptance: { sha256: hash(acceptance), sizeBytes: Buffer.byteLength(acceptance) },
    }));
  }
  return { root, staging, output: join(root, 'output') };
}

describe('native release asset collector contract', () => {
  it('refuses publication of v6 through the legacy Electron collector', async () => {
    await expect(promisify(execFile)(process.execPath, ['scripts/collect-release-assets.mjs']))
      .rejects.toThrow('Native v6+ release cannot use the legacy Electron collector');
  });
  it('aggregates the exact target inventory and verifies every copied byte', async () => {
    const f = await fixture();
    try {
      const manifest = await collectNativeReleaseAssets({ ...f, expected, contracts });
      expect(manifest.host).toBe('tauri');
      expect(manifest.targets).toHaveLength(5);
      expect(manifest.assets).toHaveLength(29);
      expect(manifest.targets.find(entry => entry.target === 'win32-x64')?.assets).toContain('portable.yml');
      const sums = await readFile(join(f.output, 'SHA256SUMS.txt'), 'utf8');
      for (const name of (await readdir(f.output)).filter(name => name !== 'SHA256SUMS.txt')) {
        expect(sums).toContain(hash(await readFile(join(f.output, name))) + '  ' + name);
      }
    } finally { await rm(f.root, { recursive: true, force: true }); }
  });

  it('accepts a target produced by an earlier attempt of the same successful CI run', async () => {
    const f = await fixture();
    try {
      // A partial re-run regenerates artifacts only for the re-run jobs; the
      // untouched jobs keep the attempt that produced them. The aggregate must
      // still bind the exact run and commit without demanding one attempt.
      const dir = join(f.staging, 'win32-x64');
      const parityPath = join(dir, 'native-parity.json');
      const acceptancePath = join(dir, 'native-acceptance.json');
      const provenancePath = join(dir, 'NATIVE-PROVENANCE.json');
      const parityText = JSON.stringify({ ...JSON.parse(await readFile(parityPath, 'utf8')), ciRunAttempt: '1' });
      const acceptanceText = JSON.stringify({ ...JSON.parse(await readFile(acceptancePath, 'utf8')), ciRunAttempt: '1' });
      await writeFile(parityPath, parityText);
      await writeFile(acceptancePath, acceptanceText);
      const provenance = JSON.parse(await readFile(provenancePath, 'utf8'));
      await writeFile(provenancePath, JSON.stringify({
        ...provenance, ciRunAttempt: '1',
        parity: { sha256: hash(parityText), sizeBytes: Buffer.byteLength(parityText) },
        acceptance: { sha256: hash(acceptanceText), sizeBytes: Buffer.byteLength(acceptanceText) },
      }));
      const manifest = await collectNativeReleaseAssets({ ...f, expected, contracts });
      expect(manifest.ciRunAttempt).toBe(expected.runAttempt);
      expect(manifest.targets.find(entry => entry.target === 'win32-x64')).toMatchObject({
        ciRunAttempt: '1', assets: expect.arrayContaining(['latest.yml', 'portable.yml']),
      });
      expect(manifest.targets.find(entry => entry.target === 'darwin-arm64')?.ciRunAttempt).toBe(expected.runAttempt);
      expect(manifest.assets).toHaveLength(29);
    } finally { await rm(f.root, { recursive: true, force: true }); }
  });

  it('publishes the exact Setup the legacy Windows updater can resolve and digest', async () => {
    const f = await fixture();
    try {
      const manifest = await collectNativeReleaseAssets({ ...f, expected, contracts });
      const desktopRequire = createRequire(join(process.cwd(), 'apps/desktop/package.json'));
      const { parseUpdateInfo, resolveFiles } = desktopRequire('electron-updater/out/providers/Provider.js');
      const origin = new URL('https://example.test/download/v6.0.0/');
      const feed = await readFile(join(f.output, 'latest.yml'), 'utf8');
      const latest = parseUpdateInfo(feed, 'latest.yml', new URL('latest.yml', origin));
      const name = 'lnwjud-Setup-6.0.0.exe';
      const packageBytes = await readFile(join(f.output, name));
      expect(latest.version).toBe('6.0.0');
      expect(resolveFiles(latest, origin)).toEqual([{
        url: new URL(name, origin),
        info: { url: name, sha512: createHash('sha512').update(packageBytes).digest('base64'), size: packageBytes.length },
      }]);
      expect(manifest.assets.find(({ name }) => name === 'latest.yml')).toMatchObject({ sha256: hash(feed) });
    } finally { await rm(f.root, { recursive: true, force: true }); }
  });

  it.each(['x64', 'arm64'])('binds the legacy %s Linux updater feed to its own AppImage', async (arch) => {
    const f = await fixture();
    try {
      const manifest = await collectNativeReleaseAssets({ ...f, expected, contracts });
      const desktopRequire = createRequire(join(process.cwd(), 'apps/desktop/package.json'));
      const { findFile, parseUpdateInfo, resolveFiles } = desktopRequire('electron-updater/out/providers/Provider.js');
      const origin = new URL('https://example.test/download/v6.0.0/');
      const feedName = arch === 'x64' ? 'latest-linux.yml' : `latest-linux-${arch}.yml`;
      const feed = await readFile(join(f.output, feedName), 'utf8');
      const latest = parseUpdateInfo(feed, feedName, new URL(feedName, origin));
      const name = `lnwjud-6.0.0-${arch}.AppImage`;
      const bytes = await readFile(join(f.output, name));
      expect(findFile(resolveFiles(latest, origin), 'AppImage')).toEqual({
        url: new URL(name, origin),
        info: { url: name, sha512: createHash('sha512').update(bytes).digest('base64'), size: bytes.length },
      });
      expect(manifest.targets.find(({ target }) => target === `linux-${arch}`)?.assets).toContain(feedName);
      const target = join(f.staging, `linux-${arch}`);
      const other = arch === 'x64' ? 'linux-arm64' : 'linux-x64';
      const otherName = arch === 'x64' ? 'latest-linux-arm64.yml' : 'latest-linux.yml';
      await writeFile(join(target, feedName), await readFile(join(f.staging, other, otherName)));
      await expect(collectNativeReleaseAssets({ staging: f.staging, output: join(f.root, 'bad-feed'), expected, contracts }))
        .rejects.toThrow('Staged AppImage update feed changed');
    } finally { await rm(f.root, { recursive: true, force: true }); }
  });

  it('stages a CI bundle consumable by the exact-commit release collector', async () => {
    const f = await fixture();
    try {
      const target = 'win32-x64';
      const packages = join(f.root, 'built');
      await rename(join(f.staging, target), packages);
      const { desktopBuild: build } = JSON.parse(await readFile(join(packages, 'NATIVE-PROVENANCE.json'), 'utf8'));
      // Accept the required package names only, even when the package builder produces diagnostics.
      await writeFile(join(packages, 'extra-log.txt'), 'not part of the release inventory');
      await stageNativeReleaseTarget({
        packages, parityPath: join(packages, 'native-parity.json'), acceptancePath: join(packages, 'native-acceptance.json'),
        output: join(f.staging, target), expected, target, build, contracts,
      });
      const manifest = await collectNativeReleaseAssets({ ...f, expected, contracts });
      expect(manifest.targets.find(entry => entry.target === target)?.assets).toEqual(expect.arrayContaining([
        'lnwjud-Setup-6.0.0.exe', 'lnwjud-Portable-6.0.0.exe', 'NATIVE-PROVENANCE-win32-x64.json', 'latest.yml', 'portable.yml',
      ]));
      expect(manifest.assets.find(entry => entry.name === 'extra-log.txt')).toBeUndefined();
    } finally { await rm(f.root, { recursive: true, force: true }); }
  });

  it.each(['different package bytes', 'candidate parity report'])('refuses to stage %s', async (scenario) => {
    const f = await fixture();
    try {
      const target = 'linux-arm64';
      const packages = join(f.staging, target);
      const parityPath = join(packages, 'native-parity.json');
      const acceptancePath = join(packages, 'native-acceptance.json');
      const { desktopBuild: build } = JSON.parse(await readFile(join(packages, 'NATIVE-PROVENANCE.json'), 'utf8'));
      if (scenario === 'different package bytes') {
        await writeFile(join(packages, 'lnwjud-6.0.0-arm64.deb'), 'different package');
      } else {
        const parity = JSON.parse(await readFile(parityPath, 'utf8'));
        await writeFile(parityPath, JSON.stringify({ ...parity, releaseParity: false }));
      }
      await expect(stageNativeReleaseTarget({ packages, parityPath, acceptancePath, output: f.output, expected, target, build, contracts }))
        .rejects.toThrow(scenario === 'different package bytes' ? 'does not bind the exact package bytes' : 'Partial or unverified parity');
      expect(await readdir(f.root)).toEqual(['staging']);
    } finally { await rm(f.root, { recursive: true, force: true }); }
  });

  it('rejects a stale latest feed or a GitHub digest that differs from the published Setup', () => {
    const repository = 'engasnm111/lnwjud';
    const origin = 'https://github.com/' + repository + '/releases';
    const name = 'lnwjud-Setup-6.0.0.exe';
    const sha256 = hash('setup');
    const release = {
      id: 64, tag_name: 'v6.0.0', html_url: origin + '/tag/v6.0.0',
      draft: false, prerelease: false, published_at: '2026-12-03T00:00:00Z',
      assets: [{ name, state: 'uploaded', size: 5, digest: 'sha256:' + sha256,
        browser_download_url: origin + '/download/v6.0.0/' + name }],
    };
    const inputs = { release, version: expected.version, repository, files: [{ name, sizeBytes: 5, sha256 }] };
    expect(() => verifyPublishedNativeRelease({ ...inputs, latest: release })).not.toThrow();
    expect(() => verifyPublishedNativeRelease({ ...inputs, latest: { ...release, id: 63, tag_name: 'v5.9.7' } }))
      .toThrow('public update feed');
    expect(() => verifyPublishedNativeRelease({ ...inputs, latest: { ...release, assets: [{ ...release.assets[0], digest: 'sha256:invalid' }] } }))
      .toThrow('Published digest changed');
  });

  it.each(['candidate', 'electron', 'wrong-run', 'future-attempt', 'wrong-commit', 'partial-parity', 'missing-acceptance', 'tampered-package', 'acceptance-wrong-package', 'same-version-updater', 'missing-rollback', 'portable-no-rollback', 'portable-bound-to-setup', 'wrong-signing', 'tampered-legacy-feed', 'tampered-portable-feed', 'unobserved-legacy-feed', 'legacy-restart-failed'])(
    'refuses %s before creating publication output', async (scenario) => {
      const f = await fixture();
      try {
        const dir = join(f.staging, 'win32-x64');
        const path = join(dir, 'NATIVE-PROVENANCE.json');
        const receipt = JSON.parse(await readFile(path, 'utf8'));
        if (scenario === 'candidate') receipt.mode = 'local-trial';
        if (scenario === 'electron') receipt.desktopBuild.host = 'electron';
        if (scenario === 'wrong-run') receipt.ciRunId = '9999';
        if (scenario === 'future-attempt') receipt.ciRunAttempt = String(Number(expected.runAttempt) + 1);
        if (scenario === 'wrong-commit') receipt.sourceCommit = 'e'.repeat(40);
        if (scenario === 'partial-parity') receipt.releaseParity = false;
        const acceptancePath = join(dir, 'native-acceptance.json');
        const acceptance = JSON.parse(await readFile(acceptancePath, 'utf8'));
        if (scenario === 'missing-acceptance') acceptance.checks = ['clean-install'];
        if (scenario === 'acceptance-wrong-package') acceptance.artifacts[0].sha256 = '0'.repeat(64);
        if (scenario === 'same-version-updater') acceptance.updater.targetVersion = expected.version;
        if (scenario === 'missing-rollback') acceptance.updater.rollbackVerified = false;
        if (scenario === 'portable-no-rollback') acceptance.portableUpdater.rollbackVerified = false;
        if (scenario === 'portable-bound-to-setup') acceptance.portableUpdater.sourcePackageSha256 = acceptance.updater.sourcePackageSha256;
        if (scenario === 'wrong-signing') acceptance.signing.publisherConfigured = true;
        if (scenario === 'unobserved-legacy-feed') acceptance.legacySetupUpdate.feedSha256 = '0'.repeat(64);
        if (scenario === 'legacy-restart-failed') acceptance.legacySetupUpdate.restarted = false;
        const acceptanceText = JSON.stringify(acceptance);
        await writeFile(acceptancePath, acceptanceText);
        receipt.acceptance = { sha256: hash(acceptanceText), sizeBytes: Buffer.byteLength(acceptanceText) };
        if (scenario === 'tampered-package') await writeFile(join(dir, 'lnwjud-Setup-6.0.0.exe'), 'modified bytes');
        if (scenario === 'tampered-legacy-feed') await writeFile(join(dir, 'latest.yml'), 'version: 6.1.0');
        if (scenario === 'tampered-portable-feed') await writeFile(join(dir, 'portable.yml'), 'version: 6.1.0');
        await writeFile(path, JSON.stringify(receipt));
        await expect(collectNativeReleaseAssets({ ...f, expected, contracts })).rejects.toThrow();
        expect(await readdir(f.root)).toEqual(['staging']);
      } finally { await rm(f.root, { recursive: true, force: true }); }
    },
  );

  it('supports 6.0.2 production staging with portable.yml and truthful ci-verified updater receipts', async () => {
    const f = await fixture();
    try {
      const target = 'win32-x64';
      const packages = join(f.root, 'built-602');
      await mkdir(packages, { recursive: true });
      const v602 = { version: '6.0.2', commit: expected.commit, runId: expected.runId, runAttempt: expected.runAttempt };
      const setupBytes = Buffer.from('synthetic 6.0.2 setup');
      const portableBytes = Buffer.from('synthetic 6.0.2 portable');
      const setupName = 'lnwjud-Setup-6.0.2.exe';
      const portableName = 'lnwjud-Portable-6.0.2.exe';
      await writeFile(join(packages, setupName), setupBytes);
      await writeFile(join(packages, portableName), portableBytes);
      const artifacts = [
        { name: setupName, sizeBytes: setupBytes.length, sha256: hash(setupBytes) },
        { name: portableName, sizeBytes: portableBytes.length, sha256: hash(portableBytes) },
      ];
      const latestFeed = await prepareLegacyWindowsFeed(join(packages, setupName), '6.0.2', { sizeBytes: artifacts[0].sizeBytes, sha256: artifacts[0].sha256 });
      const portableFeed = await prepareLegacyPortableFeed(join(packages, portableName), '6.0.2', { sizeBytes: artifacts[1].sizeBytes, sha256: artifacts[1].sha256 });
      const desktopBuild = { schemaVersion: 1, product: 'lnwjud-desktop', host: 'tauri', version: '6.0.2',
        renderer: 'original-react', rendererEntry: 'apps/desktop/src/renderer/main.tsx', releaseReady: true,
        rendererSha256: 'b'.repeat(64), desktopSha256: 'c'.repeat(64), runtimeSha256: 'd'.repeat(64) };
      const parityPath = join(f.root, 'parity-602.json');
      await writeFile(parityPath, JSON.stringify({
        schemaVersion: 1, releaseParity: true, version: '6.0.2', target, sourceCommit: expected.commit, sourceDirty: false,
        ciRunId: expected.runId, ciRunAttempt: expected.runAttempt,
        rendererSha256: desktopBuild.rendererSha256, desktopSha256: desktopBuild.desktopSha256, runtimeSha256: desktopBuild.runtimeSha256,
        rendererIpc: { required: ['getDashboard'], verified: ['getDashboard'] },
        publicMcp: { required: ['workspace_info'], verified: ['workspace_info'] },
      }));
      const acceptancePath = join(f.root, 'acceptance-602.json');
      await writeFile(acceptancePath, JSON.stringify({
        schemaVersion: 1, kind: 'lnwjud-native-installed-acceptance', mode: 'target-native-installed',
        version: '6.0.2', target, sourceCommit: expected.commit, sourceDirty: false,
        ciRunId: expected.runId, ciRunAttempt: expected.runAttempt, releaseParity: true,
        passed: true, checks: targetChecks.win32, artifacts,
        desktopSha256: desktopBuild.desktopSha256, runtimeSha256: desktopBuild.runtimeSha256,
        signing: { publisherConfigured: false, setup: 'NotSigned', portable: 'NotSigned' },
        legacySetupUpdate: { ...legacyObservation(latestFeed), targetVersion: '6.0.2', setupSha256: artifacts[0].sha256 },
        portableFeed: { feedSha256: hash(portableFeed) },
        updater: {
          mode: 'ci-verified', sourceVersion: '6.0.2', sourcePackageSha256: artifacts[0].sha256,
          digestVerified: true, stagedProfileVerified: true, rollbackVerified: true,
          interactiveInstallerPrompts: 0, evidenceFiles: ['setup-verified.json'],
        },
        portableUpdater: {
          mode: 'ci-verified', sourceVersion: '6.0.2', sourcePackageSha256: artifacts[1].sha256,
          digestVerified: true, stagedProfileVerified: true, rollbackVerified: true,
          interactiveInstallerPrompts: 0, evidenceFiles: ['windows-portable.json'],
        },
      }));
      const stagedOut = join(f.root, 'staged-602');
      await stageNativeReleaseTarget({ packages, parityPath, acceptancePath, output: stagedOut, expected: v602, target, build: desktopBuild, contracts });
      expect((await readdir(stagedOut)).sort()).toEqual([
        'NATIVE-PROVENANCE.json', 'latest.yml', 'lnwjud-Portable-6.0.2.exe', 'lnwjud-Setup-6.0.2.exe',
        'native-acceptance.json', 'native-parity.json', 'portable.yml',
      ]);
      expect(await readFile(join(stagedOut, 'portable.yml'), 'utf8')).toBe(portableFeed);
    } finally { await rm(f.root, { recursive: true, force: true }); }
  });

  it('builds and stages verified 6.0.2 production acceptance across win32-x64, linux-x64, and darwin-arm64', async () => {
    const f = await fixture();
    try {
      const version = '6.0.2';
      const v602 = { version, commit: expected.commit, runId: expected.runId, runAttempt: expected.runAttempt };
      const build = {
        schemaVersion: 1, product: 'lnwjud-desktop', host: 'tauri', version,
        renderer: 'original-react', rendererEntry: 'apps/desktop/src/renderer/main.tsx', releaseReady: true,
        rendererSha256: 'b'.repeat(64), desktopSha256: 'c'.repeat(64), runtimeSha256: 'd'.repeat(64),
      };

      const makeParity = async (target: string): Promise<string> => {
        const parityPath = join(f.root, `parity-${target}.json`);
        await writeFile(parityPath, JSON.stringify({
          schemaVersion: 1, releaseParity: true, version, target,
          sourceCommit: expected.commit, sourceDirty: false,
          ciRunId: expected.runId, ciRunAttempt: expected.runAttempt,
          rendererSha256: build.rendererSha256, desktopSha256: build.desktopSha256, runtimeSha256: build.runtimeSha256,
          rendererIpc: { required: ['getDashboard'], verified: ['getDashboard'] },
          publicMcp: { required: ['workspace_info'], verified: ['workspace_info'] },
        }));
        return parityPath;
      };

      // win32-x64
      const winPkg = join(f.root, 'pkg-win32-x64');
      await mkdir(winPkg, { recursive: true });
      const setupBytes = Buffer.from('synthetic win setup 6.0.2');
      const portableBytes = Buffer.from('synthetic win portable 6.0.2');
      await writeFile(join(winPkg, `lnwjud-Setup-${version}.exe`), setupBytes);
      await writeFile(join(winPkg, `lnwjud-Portable-${version}.exe`), portableBytes);
      const manifestSha = 'e'.repeat(64);
      const writeWinJson = async (name: string, data: unknown, bom = false): Promise<string> => {
        const p = join(f.root, `win-${name}.json`);
        await writeFile(p, (bom ? '\uFEFF' : '') + JSON.stringify(data));
        return p;
      };
      const winParity = await makeParity('win32-x64');
      const winAcceptance = await buildNativeProductionAcceptance({
        target: 'win32-x64', version, sourceCommit: expected.commit, ciRunId: expected.runId, ciRunAttempt: expected.runAttempt,
        packagesDir: winPkg, parityPath: winParity, build, publisherConfigured: false,
        setupReceipt: await writeWinJson('setup-receipt', {
          setupSha256: hash(setupBytes), authenticode: 'NotSigned', desktopManifestSha256: manifestSha,
          protectedContainment: { sha256: 'c'.repeat(64) },
          desktopBuild: { desktopSha256: build.desktopSha256, runtimeSha256: build.runtimeSha256 },
        }),
        portableReceipt: await writeWinJson('portable-receipt', { portableSha256: hash(portableBytes), authenticode: 'NotSigned' }),
        setupVerified: await writeWinJson('setup-verified', {
          desktopSha256: build.desktopSha256, runtimeSha256: build.runtimeSha256, desktopManifestSha256: manifestSha,
          sourceVersion: '5.9.7', exercisedDesktopFirstLaunch: true, exercisedLegacyUpdaterRelaunch: false,
          deferredWhileOwnedMcpWasRunning: true, deferredWhenOwnedMcpStartedDuringActivation: true,
        }),
        cleanSetupVerified: await writeWinJson('clean-setup', {
          desktopSha256: build.desktopSha256, runtimeSha256: build.runtimeSha256, cleanInstall: true, cleanUninstall: true,
        }),
        portableVerified: await writeWinJson('portable-verified', {
          artifactSha256: hash(portableBytes), releaseParityVerified: true, desktopLaunched: true,
          profilePreserved: true, stdioProfileIsolated: true, runningGuard: true,
          unrelatedFolderRejected: true, tamperedReleaseRejected: true,
        }),
        setupServiceVerified: await writeWinJson('setup-service', {
          passed: true, serviceSha256: 'c'.repeat(64), setupSha256: hash(setupBytes),
          verified: ['install', 'running', 'pinned', 'idempotent', 'retained-files', 'removed', 'no-desktop-registration'],
        }),
        serviceVerified: await writeWinJson('service', { passed: true }),
        stagedProfileVerified: await writeWinJson('staged', { passed: true }),
        standardSetupVerified: await writeWinJson('standard', {
          desktopSha256: build.desktopSha256, runtimeSha256: build.runtimeSha256, desktopManifestSha256: 'f'.repeat(64),
          sourceVersion: '5.9.7', exercisedDesktopFirstLaunch: true, exercisedLegacyUpdaterRelaunch: true,
        }, true),
      });
      const winAcceptancePath = await writeWinJson('acceptance', winAcceptance);
      const winStaged = join(f.root, 'staged-win32-x64');
      await stageNativeReleaseTarget({
        packages: winPkg, parityPath: winParity, acceptancePath: winAcceptancePath,
        output: winStaged, expected: v602, target: 'win32-x64', build, contracts,
      });
      expect((await readdir(winStaged)).sort()).toEqual([
        'NATIVE-PROVENANCE.json', 'latest.yml', 'lnwjud-Portable-6.0.2.exe', 'lnwjud-Setup-6.0.2.exe',
        'native-acceptance.json', 'native-parity.json', 'portable.yml',
      ]);

      // linux-x64
      const linuxPkg = join(f.root, 'pkg-linux-x64');
      await mkdir(linuxPkg, { recursive: true });
      await writeFile(join(linuxPkg, `lnwjud-${version}-x64.AppImage`), Buffer.from('synthetic linux appimage 6.0.2'));
      await writeFile(join(linuxPkg, `lnwjud-${version}-x64.deb`), Buffer.from('synthetic linux deb 6.0.2'));
      const writeLinuxJson = async (name: string, data: unknown): Promise<string> => {
        const p = join(f.root, `linux-${name}.json`);
        await writeFile(p, JSON.stringify(data));
        return p;
      };
      const linuxParity = await makeParity('linux-x64');
      const linuxAcceptance = await buildNativeProductionAcceptance({
        target: 'linux-x64', version, sourceCommit: expected.commit, ciRunId: expected.runId, ciRunAttempt: expected.runAttempt,
        packagesDir: linuxPkg, parityPath: linuxParity, build,
        unixPackage: await writeLinuxJson('unix', {
          mode: 'native-production-package', releaseParity: true, rendererStarted: true,
          legacyPackage: { version: '5.9.7' },
          checks: ['deb-system-install-remove', 'installed-predecessor-replacement', 'appimage-launch'],
        }),
        stagedProfileVerified: await writeLinuxJson('staged', { passed: true }),
        appImageRollbackVerified: await writeLinuxJson('rollback', { passed: true }),
      });
      const linuxAcceptancePath = await writeLinuxJson('acceptance', linuxAcceptance);
      const linuxStaged = join(f.root, 'staged-linux-x64');
      await stageNativeReleaseTarget({
        packages: linuxPkg, parityPath: linuxParity, acceptancePath: linuxAcceptancePath,
        output: linuxStaged, expected: v602, target: 'linux-x64', build, contracts,
      });
      expect((await readdir(linuxStaged)).sort()).toEqual([
        'NATIVE-PROVENANCE.json', 'latest-linux.yml', 'lnwjud-6.0.2-x64.AppImage', 'lnwjud-6.0.2-x64.deb',
        'native-acceptance.json', 'native-parity.json',
      ]);

      // darwin-arm64
      const macPkg = join(f.root, 'pkg-darwin-arm64');
      await mkdir(macPkg, { recursive: true });
      await writeFile(join(macPkg, `lnwjud-${version}-arm64.dmg`), Buffer.from('synthetic mac dmg 6.0.2'));
      await writeFile(join(macPkg, `lnwjud-${version}-arm64.zip`), Buffer.from('synthetic mac zip 6.0.2'));
      const writeMacJson = async (name: string, data: unknown): Promise<string> => {
        const p = join(f.root, `mac-${name}.json`);
        await writeFile(p, JSON.stringify(data));
        return p;
      };
      const macParity = await makeParity('darwin-arm64');
      const macAcceptance = await buildNativeProductionAcceptance({
        target: 'darwin-arm64', version, sourceCommit: expected.commit, ciRunId: expected.runId, ciRunAttempt: expected.runAttempt,
        packagesDir: macPkg, parityPath: macParity, build,
        unixPackage: await writeMacJson('unix', {
          mode: 'native-production-package', releaseParity: true, rendererStarted: true,
          legacyPackage: { version: '5.9.7' },
          checks: ['dmg-copied-install', 'installed-predecessor-replacement'],
        }),
        macosSigning: await writeMacJson('signing', { mode: 'ad-hoc', verified: true }),
      });
      const macAcceptancePath = await writeMacJson('acceptance', macAcceptance);
      const macStaged = join(f.root, 'staged-darwin-arm64');
      await stageNativeReleaseTarget({
        packages: macPkg, parityPath: macParity, acceptancePath: macAcceptancePath,
        output: macStaged, expected: v602, target: 'darwin-arm64', build, contracts,
      });
      expect((await readdir(macStaged)).sort()).toEqual([
        'NATIVE-PROVENANCE.json', 'lnwjud-6.0.2-arm64.dmg', 'lnwjud-6.0.2-arm64.zip',
        'native-acceptance.json', 'native-parity.json',
      ]);
    } finally { await rm(f.root, { recursive: true, force: true }); }
  });
});
