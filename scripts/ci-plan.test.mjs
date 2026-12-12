import test from 'node:test';
import assert from 'node:assert/strict';
import { docsOnly, plan, verifiedPull, hasOpenPull, devChecks, targets } from './ci-plan.mjs';

const repo = 'owner/name';
const tree = 'a'.repeat(40), head = 'b'.repeat(40), base = 'c'.repeat(40), sha = 'd'.repeat(40);
const main = { event: 'push', ref: 'refs/heads/main', paths: ['native/runtime/src/lib.rs'] };
const manual = { event: 'workflow_dispatch', ref: 'refs/heads/dev' };

test('only standalone documentation can omit packages, even for renames and unknown diffs', () => {
  assert.equal(docsOnly(['docs/development/a.md', 'README.md']), true);
  for (const file of ['.github/workflows/ci.yml', 'docs/x/../a.md', 'docs/plan.md\nsrc.js',
    'docs/architecture/TOOL_CONTRACT.md', 'docs/assets/logo.svg', 'pnpm-lock.yaml', 'package.json',
    'apps/desktop/src/renderer/features/release-notes/v6.0.8.json', 'README.md.txt', 'native/README.md']) {
    assert.equal(docsOnly(['docs/development/plan.md', file]), false, file);
  }
  for (const paths of [[], null, undefined]) assert.equal(docsOnly(paths), false);
  assert.equal(plan({...main, paths: ['README.md']}).mode, 'docs');
  assert.equal(plan({...main, paths: []}).mode, 'recheck');
});

test('PR validates every OS without packaging. Main alone can build production', () => {
  assert.deepEqual(plan({event:'pull_request', ref:'refs/pull/30/merge'}), {mode:'pr', checks:true, targets:[]});
  assert.equal(plan(main).checks, true);
  assert.equal(plan({...main, verified:true}).checks, false);
  for (const verified of [false,true]) {
    const result = plan({...main,verified});
    assert.deepEqual(result.targets,targets);
    assert.equal(result.targets.length,5);
    assert.deepEqual(new Set(result.targets.map(t=>t.platform+'-'+t.arch)),new Set(['win32-x64','darwin-arm64','darwin-x64','linux-arm64','linux-x64']));
  }
  assert.equal(plan({...manual,ref:'refs/heads/main'}).targets.length,0);
  assert.equal(plan({...manual,preview:'darwin-x64'}).targets[0].os,'macos-15-intel');
  assert.equal(plan({...manual,preview:'darwin-x64'}).targets.length,1);
  assert.throws(()=>plan({...manual,preview:'unknown'}));
  assert.throws(()=>plan({...main,ref:'refs/heads/dev'}));
});

test('dev defers to only an open same-repo PR of the exact head', () => {
  const pull = {state:'open', head:{repo:{full_name:repo},ref:'dev',sha:head}, base:{ref:'main'}};
  assert.equal(hasOpenPull([pull],repo,head),true);
  for(const p of [{...pull,state:'closed'}, {...pull,head:{...pull.head,sha:sha}},
    {...pull,head:{...pull.head,repo:null}}, {...pull,base:{ref:'dev'}}]) {
    assert.equal(hasOpenPull([p],repo,head),false);
  }
  assert.equal(devChecks(['docs/development/README.md']).workspace,false);
  assert.equal(devChecks(['native/runtime/src/lib.rs']).rust,true);
  assert.equal(devChecks(['native/runtime/src/lib.rs']).workspace,false);
  assert.equal(devChecks(['native/windows-setup/setup.nsi']).workspace,true);
  assert.equal(devChecks(['apps/desktop/src/foo.ts']).workspace,true);
  assert.equal(devChecks([]).workspace,true);
});

test('the PR check must attest the actual merge tree and exact CI run attempt', () => {
  const pr = {number:300,merged:true,merge_commit_sha:sha,head:{ref:'dev',sha:head,repo:{full_name:repo}},base:{ref:'main',sha:base}};
  const run = {id:50,head_repository:{full_name:repo},head_branch:'dev',event:'pull_request',path:'.github/workflows/ci.yml',head_sha:head,run_attempt:1,conclusion:'success',status:'completed'};
  const job = {run_id:50,run_attempt:1,head_sha:head,name:'Authoritative Release Verification (Windows)',status:'completed',conclusion:'success',
    steps:[{name:'Verified PR 300 tree '+tree,conclusion:'success'}]};
  const args = {repo,sha,tree,head,base,pr,run,jobs:[job]};
  assert.equal(verifiedPull(args),true);
  for(const changes of [{tree:sha},{head:sha},{base:sha},{sha:head},{pr:{...pr,merged:false}},{pr:null},{jobs:[]},{jobs:[job,job]},
     {jobs:[{...job,steps:[]}]},{jobs:[{...job,head_sha:sha}]},{jobs:[{...job,conclusion:'skipped'}]},
     {run:{...run,run_attempt:2}},{run:{...run,head_repository:null}},{run:{...run,path:'other.yml'}},
     {run:{...run,event:'workflow_dispatch'}},{run:{...run,conclusion:'failure'}}]){
    assert.equal(verifiedPull({...args,...changes}),false,JSON.stringify(changes));
  }
});
