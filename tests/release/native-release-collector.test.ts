import { createHash } from 'node:crypto';
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { mkdtemp, mkdir, readFile, rm, writeFile, readdir, realpath } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { collectNativeReleaseAssets } from '../../scripts/collect-native-release-assets.mjs';

const expected = { version: '6.0.0', commit: 'a'.repeat(40), runId: '1234', runAttempt: '2' };
const contracts = {
  ipc: 'export interface IpcRequestMap { readonly [ipcChannels.getDashboard]: undefined; }',
  mcp: '',
  nativeCatalog: { schemaVersion: 1, tools: [{ name: 'workspace_info', scope: 'default' }] },
};
const hash = (data: string | Buffer): string => createHash('sha256').update(data).digest('hex');
const targetChecks: Record<string, string[]> = {
  win32: ['clean-install', 'legacy-upgrade', 'rollback', 'protected-service', 'stdio', 'renderer', 'portable', 'one-click-updater'],
  darwin: ['dmg-install', 'legacy-upgrade', 'rollback', 'signature', 'stdio', 'renderer'],
  linux: ['deb-install', 'legacy-upgrade', 'rollback', 'appimage', 'stdio', 'renderer'],
};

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
        updater: { mode: 'controlled-fixture', sourceVersion: expected.version,
          sourcePackageSha256: artifacts[0].sha256, targetVersion: '6.0.1', targetPackageSha256: 'f'.repeat(64),
          targetDigestVerified: true, explicitClicks: 1, interactiveInstallerPrompts: 0, resultVersion: '6.0.1',
          appClosed: true, restarted: true, healthy: true, profileRetained: true, tunnelRestored: true,
          rollbackVerified: true, rollbackHealthy: true, rollbackTunnelRestored: true },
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
      expect(manifest.assets).toHaveLength(25);
      const sums = await readFile(join(f.output, 'SHA256SUMS.txt'), 'utf8');
      for (const name of (await readdir(f.output)).filter(name => name !== 'SHA256SUMS.txt')) {
        expect(sums).toContain(hash(await readFile(join(f.output, name))) + '  ' + name);
      }
    } finally { await rm(f.root, { recursive: true, force: true }); }
  });

  it.each(['candidate', 'electron', 'wrong-run', 'wrong-commit', 'partial-parity', 'missing-acceptance', 'tampered-package', 'acceptance-wrong-package', 'same-version-updater', 'missing-rollback', 'wrong-signing'])(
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
        if (scenario === 'wrong-signing') acceptance.signing.publisherConfigured = true;
        const acceptanceText = JSON.stringify(acceptance);
        await writeFile(acceptancePath, acceptanceText);
        receipt.acceptance = { sha256: hash(acceptanceText), sizeBytes: Buffer.byteLength(acceptanceText) };
        if (scenario === 'tampered-package') await writeFile(join(dir, 'lnwjud-Setup-6.0.0.exe'), 'modified bytes');
        await writeFile(path, JSON.stringify(receipt));
        await expect(collectNativeReleaseAssets({ ...f, expected, contracts })).rejects.toThrow();
        expect(await readdir(f.root)).toEqual(['staging']);
      } finally { await rm(f.root, { recursive: true, force: true }); }
    },
  );
});
