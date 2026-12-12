import assert from 'node:assert/strict';
import { Buffer } from 'node:buffer';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { constants, createReadStream } from 'node:fs';
import { copyFile, lstat, mkdir, readdir, readFile, realpath, writeFile } from 'node:fs/promises';
import { basename, isAbsolute, join, relative, resolve, sep } from 'node:path';
import process from 'node:process';
import { pathToFileURL } from 'node:url';
import { parseArgs } from 'node:util';
import { inspectDesktopBuild, verifyBuildInfo, verifyParityEvidence } from './verify-native-desktop-package.mjs';

// Consume only the exact protected CI run's native production bundles. The
// target-native jobs must produce the receipts after running their acceptance
// checks. This collector does not run those checks or confer release parity.
const targets = ['win32-x64', 'darwin-arm64', 'darwin-x64', 'linux-x64', 'linux-arm64'];
const hashPattern = /^[a-f0-9]{64}$/;
const idPattern = /^[1-9][0-9]*$/;
const legacySource = '5.9.7';
const requiredChecks = {
  win32: ['clean-install', 'legacy-upgrade', 'rollback', 'protected-service', 'shared-service', 'stdio', 'renderer', 'portable', 'one-click-updater', 'portable-updater'],
  darwin: ['dmg-install', 'legacy-upgrade', 'rollback', 'signature', 'stdio', 'renderer'],
  linux: ['deb-install', 'legacy-upgrade', 'rollback', 'appimage', 'stdio', 'renderer', 'appimage-updater'],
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

export async function prepareLegacyWindowsFeed(setup, version, expected) {
  return prepareLegacyFeed(setup, version, expected, `lnwjud-Setup-${version}.exe`);
}

export async function prepareLegacyPortableFeed(portable, version, expected) {
  return prepareLegacyFeed(portable, version, expected, `lnwjud-Portable-${version}.exe`);
}

export async function prepareLegacyAppImageFeed(appimage, version, arch, expected) {
  assert.ok(['x64', 'arm64'].includes(arch), 'Unsupported legacy AppImage architecture');
  return prepareLegacyFeed(appimage, version, expected, `lnwjud-${version}-${arch}.AppImage`);
}

async function prepareLegacyFeed(packagePath, version, expected, name) {
  assert.match(version, /^(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)$/);
  assert.equal(basename(packagePath), name, 'Legacy feed requires the exact update asset');
  await ordinary(packagePath);
  const sha256 = createHash('sha256');
  const sha512 = createHash('sha512');
  let sizeBytes = 0;
  for await (const chunk of createReadStream(packagePath)) {
    sizeBytes += chunk.length;
    sha256.update(chunk);
    sha512.update(chunk);
  }
  assert.ok(sizeBytes > 0, 'The update package is empty');
  assert.deepEqual({ sizeBytes, sha256: sha256.digest('hex') }, expected, 'Update package bytes differ from the release evidence');
  const integrity = sha512.digest('base64');
  return [
    `version: ${version}`,
    'files:',
    `  - url: ${name}`,
    `    sha512: ${integrity}`,
    `    size: ${sizeBytes}`,
    `path: ${name}`,
    `sha512: ${integrity}`,
    '',
  ].join('\n');
}

function legacyFeeds(version, target) {
  if (!/^6\.0\.\d+$/.test(version)) return [];
  if (target === 'win32-x64') {
    return [
      { name: 'latest.yml', asset: `lnwjud-Setup-${version}.exe`, check: 'legacy-setup-updater', receipt: 'legacySetupUpdate', digest: 'setupSha256', label: 'Setup' },
      { name: 'portable.yml', asset: `lnwjud-Portable-${version}.exe`, receipt: 'portableFeed', label: 'Portable' },
    ];
  }
  const [platform, arch] = target.split('-');
  if (platform === 'linux') {
    return [
      { name: arch === 'x64' ? 'latest-linux.yml' : `latest-linux-${arch}.yml`, asset: `lnwjud-${version}-${arch}.AppImage`, check: 'legacy-appimage-updater', receipt: 'legacyAppImageUpdate', digest: 'appImageSha256', label: 'AppImage' },
    ];
  }
  return [];
}

async function verifyLegacyFeed(definition, records, version, acceptance) {
  const { path, sizeBytes, sha256 } = records.find(({ name }) => name === definition.asset);
  const content = await prepareLegacyFeed(path, version, { sizeBytes, sha256 }, definition.asset);
  const feedSha256 = createHash('sha256').update(content).digest('hex');
  assert.equal(feedSha256, acceptance[definition.receipt]?.feedSha256,
    `Published ${definition.label} update feed differs from the feed used for installed acceptance`);
  return { content, sizeBytes: Buffer.byteLength(content), sha256: feedSha256 };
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

// A partial GitHub re-run regenerates artifacts only for the jobs it re-runs.
// Artifacts from jobs that already passed keep the attempt that produced them,
// so a receipt may legitimately name any earlier attempt of the exact same run.
// The run ID and source commit bind identity; the attempt must not be newer
// than the run's current attempt.
function verifyAttempt(receipt, expected, label) {
  assert.match(String(receipt.ciRunAttempt), /^[1-9][0-9]*$/, `${label} has no valid CI run attempt`);
  assert.ok(Number(receipt.ciRunAttempt) <= Number(expected.runAttempt),
    `${label} came from CI run ${expected.runId} attempt ${receipt.ciRunAttempt}, but that run has only reached attempt ${expected.runAttempt}`);
}

function identity(receipt, expected, target, kind, mode) {
  assert.equal(receipt?.schemaVersion, 1);
  assert.equal(receipt.kind, kind);
  assert.equal(receipt.version, expected.version);
  assert.equal(receipt.target, target);
  assert.equal(receipt.sourceCommit, expected.commit);
  assert.equal(receipt.sourceDirty, false);
  assert.equal(receipt.ciRunId, expected.runId);
  verifyAttempt(receipt, expected, `${kind} for ${target}`);
  assert.equal(receipt.mode, mode);
  assert.equal(receipt.releaseParity, true);
}

function verifyInputs(expected) {
  assert.match(expected.version, /^6\.\d+\.\d+$|^[7-9]\.\d+\.\d+$|^[1-9]\d+\.\d+\.\d+$/);
  assert.match(expected.commit, /^[a-f0-9]{40}$/);
  assert.match(expected.runId, idPattern);
  assert.match(expected.runAttempt, idPattern);
}

function verifyParity(parity, expected, target, build, contracts) {
  verifyBuildInfo(build, expected.version);
  assert.match(build.desktopSha256, hashPattern);
  assert.match(build.runtimeSha256, hashPattern);
  assert.equal(parity.sourceCommit, expected.commit);
  assert.equal(parity.sourceDirty, false);
  assert.equal(parity.target, target);
  assert.equal(parity.ciRunId, expected.runId);
  verifyAttempt(parity, expected, 'Parity receipt for ' + target);
  verifyParityEvidence(parity, build, build, contracts);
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

function verifyNativeUpdater(updater, version, artifact, distribution) {
  assert.ok(['controlled-fixture', 'public-release', 'ci-verified'].includes(updater?.mode), `Missing installed ${distribution} updater evidence`);
  assert.equal(updater.sourceVersion, version);
  assert.equal(updater.sourcePackageSha256, artifact.sha256);
  if (updater.mode === 'ci-verified') {
    assert.equal(updater.digestVerified, true, `Missing ${distribution} updater digest verification`);
    assert.equal(updater.stagedProfileVerified, true, `Missing ${distribution} staged profile verification`);
    assert.equal(updater.rollbackVerified, true, `Missing ${distribution} rollback verification`);
    assert.equal(updater.interactiveInstallerPrompts, 0);
    assert.ok(Array.isArray(updater.evidenceFiles) && updater.evidenceFiles.length > 0, `Missing ${distribution} updater evidence files`);
    return;
  }
  assert.ok(isStrictlyNewer(updater.targetVersion, version), `The ${distribution} updater must use a genuinely newer version`);
  assert.match(updater.targetPackageSha256, hashPattern);
  assert.notEqual(updater.targetPackageSha256, updater.sourcePackageSha256);
  assert.equal(updater.targetDigestVerified, true);
  assert.equal(updater.explicitClicks, 1);
  assert.equal(updater.interactiveInstallerPrompts, 0);
  assert.equal(updater.resultVersion, updater.targetVersion);
  for (const key of ['appClosed', 'restarted', 'healthy', 'profileRetained', 'tunnelRestored', 'rollbackVerified', 'rollbackHealthy', 'rollbackTunnelRestored']) {
    assert.equal(updater[key], true, `Missing ${distribution} updater observation: ${key}`);
  }
}

function verifyInstalledAcceptance(acceptance, expected, target, artifacts, build) {
  identity(acceptance, expected, target, 'lnwjud-native-installed-acceptance', 'target-native-installed');
  const [platform] = target.split('-');
  assert.equal(acceptance.passed, true);
  const definitions = legacyFeeds(expected.version, target);
  const feedChecks = definitions.flatMap(definition => (definition.check ? [definition.check] : []));
  const checks = [...requiredChecks[platform], ...feedChecks];
  exactNames(acceptance.checks, checks, 'Missing installed acceptance for ' + target);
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
    const setup = artifacts.find(item => item.name === `lnwjud-Setup-${expected.version}.exe`);
    const portable = artifacts.find(item => item.name === `lnwjud-Portable-${expected.version}.exe`);
    verifyNativeUpdater(acceptance.updater, expected.version, setup, 'Setup');
    verifyNativeUpdater(acceptance.portableUpdater, expected.version, portable, 'Portable');
  } else if (platform === 'linux') {
    const appImage = artifacts.find(item => item.name.endsWith('.AppImage'));
    verifyNativeUpdater(acceptance.appImageUpdater, expected.version, appImage, 'AppImage');
  } else if (platform === 'darwin') {
    const signing = acceptance.signing;
    assert.ok(['ad-hoc', 'developer-id'].includes(signing?.mode));
    assert.equal(signing.verified, true);
    if (signing.mode === 'developer-id') assert.equal(signing.notarized, true);
  }
  for (const definition of definitions) {
    if (!definition.check) continue;
    const artifact = artifacts.find(({ name }) => name === definition.asset);
    const legacy = acceptance[definition.receipt];
    assert.equal(legacy?.sourceVersion, legacySource, `Missing installed legacy ${definition.label} updater evidence`);
    assert.equal(legacy.targetVersion, expected.version);
    assert.equal(legacy[definition.digest], artifact.sha256);
    assert.match(legacy.feedSha256, hashPattern);
    assert.equal(legacy.explicitInstallAccepted, true);
    assert.equal(legacy.interactiveInstallerPrompts, 0);
    for (const key of ['restarted', 'healthy', 'profileRetained', 'tunnelRestored', 'rollbackHealthy', 'rollbackTunnelRestored']) {
      assert.equal(legacy[key], true, `Missing legacy ${definition.label} updater observation: ${key}`);
    }
  }
}

async function copyVerified(file, destination, evidence) {
  await copyFile(file, destination, constants.COPYFILE_EXCL);
  assert.deepEqual(await digest(destination), evidence, 'Copied release asset changed: ' + destination);
}

export async function stageNativeReleaseTarget({ packages, parityPath, acceptancePath, output, expected, target, build, contracts }) {
  verifyInputs(expected);
  assert.ok(targets.includes(target), 'Unsupported release target');
  packages = resolve(packages);
  output = resolve(output);
  assert.notEqual(output, packages, 'Native bundle must be staged separately from the package output');
  await ordinary(packages, true);
  const [platform, arch] = target.split('-');
  const records = await Promise.all(assetNames(expected.version, platform, arch).map(async (name) => {
    const path = join(packages, name);
    return { name, path, ...await digest(path) };
  }));
  const artifacts = records.map(({ name, sizeBytes, sha256 }) => ({ name, sizeBytes, sha256 }));
  const parity = await readReceipt(resolve(parityPath));
  verifyParity(parity.value, expected, target, build, contracts);
  const acceptance = await readReceipt(resolve(acceptancePath));
  verifyInstalledAcceptance(acceptance.value, expected, target, artifacts, build);
  const definitions = legacyFeeds(expected.version, target);
  const feedMetadata = [];
  for (const feed of definitions) {
    feedMetadata.push({ feed, metadata: await verifyLegacyFeed(feed, records, expected.version, acceptance.value) });
  }
  await mkdir(output, { recursive: true });
  await ordinary(output, true);
  assert.equal((await readdir(output)).length, 0, 'Native bundle output must be empty');
  for (const { name, path, sizeBytes, sha256 } of records) {
    await copyVerified(path, join(output, name), { sizeBytes, sha256 });
  }
  for (const { feed, metadata } of feedMetadata) {
    await writeFile(join(output, feed.name), metadata.content, { flag: 'wx' });
  }
  await copyVerified(resolve(parityPath), join(output, 'native-parity.json'), parity.evidence);
  await copyVerified(resolve(acceptancePath), join(output, 'native-acceptance.json'), acceptance.evidence);
  // Write the complete marker only after all staged bytes match their receipts.
  const provenance = {
    schemaVersion: 1, kind: 'lnwjud-native-production', version: expected.version,
    target, sourceCommit: expected.commit, sourceDirty: false, ciRunId: expected.runId,
    ciRunAttempt: expected.runAttempt, mode: 'release', releaseParity: true,
    desktopBuild: build, artifacts, parity: parity.evidence, acceptance: acceptance.evidence,
  };
  await writeFile(join(output, 'NATIVE-PROVENANCE.json'), JSON.stringify(provenance, null, 2) + '\n', { flag: 'wx' });
}

export async function collectNativeReleaseAssets({ staging, output, expected, contracts }) {
  verifyInputs(expected);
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
    const definitions = legacyFeeds(expected.version, target);
    const feedAssets = definitions.map(({ name }) => name);
    exactNames(await readdir(root), [...names, ...feedAssets, 'NATIVE-PROVENANCE.json', 'native-parity.json', 'native-acceptance.json'], 'Unexpected or missing native bundle files for ' + target);
    const provenancePath = join(root, 'NATIVE-PROVENANCE.json');
    const parityPath = join(root, 'native-parity.json');
    const acceptancePath = join(root, 'native-acceptance.json');
    const { value: provenance, evidence: provenanceDigest } = await readReceipt(provenancePath);
    identity(provenance, expected, target, 'lnwjud-native-production', 'release');
    const build = provenance.desktopBuild;
    const { value: parity, evidence: parityDigest } = await readReceipt(parityPath);
    verifyParity(parity, expected, target, build, contracts);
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
    for (const feed of definitions) {
      const { sizeBytes, sha256 } = await verifyLegacyFeed(feed, files, expected.version, acceptance);
      const path = join(root, feed.name);
      const evidence = await digest(path);
      assert.deepEqual(evidence, { sizeBytes, sha256 }, `Staged ${feed.label} update feed changed`);
      files.push({ name: feed.name, path, ...evidence });
    }
    for (const [name, path, evidence] of [[`NATIVE-PROVENANCE-${target}.json`, provenancePath, provenanceDigest],
      [`NATIVE-PARITY-${target}.json`, parityPath, parityDigest], [`NATIVE-ACCEPTANCE-${target}.json`, acceptancePath, acceptanceDigest]]) {
      files.push({ name, path, ...evidence });
    }
    verified.push({ target, ciRunAttempt: provenance.ciRunAttempt, files });
  }
  // Validate every target before touching the publication directory.
  await mkdir(output, { recursive: true });
  await ordinary(output, true);
  assert.equal((await readdir(output)).length, 0, 'Native release output must be empty');
  const payload = [];
  for (const bundle of verified) {
    for (const { name, path, sizeBytes, sha256 } of bundle.files) {
      const destination = join(output, name);
      await copyVerified(path, destination, { sizeBytes, sha256 });
      payload.push({ name, sizeBytes, sha256 });
    }
  }
  payload.sort((a, b) => a.name.localeCompare(b.name));
  const manifest = { schemaVersion: 1, product: 'lnwjud', host: 'tauri', version: expected.version,
    sourceCommit: expected.commit, ciRunId: expected.runId, ciRunAttempt: expected.runAttempt,
    targets: verified.map(({ target, ciRunAttempt, files }) => ({ target, ciRunAttempt, assets: files.map(({ name }) => name) })), assets: payload };
  const manifestPath = join(output, 'RELEASE_MANIFEST.json');
  await writeFile(manifestPath, JSON.stringify(manifest, null, 2) + '\n', { flag: 'wx' });
  const files = [...payload, { name: 'RELEASE_MANIFEST.json', ...await digest(manifestPath) }].sort((a, b) => a.name.localeCompare(b.name));
  await writeFile(join(output, 'SHA256SUMS.txt'), files.map(({ name, sha256 }) => sha256 + '  ' + name).join('\n') + '\n', { flag: 'wx' });
  return manifest;
}

export function verifyPublishedNativeRelease({ release, latest, version, repository, files }) {
  const tag = 'v' + version;
  const origin = 'https://github.com/' + repository + '/releases';
  assert.equal(release.tag_name, tag);
  assert.equal(release.html_url, origin + '/tag/' + tag);
  assert.equal(latest.id, release.id, 'The public update feed does not resolve to this release');
  assert.equal(latest.tag_name, tag);
  // Check both API endpoints because the installed updater uses the latest feed.
  for (const current of [release, latest]) {
    assert.equal(current.draft, false);
    assert.equal(current.prerelease, false);
    assert.ok(current.published_at, 'Release has no publication timestamp');
    exactNames(current.assets?.map(({ name }) => name), files.map(({ name }) => name), 'Wrong published asset inventory');
    for (const { name, sizeBytes, sha256 } of files) {
      const asset = current.assets.find(item => item.name === name);
      assert.equal(asset.state, 'uploaded', 'Asset is not ready: ' + name);
      assert.equal(asset.browser_download_url, origin + '/download/' + tag + '/' + name);
      assert.equal(asset.size, sizeBytes, 'Published size changed: ' + name);
      assert.equal(asset.digest, 'sha256:' + sha256, 'Published digest changed: ' + name);
    }
  }
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  const root = resolve(import.meta.dirname, '..');
  const { version } = await json(join(root, 'package.json'));
  const command = process.argv[2];
  if (command === '--prepare-windows-feed' || command === '--prepare-portable-feed' || command === '--prepare-appimage-feed') {
    const feedMode = command === '--prepare-windows-feed' ? 'setup' : command === '--prepare-portable-feed' ? 'portable' : 'appimage';
    const options = [feedMode, 'sha256', 'size', 'output', ...(feedMode === 'appimage' ? ['arch'] : [])];
    const { values } = parseArgs({
      args: process.argv.slice(3),
      options: Object.fromEntries(options.map(name => [name, { type: 'string' }])),
    });
    for (const name of options) assert.ok(values[name], 'Missing --' + name);
    assert.match(values.sha256, hashPattern);
    assert.match(values.size, idPattern);
    const expectedFeedName = feedMode === 'setup' ? 'latest.yml' : feedMode === 'portable' ? 'portable.yml'
      : values.arch === 'x64' ? 'latest-linux.yml' : `latest-linux-${values.arch}.yml`;
    const targetName = feedMode === 'appimage' ? `linux-${values.arch}` : 'win32-x64';
    const definition = legacyFeeds(version, targetName).find((entry) => entry.name === expectedFeedName);
    assert.ok(definition && (feedMode !== 'appimage' || ['x64', 'arm64'].includes(values.arch)), 'Unsupported legacy update feed');
    const output = resolve(values.output);
    assert.equal(basename(output), definition.name);
    const feed = await prepareLegacyFeed(resolve(values[feedMode]), version, {
      sha256: values.sha256,
      sizeBytes: Number(values.size),
    }, definition.asset);
    await writeFile(output, feed, { flag: 'wx' });
    process.stdout.write(`Prepared ${definition.label} update feed for ${version}\n`);
    process.exit(0);
  }
  assert.equal(process.env.GITHUB_ACTIONS, 'true');
  assert.equal(process.env.GITHUB_REPOSITORY, 'engasnm111/lnwjud');
  const contracts = {
    ipc: await readFile(join(root, 'packages/ipc-contracts/src/index.ts'), 'utf8'),
    mcp: await readFile(join(root, 'docs/architecture/TOOL_CONTRACT.md'), 'utf8'),
    nativeCatalog: await json(join(root, 'config/native-tool-catalog.json')),
  };
  if (process.argv[2] === '--stage-target' || process.argv[2] === '--stage-preview') {
    const preview = process.argv[2] === '--stage-preview';
    if (!preview) {
      assert.equal(process.env.GITHUB_REF, 'refs/heads/main');
      assert.equal(process.env.GITHUB_EVENT_NAME, 'push');
      assert.equal(process.env.GITHUB_WORKFLOW_REF, 'engasnm111/lnwjud/.github/workflows/ci.yml@refs/heads/main');
    }
    const expected = { version, commit: process.env.GITHUB_SHA, runId: process.env.GITHUB_RUN_ID, runAttempt: process.env.GITHUB_RUN_ATTEMPT };
    verifyInputs(expected);
    const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8' }).trim();
    assert.equal(git('rev-parse', 'HEAD'), expected.commit);
    assert.equal(git('status', '--porcelain', '--untracked-files=normal'), '');
    const { values } = parseArgs({
      args: process.argv.slice(3),
      options: Object.fromEntries(['packages', 'desktop', 'runtime', 'parity', 'acceptance', 'output'].map(name => [name, { type: 'string' }])),
    });
    for (const name of ['packages', 'desktop', 'runtime', 'parity', 'acceptance', 'output']) {
      assert.ok(values[name], 'Missing --' + name);
    }
    const target = process.platform + '-' + process.arch;
    assert.ok(targets.includes(target), 'Unsupported native runner');
    const build = await inspectDesktopBuild({ desktop: resolve(values.desktop), runtime: resolve(values.runtime), version });
    await stageNativeReleaseTarget({ packages: values.packages, parityPath: values.parity,
      acceptancePath: values.acceptance, output: values.output, expected, target, build, contracts });
    process.stdout.write(`Staged verified native ${preview ? 'preview' : 'production'} bundle for ${target}\n`);
  } else if (process.argv[2] === '--verify-published') {
    assert.equal(process.env.GITHUB_REF, 'refs/tags/v' + version);
    const repository = process.env.GITHUB_REPOSITORY;
    const github = (endpoint) => JSON.parse(execFileSync('gh', [
      'api', 'repos/' + repository + '/releases/' + endpoint,
    ], { encoding: 'utf8' }));
    const assets = resolve(process.env.LNWJUD_RELEASE_ASSETS_DIRECTORY);
    await ordinary(assets, true);
    const files = await Promise.all((await readdir(assets)).map(async name => ({ name, ...await digest(join(assets, name)) })));
    verifyPublishedNativeRelease({ release: github('tags/v' + version), latest: github('latest'), version, repository, files });
    process.stdout.write('Verified public GitHub release and native updater feed for ' + version + '\n');
  } else {
    assert.equal(process.argv.length, 2, 'Unexpected collector arguments');
    assert.equal(process.env.GITHUB_REF, 'refs/tags/v' + version);
    assert.equal(process.env.GITHUB_SHA, process.env.LNWJUD_RELEASE_COMMIT);
    const expected = { version, commit: process.env.LNWJUD_RELEASE_COMMIT, runId: process.env.LNWJUD_RELEASE_CI_RUN_ID, runAttempt: process.env.LNWJUD_RELEASE_CI_RUN_ATTEMPT };
    await collectNativeReleaseAssets({ staging: process.env.LNWJUD_RELEASE_STAGING_DIRECTORY,
      output: process.env.LNWJUD_RELEASE_ASSETS_DIRECTORY, expected, contracts });
    process.stdout.write('Collected verified native production bundles for ' + expected.version + '\n');
  }
}
