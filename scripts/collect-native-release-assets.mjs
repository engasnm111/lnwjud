import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { constants, createReadStream } from 'node:fs';
import { copyFile, lstat, mkdir, readdir, readFile, realpath, writeFile } from 'node:fs/promises';
import { isAbsolute, join, relative, resolve, sep } from 'node:path';
import process from 'node:process';
import { pathToFileURL } from 'node:url';
import { verifyBuildInfo, verifyParityEvidence } from './verify-native-desktop-package.mjs';

// Consume only the exact protected CI run's native production bundles. The
// target-native jobs must produce the receipts after running their acceptance
// checks. This collector does not run those checks or confer release parity.
const targets = ['win32-x64', 'darwin-arm64', 'darwin-x64', 'linux-x64', 'linux-arm64'];
const hashPattern = /^[a-f0-9]{64}$/;
const idPattern = /^[1-9][0-9]*$/;
const requiredChecks = {
  win32: ['clean-install', 'legacy-upgrade', 'rollback', 'protected-service', 'stdio', 'renderer', 'portable', 'one-click-updater'],
  darwin: ['dmg-install', 'legacy-upgrade', 'rollback', 'signature', 'stdio', 'renderer'],
  linux: ['deb-install', 'legacy-upgrade', 'rollback', 'appimage', 'stdio', 'renderer'],
};

function assetNames(version, platform, arch) {
  if (platform === 'win32') return [`lnwjud-Setup-${version}.exe`, `lnwjud-Portable-${version}.exe`];
  const base = `lnwjud-${version}-${arch}`;
  return platform === 'darwin' ? [base + '.dmg', base + '.zip'] : [base + '.AppImage', base + '.deb'];
}

function exactNames(actual, expected, label) {
  assert.ok(Array.isArray(actual) && actual.every(name => typeof name === 'string'), label);
  assert.deepEqual([...actual].sort(), [...expected].sort(), label);
}

async function ordinary(path, directory = false) {
  const info = await lstat(path);
  assert.ok(directory ? info.isDirectory() : info.isFile(), 'Not a regular ' + (directory ? 'directory: ' : 'file: ') + path);
  assert.equal(await realpath(path), resolve(path), 'Noncanonical or linked path: ' + path);
  return info;
}

async function digest(path) {
  const info = await ordinary(path);
  assert.ok(info.size > 0, 'Empty release evidence or package: ' + path);
  const hash = createHash('sha256');
  for await (const chunk of createReadStream(path)) hash.update(chunk);
  return { sizeBytes: info.size, sha256: hash.digest('hex') };
}

async function readReceipt(path) {
  const info = await ordinary(path);
  assert.ok(info.size > 0 && info.size <= 4 * 1024 * 1024, 'Invalid receipt size: ' + path);
  const bytes = await readFile(path);
  assert.equal(bytes.length, info.size, 'Receipt size changed: ' + path);
  return { value: JSON.parse(bytes.toString('utf8')), evidence: {
    sizeBytes: bytes.length, sha256: createHash('sha256').update(bytes).digest('hex'),
  } };
}

async function json(path) {
  return (await readReceipt(path)).value;
}

function identity(receipt, expected, target, kind, mode) {
  assert.equal(receipt?.schemaVersion, 1);
  assert.equal(receipt.kind, kind);
  assert.equal(receipt.version, expected.version);
  assert.equal(receipt.target, target);
  assert.equal(receipt.sourceCommit, expected.commit);
  assert.equal(receipt.sourceDirty, false);
  assert.equal(receipt.ciRunId, expected.runId);
  assert.equal(receipt.ciRunAttempt, expected.runAttempt);
  assert.equal(receipt.mode, mode);
  assert.equal(receipt.releaseParity, true);
}

function isStrictlyNewer(version, baseline) {
  if (typeof version !== 'string' || !/^\d+\.\d+\.\d+$/.test(version)) return false;
  const candidate = version.split('.').map(Number);
  const previous = baseline.split('.').map(Number);
  if (!candidate.every(Number.isSafeInteger)) return false;
  for (let i = 0; i < 3; i++) {
    if (candidate[i] !== previous[i]) return candidate[i] > previous[i];
  }
  return false;
}

function verifyInstalledAcceptance(acceptance, expected, target, artifacts, build) {
  identity(acceptance, expected, target, 'lnwjud-native-installed-acceptance', 'target-native-installed');
  const [platform] = target.split('-');
  assert.equal(acceptance.passed, true);
  exactNames(acceptance.checks, requiredChecks[platform], 'Missing installed acceptance for ' + target);
  const order = items => [...items].sort((a, b) => a.name.localeCompare(b.name));
  assert.deepEqual(order(acceptance.artifacts), order(artifacts), 'Installed acceptance does not bind the exact package bytes');
  assert.equal(acceptance.desktopSha256, build.desktopSha256);
  assert.equal(acceptance.runtimeSha256, build.runtimeSha256);
  if (platform === 'win32') {
    const signing = acceptance.signing;
    assert.equal(typeof signing?.publisherConfigured, 'boolean');
    for (const name of ['setup', 'portable']) {
      assert.ok(signing.publisherConfigured ? signing[name] === 'Valid' : ['Valid', 'NotSigned'].includes(signing[name]), 'Invalid Windows signing evidence');
    }
    const updater = acceptance.updater;
    assert.ok(['controlled-fixture', 'public-release'].includes(updater?.mode), 'Updater acceptance must distinguish a fixture from a public upgrade');
    assert.equal(updater.sourceVersion, expected.version);
    assert.equal(updater.sourcePackageSha256, artifacts.find(item => item.name === `lnwjud-Setup-${expected.version}.exe`).sha256);
    assert.ok(isStrictlyNewer(updater.targetVersion, expected.version), 'Updater fixture must use a genuinely newer version');
    assert.match(updater.targetPackageSha256, hashPattern);
    assert.notEqual(updater.targetPackageSha256, updater.sourcePackageSha256);
    assert.equal(updater.targetDigestVerified, true);
    assert.equal(updater.explicitClicks, 1);
    assert.equal(updater.interactiveInstallerPrompts, 0);
    assert.equal(updater.resultVersion, updater.targetVersion);
    for (const key of ['appClosed', 'restarted', 'healthy', 'profileRetained', 'tunnelRestored', 'rollbackVerified', 'rollbackHealthy', 'rollbackTunnelRestored']) {
      assert.equal(updater[key], true, 'Missing updater observation: ' + key);
    }
  } else if (platform === 'darwin') {
    const signing = acceptance.signing;
    assert.ok(['ad-hoc', 'developer-id'].includes(signing?.mode));
    assert.equal(signing.verified, true);
    if (signing.mode === 'developer-id') assert.equal(signing.notarized, true);
  }
}

export async function collectNativeReleaseAssets({ staging, output, expected, contracts }) {
  assert.match(expected.version, /^6\.\d+\.\d+$|^[7-9]\.\d+\.\d+$|^[1-9]\d+\.\d+\.\d+$/);
  assert.match(expected.commit, /^[a-f0-9]{40}$/);
  assert.match(expected.runId, idPattern);
  assert.match(expected.runAttempt, idPattern);
  staging = resolve(staging);
  output = resolve(output);
  const destinationRelative = relative(staging, output);
  assert.ok(destinationRelative === '..' || destinationRelative.startsWith('..' + sep) || isAbsolute(destinationRelative), 'Publication output must be outside staging');
  await ordinary(staging, true);
  exactNames(await readdir(staging), targets, 'All five native release targets are required');
  const verified = [];
  for (const target of targets) {
    const [platform, arch] = target.split('-');
    const root = join(staging, target);
    await ordinary(root, true);
    const names = assetNames(expected.version, platform, arch);
    exactNames(await readdir(root), [...names, 'NATIVE-PROVENANCE.json', 'native-parity.json', 'native-acceptance.json'], 'Unexpected or missing native bundle files for ' + target);
    const provenancePath = join(root, 'NATIVE-PROVENANCE.json');
    const parityPath = join(root, 'native-parity.json');
    const acceptancePath = join(root, 'native-acceptance.json');
    const { value: provenance, evidence: provenanceDigest } = await readReceipt(provenancePath);
    identity(provenance, expected, target, 'lnwjud-native-production', 'release');
    const build = provenance.desktopBuild;
    verifyBuildInfo(build, expected.version);
    assert.match(build.desktopSha256, hashPattern);
    assert.match(build.runtimeSha256, hashPattern);
    const { value: parity, evidence: parityDigest } = await readReceipt(parityPath);
    assert.equal(parity.sourceCommit, expected.commit);
    assert.equal(parity.sourceDirty, false);
    assert.equal(parity.target, target);
    assert.equal(parity.ciRunId, expected.runId);
    assert.equal(parity.ciRunAttempt, expected.runAttempt);
    verifyParityEvidence(parity, build, build, contracts);
    assert.deepEqual(provenance.parity, parityDigest, 'Parity receipt digest mismatch for ' + target);
    exactNames(provenance.artifacts?.map(entry => entry.name), names, 'Wrong production package inventory for ' + target);
    const { value: acceptance, evidence: acceptanceDigest } = await readReceipt(acceptancePath);
    assert.deepEqual(provenance.acceptance, acceptanceDigest, 'Installed acceptance digest mismatch for ' + target);
    verifyInstalledAcceptance(acceptance, expected, target, provenance.artifacts, build);
    const files = [];
    for (const name of names) {
      const artifact = provenance.artifacts.find(entry => entry.name === name);
      const actual = await digest(join(root, name));
      assert.deepEqual(actual, { sizeBytes: artifact.sizeBytes, sha256: artifact.sha256 }, 'Artifact hash or size mismatch: ' + name);
      files.push({ name, path: join(root, name), ...actual });
    }
    for (const [name, path, evidence] of [[`NATIVE-PROVENANCE-${target}.json`, provenancePath, provenanceDigest],
      [`NATIVE-PARITY-${target}.json`, parityPath, parityDigest], [`NATIVE-ACCEPTANCE-${target}.json`, acceptancePath, acceptanceDigest]]) {
      files.push({ name, path, ...evidence });
    }
    verified.push({ target, files });
  }
  // Validate every target before touching the publication directory.
  await mkdir(output, { recursive: true });
  await ordinary(output, true);
  assert.equal((await readdir(output)).length, 0, 'Native release output must be empty');
  const payload = [];
  for (const bundle of verified) {
    for (const { name, path, sizeBytes, sha256 } of bundle.files) {
      const destination = join(output, name);
      await copyFile(path, destination, constants.COPYFILE_EXCL);
      assert.deepEqual(await digest(destination), { sizeBytes, sha256 }, 'Copied release asset changed: ' + name);
      payload.push({ name, sizeBytes, sha256 });
    }
  }
  payload.sort((a, b) => a.name.localeCompare(b.name));
  const manifest = { schemaVersion: 1, product: 'lnwjud', host: 'tauri', version: expected.version,
    sourceCommit: expected.commit, ciRunId: expected.runId, ciRunAttempt: expected.runAttempt,
    targets: verified.map(({ target, files }) => ({ target, assets: files.map(({ name }) => name) })), assets: payload };
  const manifestPath = join(output, 'RELEASE_MANIFEST.json');
  await writeFile(manifestPath, JSON.stringify(manifest, null, 2) + '\n', { flag: 'wx' });
  const files = [...payload, { name: 'RELEASE_MANIFEST.json', ...await digest(manifestPath) }].sort((a, b) => a.name.localeCompare(b.name));
  await writeFile(join(output, 'SHA256SUMS.txt'), files.map(({ name, sha256 }) => sha256 + '  ' + name).join('\n') + '\n', { flag: 'wx' });
  return manifest;
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  const root = resolve(import.meta.dirname, '..');
  const { version } = await json(join(root, 'package.json'));
  // Only the protected tag workflow may invoke the production CLI. Unit
  // tests use the exported structural validator, not a publication workflow.
  assert.equal(process.env.GITHUB_ACTIONS, 'true');
  assert.equal(process.env.GITHUB_REPOSITORY, 'engasnm111/lnwjud');
  assert.equal(process.env.GITHUB_REF, 'refs/tags/v' + version);
  assert.equal(process.env.GITHUB_SHA, process.env.LNWJUD_RELEASE_COMMIT);
  const expected = { version, commit: process.env.LNWJUD_RELEASE_COMMIT, runId: process.env.LNWJUD_RELEASE_CI_RUN_ID, runAttempt: process.env.LNWJUD_RELEASE_CI_RUN_ATTEMPT };
  const contracts = {
    ipc: await readFile(join(root, 'packages/ipc-contracts/src/index.ts'), 'utf8'),
    mcp: await readFile(join(root, 'docs/architecture/TOOL_CONTRACT.md'), 'utf8'),
    nativeCatalog: await json(join(root, 'config/native-tool-catalog.json')),
  };
  await collectNativeReleaseAssets({ staging: process.env.LNWJUD_RELEASE_STAGING_DIRECTORY,
    output: process.env.LNWJUD_RELEASE_ASSETS_DIRECTORY, expected, contracts });
  process.stdout.write('Collected verified native production bundles for ' + expected.version + '\n');
}
