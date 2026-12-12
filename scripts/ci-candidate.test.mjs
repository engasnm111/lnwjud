import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { URL } from 'node:url';
import { assertContext, changedPaths, listedItems, reconcile, resolveSelection, select, verifyStaging } from './ci-candidate.mjs';

const sha = 'a'.repeat(40);
const newer = 'b'.repeat(40);
const version = '6.1.2';
const repository = { full_name: 'engasnm111/lnwjud', id: 1329830515 };
const targets = ['win32-x64', 'darwin-arm64', 'darwin-x64', 'linux-x64', 'linux-arm64'];
const requested = { CI_RUN_ID: '101', CI_RUN_ATTEMPT: '2', GITHUB_RUN_ID: '202' };
const push = { GITHUB_SHA: newer, BEFORE_SHA: sha };
const hashes = ['Setup', 'Portable'].map(kind => createHash('sha256').update(kind).digest('hex'));
const description = `sha256 ${hashes.join(' ')}`;
const current = (base, tip) => {
  assert.equal(base, tip);
  return [];
};
const code = () => ['apps/desktop/src/main.ts'];
const docs = () => ['docs/development/RELEASE_PROCESS.md'];
const history = () => new Set([newer, sha]);

function fixture() {
  const source = {
    repository, head_repository: repository, path: '.github/workflows/ci.yml', event: 'push',
    head_branch: 'main', head_sha: sha, id: 101, run_attempt: 2, status: 'completed', conclusion: 'success',
  };
  const selector = {
    ...source, id: 202, event: 'workflow_dispatch', path: '.github/workflows/select-candidate.yml',
    display_title: 'Select CI 101 attempt 2',
  };
  const jobs = targets.map(target => ({
    name: `Native Production Release (${target})`, run_id: 101, run_attempt: 2, head_sha: sha,
    status: 'completed', conclusion: 'success',
  }));
  const artifacts = targets.map((target, index) => ({
    name: `native-production-${target}-${sha}`, id: 301 + index, digest: `sha256:${hashes[0]}`,
    expired: false, expires_at: '2099-01-02T03:04:05Z',
    workflow_run: { id: 101, head_sha: sha, head_branch: 'main', repository_id: repository.id, head_repository_id: repository.id },
  }));
  const selected = {
    context: 'lnwjud/selected/101/2/301', description, state: 'success', id: 401,
    target_url: 'https://github.com/engasnm111/lnwjud/actions/runs/202', creator: { login: 'github-actions[bot]' },
  };
  const statuses = [selected];
  const main = { name: 'main', protected: true, commit: { sha } };
  const running = [];
  const writes = [];
  const api = {
    get(path) {
      if (path === 'branches/main') return main;
      if (path === 'actions/runs/101') return source;
      if (path === 'actions/runs/202') return selector;
      assert.fail(`Unexpected read ${path}`);
    },
    list(path, field) {
      if (path === 'actions/runs/101/attempts/2/jobs' && field === 'jobs') return jobs;
      if (path === 'actions/runs/101/artifacts' && field === 'artifacts') return artifacts;
      if (path === `commits/${sha}/statuses`) return statuses;
      if (path.startsWith('actions/workflows/ci.yml/runs?branch=main&event=push&status=') && field === 'workflow_runs') {
        return running.filter(run => path.endsWith('=' + run.status));
      }
      assert.fail(`Unexpected list ${path}`);
    },
    post(path, body) {
      writes.push(path);
      if (path === `statuses/${sha}`) {
        const status = { ...body, id: 402, creator: selected.creator };
        statuses.unshift(status);
        return status;
      }
      assert.equal(path, 'actions/runs/101/cancel');
    },
  };
  return { api, source, selector, jobs, artifacts, selected, statuses, main, running, writes };
}

async function bundles(t) {
  const root = await mkdtemp(join(tmpdir(), 'lnwjud-ci-candidate-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  const artifacts = ['Setup', 'Portable'].map((name, index) => ({
    name: `lnwjud-${name}-${version}.exe`, sizeBytes: name.length, sha256: hashes[index],
  }));
  for (const target of targets) {
    const directory = join(root, target);
    await mkdir(directory);
    const common = { ciRunId: '101', ciRunAttempt: '2', version, sourceCommit: sha, sourceDirty: false, releaseParity: true, target };
    const records = {
      'NATIVE-PROVENANCE.json': { ...common, kind: 'lnwjud-native-production', mode: 'release', artifacts },
      'native-acceptance.json': { ...common, kind: 'lnwjud-native-installed-acceptance', passed: true, artifacts },
      'native-parity.json': common,
    };
    for (const [name, record] of Object.entries(records)) await writeFile(join(directory, name), JSON.stringify(record));
  }
  const windows = join(root, 'win32-x64');
  await writeFile(join(windows, artifacts[0].name), 'Setup');
  await writeFile(join(windows, artifacts[1].name), 'Portable');
  return { root, windows };
}

test('a successful Windows job can be selected during the matrix and remains protected after another push', async t => {
  const { windows } = await bundles(t);
  const f = fixture();
  f.statuses.length = 0;
  f.source.status = 'in_progress';
  f.source.conclusion = null;
  f.jobs.length = f.artifacts.length = 1;
  const summary = await select(f.api, requested, version, (id, name) => {
    assert.equal(id, '101');
    assert.equal(name, `native-production-win32-x64-${sha}`);
    return windows;
  }, current);
  assert.deepEqual(f.writes, [`statuses/${sha}`]);
  assert.deepEqual(f.statuses, [{ ...f.selected, id: 402 }]);
  assert.ok(summary.includes('2099-01-02T03:04:05.000Z'));
  assert.ok(summary.includes('/actions/runs/101/artifacts/301'));
  assert.ok(hashes.every(hash => summary.includes(hash)));
  assert.throws(() => resolveSelection(f.api, sha, current), /Release needs successful CI/);
  f.running.push(f.source);
  f.main.commit.sha = newer;
  assert.deepEqual(reconcile(f.api, push, code, history), []);
  assert.deepEqual(f.writes, [`statuses/${sha}`]);
});

test('selection rejects PR, non-main, failed or superseded Windows input before posting a pin', async () => {
  for (const fail of [
    f => { f.source.event = 'pull_request'; },
    f => { f.source.event = 'workflow_dispatch'; },
    f => { f.source.head_branch = 'dev'; },
    f => { f.source.run_attempt++; },
    f => { f.main.protected = false; },
    f => { f.jobs[0].status = 'in_progress'; },
    f => { f.jobs[0].conclusion = 'failure'; },
    f => { f.artifacts[0].expired = true; },
    f => { f.artifacts[0].name = `native-production-preview-win32-x64-${sha}`; },
  ]) {
    const f = fixture();
    fail(f);
    let attempted = false;
    await assert.rejects(select(f.api, requested, version, () => { attempted = true; }, current));
    assert.equal(attempted, false);
    assert.deepEqual(f.writes, []);
  }
  const f = fixture();
  await assert.rejects(select(f.api, requested, version, assert.fail, code), /Select and test a new main build/);
  await assert.rejects(select(f.api, { ...requested, CI_RUN_ID: '101/cancel' }, version, assert.fail, current));
  assert.deepEqual(f.writes, []);
});

test('selection refuses a changed attempt during download or a missing pin read-back', async t => {
  const { windows } = await bundles(t);
  const f = fixture();
  await assert.rejects(select(f.api, requested, version, () => {
    f.source.run_attempt++;
    return windows;
  }, current), /attempt changed/);
  assert.deepEqual(f.writes, []);
  const missing = fixture();
  missing.api.post = () => ({ id: 499 });
  await assert.rejects(select(missing.api, requested, version, () => windows, current));
});

test('reconciliation cancels only an older active unselected main push after an app change', () => {
  const f = fixture();
  f.main.commit.sha = newer;
  f.source.status = 'in_progress';
  f.source.conclusion = null;
  f.statuses.length = 0;
  f.running.push(
    { ...f.source, id: 111, event: 'pull_request' },
    { ...f.source, id: 112, event: 'workflow_dispatch' },
    { ...f.source, id: 113, head_branch: 'dev' },
    { ...f.source, id: 114, head_sha: newer },
    { ...f.source, id: 115, head_sha: 'c'.repeat(40) },
    { ...f.source, id: 116, path: '.github/workflows/release.yml' },
    { ...f.source },
  );
  assert.deepEqual(reconcile(f.api, push, docs, history), []);
  assert.deepEqual(reconcile(f.api, push, code, history), [101]);
  assert.deepEqual(f.writes, ['actions/runs/101/cancel']);
  f.source.run_attempt++;
  assert.deepEqual(reconcile(f.api, push, code, history), []);
  f.source.run_attempt--;
  f.source.status = 'completed';
  assert.deepEqual(reconcile(f.api, push, code, history), []);
  assert.equal(f.writes.length, 1);
});

test('a run can leave the queued search before appearing in the in-progress search', () => {
  const f = fixture();
  f.main.commit.sha = newer;
  f.statuses.length = 0;
  f.source.status = 'in_progress';
  f.source.conclusion = null;
  const list = f.api.list;
  f.api.list = (path, field) => {
    if (path.endsWith('status=queued')) return listedItems([{ total_count: 1, workflow_runs: [] }], field);
    if (path.endsWith('status=in_progress')) return listedItems([{ total_count: 1, workflow_runs: [f.source] }], field);
    return list(path, field);
  };
  assert.deepEqual(reconcile(f.api, push, code, history), [101]);
  assert.deepEqual(f.writes, ['actions/runs/101/cancel']);
});

test('candidate evidence still requires complete job, artifact and valid status pages', () => {
  for (const field of ['jobs', 'artifacts']) {
    assert.throws(() => listedItems([{ total_count: 1, [field]: [] }], field), /Incomplete GitHub listing/);
    assert.deepEqual(listedItems([{ total_count: 2, [field]: [1] }, { total_count: 2, [field]: [2] }], field), [1, 2]);
  }
  assert.throws(() => listedItems([{ total_count: 1 }], 'workflow_runs'), /Invalid GitHub page/);
  assert.throws(() => listedItems([{}]), /Invalid GitHub page/);
  assert.throws(() => listedItems([]), /Missing GitHub pages/);
});

test('a run finishing between inspection and cancellation requires a terminal receipt', () => {
  const f = fixture();
  f.main.commit.sha = newer;
  f.source.status = 'in_progress';
  f.source.conclusion = null;
  f.statuses.length = 0;
  f.running.push(f.source);
  f.api.post = () => { throw Error('API rejected'); };
  assert.throws(() => reconcile(f.api, push, code, history), /API rejected/);
  f.api.post = () => {
    f.source.status = 'completed';
    f.source.conclusion = 'success';
    throw Error('No longer cancellable');
  };
  assert.deepEqual(reconcile(f.api, push, code, history), []);
});

test('failure to read selection state prevents cancellation', () => {
  const f = fixture();
  f.source.status = 'queued';
  f.source.conclusion = null;
  f.running.push(f.source);
  const list = f.api.list;
  f.api.list = (path, field) => {
    if (path.endsWith('/statuses')) throw Error('status unavailable');
    return list(path, field);
  };
  assert.throws(() => reconcile(f.api, push, code, history), /status unavailable/);
  assert.deepEqual(f.writes, []);
});

test('release accepts the tested commit after documentation changes, never the newer docs SHA or an app merge', () => {
  const f = fixture();
  f.main.commit.sha = newer;
  const selected = resolveSelection(f.api, sha, docs);
  assert.equal(selected.LNWJUD_RELEASE_CI_RUN_ID, '101');
  assert.equal(selected.LNWJUD_RELEASE_CI_RUN_ATTEMPT, '2');
  assert.equal(selected.LNWJUD_RELEASE_WINDOWS_HASHES, description);
  assert.throws(() => resolveSelection(f.api, sha, code), /Select and test a new main build/);
  assert.throws(() => resolveSelection(f.api, newer, docs));
  f.artifacts[2].id++;
  assert.notEqual(resolveSelection(f.api, sha, docs).LNWJUD_RELEASE_INVENTORY, selected.LNWJUD_RELEASE_INVENTORY);
  assert.deepEqual(f.writes, []);
});

test('release fails closed on wrong selector, run, attempt, job, artifact, expiry, repository or tag SHA', () => {
  for (const fail of [
    f => { f.statuses.length = 0; },
    f => { f.selected.creator.login = 'another-user'; },
    f => { f.selected.target_url = 'https://example.com/actions/runs/202'; },
    f => { f.selected.description = 'invalid'; },
    f => { f.selector.event = 'push'; },
    f => { f.selector.path = f.source.path; },
    f => { f.selector.head_branch = 'dev'; },
    f => { f.selector.display_title = 'Select CI 102 attempt 2'; },
    f => { f.selector.conclusion = 'failure'; },
    f => { f.source.head_repository = { id: 123 }; },
    f => { f.source.head_sha = newer; },
    f => { f.source.event = 'pull_request'; },
    f => { f.source.run_attempt++; },
    f => { f.source.conclusion = 'cancelled'; },
    f => { f.jobs[2].run_attempt--; },
    f => { f.jobs[4].conclusion = 'skipped'; },
    f => { f.artifacts[0].id++; },
    f => { f.artifacts[1].workflow_run.id++; },
    f => { f.artifacts[2].expires_at = '2000-01-01T00:00:00Z'; },
    f => { f.artifacts[3].name = `native-production-preview-linux-x64-${sha}`; },
    f => { f.artifacts[4].digest = null; },
    f => { f.artifacts.push(f.artifacts[0]); },
    f => { f.artifacts.pop(); },
  ]) {
    const f = fixture();
    fail(f);
    assert.throws(() => resolveSelection(f.api, sha, current), String(fail));
    assert.deepEqual(f.writes, []);
  }
});

test('all fifteen receipts require one exact attempt and the Windows bytes must match the selection', async t => {
  const { root, windows } = await bundles(t);
  const env = { GITHUB_SHA: sha, ...resolveSelection(fixture().api, sha, current) };
  await verifyStaging(root, env, version);
  await assert.rejects(verifyStaging(root, { ...env, LNWJUD_RELEASE_WINDOWS_HASHES: description.replace(hashes[0], hashes[1]) }, version),
    /Windows bytes differ/);
  for (const target of targets) {
    for (const name of ['NATIVE-PROVENANCE.json', 'native-acceptance.json', 'native-parity.json']) {
      const path = join(root, target, name);
      const original = await readFile(path, 'utf8');
      await writeFile(path, JSON.stringify({ ...JSON.parse(original), ciRunAttempt: '1' }));
      await assert.rejects(verifyStaging(root, env, version), /Mixed CI attempts/);
      await writeFile(path, original);
    }
  }
  await writeFile(join(windows, `lnwjud-Setup-${version}.exe`), 'altered');
  await assert.rejects(verifyStaging(root, env, version), /Setup differs/);
});

test('first-parent comparisons preserve reverted code and both sides of a rename', () => {
  const git = args => {
    if (args[0] === 'rev-list') return [newer, sha].join('\n');
    assert.ok(['--first-parent', '--no-renames', '--diff-merges=first-parent', '-z'].every(arg => args.includes(arg)));
    return 'src/app.ts\0README.md\0src/app.ts\0';
  };
  assert.deepEqual(changedPaths(sha, newer, git), ['src/app.ts', 'README.md', 'src/app.ts']);
  assert.throws(() => changedPaths('c'.repeat(40), newer, git), /first-parent/);
});

test('the selector and cancellation worker share a non-replacing queue with separate privileges', async () => {
  const workflow = await readFile(new URL('../.github/workflows/select-candidate.yml', import.meta.url), 'utf8');
  assert.match(workflow, /concurrency:\s+group: lnwjud-main-candidate\s+cancel-in-progress: false\s+queue: max/);
  const [selectJob, reconcileJob] = workflow.split('  reconcile:');
  assert.match(selectJob, /actions: read\s+contents: read\s+statuses: write/);
  assert.match(reconcileJob, /actions: write\s+contents: read\s+statuses: read/);
  assert.doesNotMatch(workflow, /contents: write|pull_request|workflow_run|action-gh-release/);
  const release = await readFile(new URL('../.github/workflows/release.yml', import.meta.url), 'utf8');
  let previous = -1;
  for (const gate of ['ci-candidate.mjs resolve', 'gh run download', 'ci-candidate.mjs verify',
    'collect-native-release-assets.mjs', 'ci-candidate.mjs recheck', 'softprops/action-gh-release']) {
    assert.ok(release.indexOf(gate) > previous, gate);
    previous = release.indexOf(gate);
  }
});

test('control operations require the trusted repository, protected branch and expected event', () => {
  const env = {
    GITHUB_ACTIONS: 'true', GITHUB_REPOSITORY: repository.full_name, GITHUB_REPOSITORY_ID: String(repository.id),
    GITHUB_EVENT_NAME: 'workflow_dispatch', GITHUB_SHA: sha, GITHUB_REF: 'refs/heads/main', GITHUB_RUN_ID: '202',
    GITHUB_REF_PROTECTED: 'true', GITHUB_WORKFLOW_SHA: sha, GH_TOKEN: 'fixture',
    GITHUB_WORKFLOW_REF: 'engasnm111/lnwjud/.github/workflows/select-candidate.yml@refs/heads/main',
  };
  assertContext('select', env, version);
  assert.throws(() => assertContext('reconcile', env, version));
  for (const field of Object.keys(env)) assert.throws(() => assertContext('select', { ...env, [field]: '' }, version), field);
});
