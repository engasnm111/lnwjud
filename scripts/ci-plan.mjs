import { execFileSync } from 'node:child_process';
import console from 'node:console';
import { appendFileSync, readFileSync } from 'node:fs';
import process from 'node:process';
import { pathToFileURL } from 'node:url';

export const targets = [
  { platform:'win32', arch:'x64', os:'windows-2025', rust_target:'x86_64-pc-windows-msvc' },
  { platform:'darwin', arch:'arm64', os:'macos-15', rust_target:'aarch64-apple-darwin' },
  { platform:'darwin', arch:'x64', os:'macos-15-intel', rust_target:'x86_64-apple-darwin' },
  { platform:'linux', arch:'x64', os:'ubuntu-24.04', rust_target:'x86_64-unknown-linux-gnu' },
  { platform:'linux', arch:'arm64', os:'ubuntu-24.04-arm', rust_target:'aarch64-unknown-linux-gnu' },
];

export function docsOnly(paths) {
  return Array.isArray(paths) && paths.length > 0 && paths.every(file =>
    typeof file === 'string' && !file.includes('..') &&
    /^(?:README(?:\.[a-zA-Z-]+)?|CONTRIBUTING|docs\/(?:development|plans)\/[\p{L}\p{M}\p{N} _./()-]+)\.md$/u.test(file));
}

export function plan({ event, ref, paths, verified, preview }) {
  if (event === 'pull_request') return { mode: 'pr', checks: true, targets: [] };
  if (event === 'workflow_dispatch') {
    if (!preview || preview === 'none') return { mode: 'validate', checks: true, targets: [] };
    const target = targets.find(t => t.platform + '-' + t.arch === preview);
    if (!target) throw Error('Unknown preview platform');
    return { mode: 'preview', checks: false, targets: [target] };
  }
  if (event !== 'push' || ref !== 'refs/heads/main') throw Error('Unexpected CI event');
  if (docsOnly(paths)) return { mode: 'docs', checks: false, targets: [] };
  return { mode: verified ? 'release' : 'recheck', checks: !verified, targets };
}

export function hasOpenPull(pulls, repo, head) {
  return pulls.some(p => p.state === 'open' && p.head?.repo?.full_name === repo &&
    p.head.ref === 'dev' && p.head.sha === head && p.base?.ref === 'main');
}

export function devChecks(paths) {
  const rust = !paths.length || paths.some(p => /^native\/(?:runtime|desktop|linux-host)\//.test(p));
  const workspace = !docsOnly(paths) && (!paths.length || paths.some(p => !/^native\/(?:runtime|desktop|linux-host)\//.test(p)));
  return { rust, workspace };
}

export function verifiedPull({ repo, sha, tree, head, base, pr, run, jobs }) {
  if (!pr?.merged || pr.merge_commit_sha !== sha || pr.head?.repo?.full_name !== repo ||
      pr.base?.ref !== 'main' || pr.base.sha !== base || pr.head.ref !== 'dev' || pr.head.sha !== head ||
      run?.event !== 'pull_request' || run.path !== '.github/workflows/ci.yml' ||
      run.head_repository?.full_name !== repo || run.head_branch !== 'dev' || run.head_sha !== head ||
      run.status !== 'completed' || run.conclusion !== 'success') return false;
  const gates = jobs.filter(j => j.name === 'Authoritative Release Verification (Windows)');
  const gate = gates[0];
  return gates.length === 1 && gate.head_sha === head && gate.run_id === run.id &&
    gate.run_attempt === run.run_attempt && gate.status === 'completed' && gate.conclusion === 'success' &&
    gate.steps.some(s => s.name === 'Verified PR ' + pr.number + ' tree ' + tree && s.conclusion === 'success');
}

const git = (...args) => execFileSync('git', args, { encoding: 'utf8', maxBuffer: 16 * 1024 * 1024 });
const api = path => JSON.parse(execFileSync('gh', ['api', 'repos/' + process.env.GITHUB_REPOSITORY + '/' + path],
  { encoding:'utf8', timeout:20000, maxBuffer:8 * 1024 * 1024 }));
const output = (name, value) => appendFileSync(process.env.GITHUB_OUTPUT, name + '=' + value + '\n');
const summary = line => appendFileSync(process.env.GITHUB_STEP_SUMMARY, line + '\n');

function changedPaths(before, after) {
  if (!/^[a-f0-9]{40}$/.test(before) || /^0+$/.test(before)) return [];
  try {
    return git('diff','--no-renames','--name-only','-z',before,after,'--').split('\0').filter(Boolean);
  } catch {
    console.log('No complete diff available. Checking all inputs.');
    return [];
  }
}

function findEvidence(repo, sha, tree, before) {
  const parents = git('show', '-s', '--format=%P', sha).trim().split(' ');
  if (parents.length !== 2 || parents[0] !== before) return;
  const [base, head] = parents;
  const match = api('commits/' + sha + '/pulls').find(p => p.merge_commit_sha === sha && p.base.ref === 'main');
  if (!match) return;
  const pr = api('pulls/' + match.number);
  const [run] = api('actions/workflows/ci.yml/runs?event=pull_request&head_sha=' + head + '&per_page=1').workflow_runs;
  if (!run || run.conclusion !== 'success') return;
  const { jobs } = api('actions/runs/' + run.id + '/attempts/' + run.run_attempt + '/jobs?per_page=100');
  if (verifiedPull({ repo, sha, tree, head, base, pr, run, jobs })) return run.id;
}

function main() {
  const { GITHUB_EVENT_PATH, GITHUB_EVENT_NAME:event, GITHUB_REF:ref, GITHUB_SHA:sha, GITHUB_REPOSITORY:repo } = process.env;
  const payload = JSON.parse(readFileSync(GITHUB_EVENT_PATH, 'utf8'));
  if (git('rev-parse','HEAD').trim() !== sha) throw Error('Wrong checkout for the triggering event');
  const paths = event === 'push' ? changedPaths(payload.before, sha) : [];
  if (event === 'push' && (ref === 'refs/heads/dev' || ref.startsWith('refs/heads/release/v'))) {
    let deferred = false;
    try {
      const owner = repo.split('/')[0];
      deferred = ref === 'refs/heads/dev' && hasOpenPull(api('pulls?base=main&state=open&head=' + owner + ':dev'),repo,sha);
    } catch {
      console.log('Cannot confirm a matching PR. Running developer checks.');
    }
    const {rust,workspace} = devChecks(paths);
    output('rust',!deferred && rust);
    output('workspace',!deferred && workspace);
    output('deferred',deferred);
    summary(deferred ? 'The open PR checks this exact commit.' : 'Quick checks for ' + paths.length + ' changed paths.');
    return;
  }
  const tree = git('rev-parse','HEAD^{tree}').trim();
  let runId;
  if (event === 'push' && ref === 'refs/heads/main' && !docsOnly(paths)) {
    try { runId = findEvidence(repo,sha,tree,payload.before); }
    catch { console.log('Cannot verify PR evidence. Repeating all platform checks.'); }
  }
  const route = plan({event,ref,paths,verified:Boolean(runId),preview:payload.inputs?.preview_target});
  output('mode',route.mode);
  output('checks',route.checks);
  output('tree',tree);
  output('matrix',JSON.stringify({include:route.targets}));
  summary('CI mode **' + route.mode + '** · ' + route.targets.length + ' package targets · tree ' + tree);
  if (runId) summary('Reusing source checks from [PR run ' + runId + '](https://github.com/' + repo + '/actions/runs/' + runId + '). Production builds use the protected main checkout.');
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) main();
