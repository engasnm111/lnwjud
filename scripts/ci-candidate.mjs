import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { appendFile, lstat, mkdtemp, readFile } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import process from 'node:process';
import { pathToFileURL, URL } from 'node:url';
import { docsOnly } from './ci-plan.mjs';

const repository = 'engasnm111/lnwjud';
const repositoryId = 1329830515;
const ci = '.github/workflows/ci.yml';
const selector = '.github/workflows/select-candidate.yml';
const prefix = 'lnwjud/selected/';
const url = `https://github.com/${repository}/actions/runs/`;
const targets = ['win32-x64', 'darwin-arm64', 'darwin-x64', 'linux-x64', 'linux-arm64'];
const active = ['requested', 'waiting', 'pending', 'queued', 'in_progress'];
const commit = /^[a-f0-9]{40}$/;
const decimal = /^[1-9][0-9]{0,14}$/;

function execute(command, args, input) {
  return execFileSync(command, args, { encoding: 'utf8', input, maxBuffer: 32 * 1024 * 1024, windowsHide: true });
}

const github = {
  get(path) {
    return JSON.parse(execute('gh', ['api', `repos/${repository}/${path}`]));
  },
  post(path, body) {
    const args = ['api', '--method', 'POST', `repos/${repository}/${path}`];
    if (body === undefined) return execute('gh', [...args, '--silent']);
    return JSON.parse(execute('gh', [...args, '--input', '-'], JSON.stringify(body)));
  },
  list(path, field) {
    const endpoint = `repos/${repository}/${path}${path.includes('?') ? '&' : '?'}per_page=100`;
    const pages = JSON.parse(execute('gh', ['api', '--paginate', '--slurp', endpoint]));
    return listedItems(pages, field);
  },
};

export function listedItems(pages, field) {
  assert.ok(Array.isArray(pages) && pages.length > 0, 'Missing GitHub pages');
  const rows = pages.flatMap(page => {
    const items = field ? page[field] : page;
    assert.ok(Array.isArray(items), 'Invalid GitHub page');
    return items;
  });
  // GitHub can count a queued run just before it starts and omit it from
  // that search. Reconciliation re-reads each run before cancelling it.
  if (field && field !== 'workflow_runs') {
    assert.equal(rows.length, pages[0].total_count, 'Incomplete GitHub listing');
  }
  return rows;
}

export function assertContext(command, env, version) {
  assert.equal(env.GITHUB_ACTIONS, 'true');
  assert.equal(env.GITHUB_REPOSITORY, repository);
  assert.equal(env.GITHUB_REPOSITORY_ID, String(repositoryId));
  assert.match(env.GITHUB_SHA, commit);
  assert.match(env.GITHUB_RUN_ID, decimal);
  assert.match(version, /^(?:[6-9]|[1-9]\d+)\.\d+\.\d+$/);
  const control = command === 'select' || command === 'reconcile';
  const workflow = control ? selector : '.github/workflows/release.yml';
  assert.equal(env.GITHUB_EVENT_NAME, command === 'select' ? 'workflow_dispatch' : 'push');
  assert.equal(env.GITHUB_REF, control ? 'refs/heads/main' : `refs/tags/v${version}`);
  assert.equal(env.GITHUB_WORKFLOW_REF, `${repository}/${workflow}@${env.GITHUB_REF}`);
  if (control) {
    assert.equal(env.GITHUB_REF_PROTECTED, 'true');
    assert.equal(env.GITHUB_WORKFLOW_SHA, env.GITHUB_SHA);
  }
  if (command !== 'verify') assert.ok(env.GH_TOKEN, 'Missing GitHub Actions token');
}

function mainHistory(tip, git = args => execute('git', args)) {
  assert.match(tip, commit);
  return new Set(git(['rev-list', '--first-parent', tip]).trim().split('\n'));
}

// Include every intervening main merge. A later revert, or renaming code to
// a documentation path, must not conceal an application change.
export function changedPaths(base, tip, git = args => execute('git', args)) {
  assert.match(base, commit);
  assert.match(tip, commit);
  if (base === tip) return [];
  assert.ok(mainHistory(tip, git).has(base), 'Candidate must be on the first-parent history of protected main');
  return git(['log', '--first-parent', '--diff-merges=first-parent', '--format=', '--name-only',
    '--no-renames', '-z', `${base}..${tip}`]).split('\0').filter(Boolean);
}

function protectedHead(api) {
  const main = api.get('branches/main');
  assert.equal(main.name, 'main');
  assert.equal(main.protected, true, 'Main branch protection is required');
  assert.match(main.commit.sha, commit);
  return main.commit.sha;
}

function requireCurrent(api, sha, changes) {
  const paths = changes(sha, protectedHead(api));
  assert.ok(paths.length === 0 || docsOnly(paths), 'Main changed the application. Select and test a new main build.');
}

function checkRun(run, path, event) {
  assert.equal(run.path, path);
  assert.equal(run.event, event);
  assert.equal(run.head_branch, 'main');
  assert.match(run.head_sha, commit);
  assert.equal(run.repository?.full_name, repository);
  assert.equal(run.repository.id, repositoryId);
  assert.equal(run.head_repository?.id, repositoryId);
}

function sourceRun(api, id, attempt, sha, selecting) {
  assert.match(id, decimal);
  assert.match(attempt, decimal);
  const run = api.get(`actions/runs/${id}`);
  checkRun(run, ci, 'push');
  assert.equal(run.id, Number(id));
  assert.equal(run.run_attempt, Number(attempt), 'CI attempt changed. Select and test the new attempt.');
  if (sha) assert.equal(run.head_sha, sha, 'Tag and tested commit must be identical');
  const success = run.status === 'completed' && run.conclusion === 'success';
  assert.ok(success || (selecting && run.status === 'in_progress' && run.conclusion === null),
    'Selection needs running or successful CI. Release needs successful CI.');
  return run;
}

function production(api, run, required) {
  const path = `actions/runs/${run.id}`;
  const jobs = api.list(`${path}/attempts/${run.run_attempt}/jobs`, 'jobs');
  const artifacts = api.list(`${path}/artifacts`, 'artifacts');
  return required.map(target => {
    const matched = jobs.filter(job => job.name === `Native Production Release (${target})`);
    assert.equal(matched.length, 1, `Missing or ambiguous production job for ${target}`);
    const [job] = matched;
    assert.equal(job.run_id, run.id);
    assert.equal(job.head_sha, run.head_sha);
    assert.equal(job.run_attempt, run.run_attempt);
    assert.equal(job.status, 'completed');
    assert.equal(job.conclusion, 'success', `Production job failed for ${target}`);
    const matches = artifacts.filter(item => item.name === `native-production-${target}-${run.head_sha}`);
    assert.equal(matches.length, 1, `Missing or ambiguous production artifact for ${target}`);
    const [item] = matches;
    assert.match(String(item.id), decimal);
    assert.equal(item.workflow_run?.id, run.id);
    assert.equal(item.workflow_run.repository_id, repositoryId);
    assert.equal(item.workflow_run.head_repository_id, repositoryId);
    assert.equal(item.workflow_run.head_branch, 'main');
    assert.equal(item.workflow_run.head_sha, run.head_sha);
    assert.match(item.digest, /^sha256:[a-f0-9]{64}$/);
    assert.ok(item.expired === false && Date.parse(item.expires_at) > Date.now(),
      `Expired ${target} artifact. Select and test a fresh main build.`);
    return item;
  });
}

async function receipt(path) {
  const info = await lstat(path);
  assert.ok(info.isFile() && info.size > 0 && info.size <= 4 * 1024 * 1024, 'Invalid receipt file');
  return JSON.parse(await readFile(path, 'utf8'));
}

export async function verifyBundle(directory, target, expected) {
  const receipts = await Promise.all(['NATIVE-PROVENANCE.json', 'native-acceptance.json', 'native-parity.json']
    .map(name => receipt(join(directory, name))));
  for (const item of receipts) {
    assert.equal(item.ciRunAttempt, expected.attempt, `Mixed CI attempts for ${target}`);
    assert.equal(item.ciRunId, expected.id);
    assert.equal(item.sourceCommit, expected.sha);
    assert.equal(item.version, expected.version);
    assert.equal(item.sourceDirty, false);
    assert.equal(item.releaseParity, true);
    assert.equal(item.target, target);
  }
  const [provenance, acceptance] = receipts;
  assert.equal(provenance.kind, 'lnwjud-native-production');
  assert.equal(provenance.mode, 'release');
  assert.equal(acceptance.kind, 'lnwjud-native-installed-acceptance');
  assert.equal(acceptance.passed, true);
  if (target !== 'win32-x64') return;
  return windowsHashes(directory, expected.version, [provenance, acceptance]);
}

async function windowsHashes(directory, version, receipts = []) {
  const hashes = [];
  for (const distribution of ['Setup', 'Portable']) {
    const name = `lnwjud-${distribution}-${version}.exe`;
    const file = join(directory, name);
    const info = await lstat(file);
    assert.ok(info.isFile() && info.size > 0);
    const hash = createHash('sha256');
    for await (const chunk of createReadStream(file)) hash.update(chunk);
    const sha256 = hash.digest('hex');
    for (const source of receipts) {
      assert.deepEqual(source.artifacts.filter(item => item.name === name), [{ name, sizeBytes: info.size, sha256 }],
        `${distribution} differs from Windows production evidence`);
    }
    hashes.push(sha256);
  }
  return `sha256 ${hashes.join(' ')}`;
}

export async function verifyStaging(root, env, version) {
  const expected = { id: env.LNWJUD_RELEASE_CI_RUN_ID, attempt: env.LNWJUD_RELEASE_CI_RUN_ATTEMPT, sha: env.GITHUB_SHA, version };
  for (const target of targets) {
    const hashes = await verifyBundle(join(root, target), target, expected);
    if (target === 'win32-x64') assert.equal(hashes, env.LNWJUD_RELEASE_WINDOWS_HASHES, 'Windows bytes differ from the selection');
  }
}

export async function select(api, env, version, download, changes = changedPaths) {
  const { CI_RUN_ID: id, CI_RUN_ATTEMPT: attempt } = env;
  const run = sourceRun(api, id, attempt, undefined, true);
  const sha = run.head_sha;
  requireCurrent(api, sha, changes);
  const [item] = production(api, run, ['win32-x64']);
  const directory = await download(id, item.name);
  const description = await verifyBundle(directory, 'win32-x64', { id, attempt, version, sha });
  const context = `${prefix}${id}/${attempt}/${item.id}`;
  const target = url + env.GITHUB_RUN_ID;
  sourceRun(api, id, attempt, sha, true);
  requireCurrent(api, sha, changes);
  const pin = api.post(`statuses/${sha}`, { context, description, state: 'success', target_url: target });
  const saved = api.list(`commits/${sha}/statuses`).find(entry => entry.id === pin.id);
  assert.equal(saved?.context, context);
  assert.equal(saved.description, description);
  assert.equal(saved.target_url, target);
  assert.equal(saved.creator?.login, 'github-actions[bot]');
  assert.equal(saved.state, 'success');
  const [, setup, portable] = description.split(' ');
  return [
    `## Selected Windows ${version} for manual testing`,
    `[CI ${id} attempt ${attempt}](${url}${id}/attempts/${attempt}) · ${sha}`,
    `[Download Windows production packages](${url}${id}/artifacts/${item.id})`,
    `Expires ${new Date(item.expires_at).toISOString()} (14-day retention, unchanged by selection)`,
    `Setup SHA-256 ${setup}`,
    `Portable SHA-256 ${portable}`,
    'Selection protects this run from supersession. Publishing requires successful CI, manual testing and a separate tag.',
  ].join('\n\n') + '\n';
}

export function reconcile(api, env, changes = changedPaths, history = mainHistory) {
  const sha = env.GITHUB_SHA;
  const paths = changes(env.BEFORE_SHA, sha);
  if (!paths.length || docsOnly(paths)) return [];
  assert.ok(history(protectedHead(api)).has(sha), 'Superseding push must be on protected main');
  const ancestors = history(sha);
  const cancelled = [];
  const seen = new Set();
  for (const status of active) {
    const runs = api.list(`actions/workflows/ci.yml/runs?branch=main&event=push&status=${status}`, 'workflow_runs');
    for (const run of runs) {
      if (seen.has(run.id) || run.head_sha === sha || !active.includes(run.status)) continue;
      if (run.path !== ci || run.event !== 'push' || run.head_branch !== 'main') continue;
      checkRun(run, ci, 'push');
      assert.match(String(run.id), decimal);
      seen.add(run.id);
      // A newer push can race a delayed reconciliation. Only a strict ancestor
      // of this push is eligible, regardless of workflow start time.
      if (!ancestors.has(run.head_sha)) continue;
      const latest = api.get(`actions/runs/${run.id}`);
      checkRun(latest, ci, 'push');
      if (latest.id !== run.id || latest.head_sha !== run.head_sha || latest.run_attempt !== run.run_attempt
        || !active.includes(latest.status) || latest.conclusion !== null) continue;
      const statuses = api.list(`commits/${run.head_sha}/statuses`);
      if (statuses.some(entry => entry.context.startsWith(`${prefix}${run.id}/`))) continue;
      try {
        api.post(`actions/runs/${run.id}/cancel`);
      } catch (error) {
        const final = api.get(`actions/runs/${run.id}`);
        checkRun(final, ci, 'push');
        if (final.id !== latest.id || final.head_sha !== latest.head_sha || final.run_attempt !== latest.run_attempt ||
            final.status !== 'completed' || !final.conclusion) throw error;
        continue;
      }
      cancelled.push(run.id);
    }
  }
  return cancelled;
}

export function resolveSelection(api, sha, changes = changedPaths) {
  const selected = api.list(`commits/${sha}/statuses`).find(item => item.context.startsWith(prefix));
  assert.ok(selected, 'Select a Windows production candidate on main before tagging its exact SHA');
  assert.equal(selected.state, 'success');
  assert.equal(selected.creator?.login, 'github-actions[bot]');
  assert.match(selected.description, /^sha256 [a-f0-9]{64} [a-f0-9]{64}$/);
  const [id, attempt, artifact] = selected.context.slice(prefix.length).split('/');
  assert.match(artifact, decimal);
  assert.equal(selected.context, `${prefix}${id}/${attempt}/${artifact}`);
  const run = sourceRun(api, id, attempt, sha, false);
  const selectorId = selected.target_url.slice(url.length);
  assert.match(selectorId, decimal);
  assert.equal(selected.target_url, url + selectorId);
  const pin = api.get(`actions/runs/${selectorId}`);
  checkRun(pin, selector, 'workflow_dispatch');
  assert.equal(pin.id, Number(selectorId));
  assert.equal(pin.display_title, `Select CI ${id} attempt ${attempt}`);
  assert.equal(pin.status, 'completed');
  assert.equal(pin.conclusion, 'success');
  changes(sha, pin.head_sha);
  const artifacts = production(api, run, targets);
  assert.equal(String(artifacts[0].id), artifact, 'The selected Windows artifact changed');
  const inventory = artifacts.map(item => [item.id, item.digest, item.expires_at]);
  requireCurrent(api, sha, changes);
  if (pin.head_sha !== sha) requireCurrent(api, pin.head_sha, changes);
  return {
    LNWJUD_RELEASE_CI_RUN_ID: id,
    LNWJUD_RELEASE_CI_RUN_ATTEMPT: attempt,
    LNWJUD_RELEASE_SELECTOR_ID: selectorId,
    LNWJUD_RELEASE_WINDOWS_HASHES: selected.description,
    LNWJUD_RELEASE_INVENTORY: createHash('sha256').update(JSON.stringify(inventory)).digest('hex'),
  };
}

async function main(command, env) {
  const { version } = JSON.parse(await readFile(new URL('../package.json', import.meta.url), 'utf8'));
  assertContext(command, env, version);
  assert.equal(execute('git', ['rev-parse', 'HEAD']).trim(), env.GITHUB_SHA);
  if (command === 'select') {
    const summary = await select(github, env, version, async (id, name) => {
      const directory = await mkdtemp(join(env.RUNNER_TEMP, 'lnwjud-candidate-'));
      execute('gh', ['run', 'download', id, '--repo', repository, '--name', name, '--dir', directory]);
      return directory;
    });
    await appendFile(env.GITHUB_STEP_SUMMARY, summary);
  } else if (command === 'reconcile') {
    const cancelled = reconcile(github, env);
    await appendFile(env.GITHUB_STEP_SUMMARY, `Superseded main CI cancellation requests — ${cancelled.join(', ') || 'none'}\n`);
  } else if (command === 'verify') {
    await verifyStaging('release-staging', env, version);
  } else {
    assert.ok(command === 'resolve' || command === 'recheck');
    if (command === 'recheck') {
      assert.equal(await windowsHashes('release-assets', version), env.LNWJUD_RELEASE_WINDOWS_HASHES,
        'Release Windows packages differ from the selection');
    }
    const selection = resolveSelection(github, env.GITHUB_SHA);
    for (const [key, value] of Object.entries(selection)) {
      if (command === 'resolve') await appendFile(env.GITHUB_ENV, `${key}=${value}\n`);
      else assert.equal(value, env[key], 'Candidate changed after the download');
    }
  }
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  await main(process.argv[2], process.env);
}
