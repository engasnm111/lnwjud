import { createHash } from 'node:crypto';
import { execFile } from 'node:child_process';
import { createRequire } from 'node:module';
import { promisify } from 'node:util';
import { mkdtemp, mkdir, readFile, rm, rename, writeFile, readdir, realpath } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { collectNativeReleaseAssets, prepareLegacyAppImageFeed, prepareLegacyWindowsFeed, stageNativeReleaseTarget, verifyPublishedNativeRelease } from '../../scripts/collect-native-release-assets.mjs';

const expected = { version: '6.0.0', commit: 'a'.repeat(40), runId: '1234', runAttempt: '2' };
const contracts = {
  ipc: 'export interface IpcRequestMap { readonly [ipcChannels.getDashboard]: undefined; }',
  mcp: '',
  nativeCatalog: { schemaVersion: 1, tools: [{ name: 'workspace_info', scope: 'default' }] },
};
const hash = (data: string | Buffer): string => createHash('sha256').update(data).digest('hex');
const targetChecks: Record<string, string[]> = {
  win32: ['clean-install', 'legacy-upgrade', 'rollback', 'protected-service', 'stdio', 'renderer', 'portable', 'one-click-updater', 'portable-updater', 'legacy-setup-updater'],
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
    if (platform === 'win32') {
      const { name, sizeBytes, sha256 } = artifacts[0];
      legacyFeed = await prepareLegacyWindowsFeed(join(dir, name), expected.version, { sizeBytes, sha256 });
      await writeFile(join(dir, 'latest.yml'), legacyFeed);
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
      expect(manifest.assets).toHaveLength(28);
      const sums = await readFile(join(f.output, 'SHA256SUMS.txt'), 'utf8');
      for (const name of (await readdir(f.output)).filter(name => name !== 'SHA256SUMS.txt')) {
        expect(sums).toContain(hash(await readFile(join(f.output, name))) + '  ' + name);
      }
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
        'lnwjud-Setup-6.0.0.exe', 'lnwjud-Portable-6.0.0.exe', 'NATIVE-PROVENANCE-win32-x64.json', 'latest.yml',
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

  it.each(['candidate', 'electron', 'wrong-run', 'wrong-commit', 'partial-parity', 'missing-acceptance', 'tampered-package', 'acceptance-wrong-package', 'same-version-updater', 'missing-rollback', 'portable-no-rollback', 'portable-bound-to-setup', 'wrong-signing', 'tampered-legacy-feed', 'unobserved-legacy-feed', 'legacy-restart-failed'])(
    'refuses %s before creating publication output', async (scenario) => {
      const f = await fixture();
      try {
        const dir = join(f.staging, 'win32-x64');
        const path = join(dir, 'NATIVE-PROVENANCE.json');
        const receipt = JSON.parse(await readFile(path, 'utf8'));
        if (scenario === 'candidate') receipt.mode = 'local-trial';
        if (scenario === 'electron') receipt.desktopBuild.host = 'electron';
        if (scenario === 'wrong-run') receipt.ciRunAttempt = '1';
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
        await writeFile(path, JSON.stringify(receipt));
        await expect(collectNativeReleaseAssets({ ...f, expected, contracts })).rejects.toThrow();
        expect(await readdir(f.root)).toEqual(['staging']);
      } finally { await rm(f.root, { recursive: true, force: true }); }
    },
  );
});
