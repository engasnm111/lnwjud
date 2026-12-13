import assert from 'node:assert/strict';
import { spawn, execFileSync } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, mkdir, writeFile, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { setTimeout as delay } from 'node:timers/promises';
import process from 'node:process';
import console from 'node:console';
import { DatabaseSync } from 'node:sqlite';
import { beginEvidence, finishEvidence, runtimeCatalog } from './verify-native-evidence.mjs';

const runtime = resolve(process.argv[2] ?? `native/runtime/target/release/lnwjud-runtime${process.platform === 'win32' ? '.exe' : ''}`);
const evidence = await beginEvidence(runtime, process.argv[3]);
const root = await mkdtemp(join(tmpdir(),'lnwjud-dev-contract-'));
const workspace = join(root,'workspace');
const profile = join(root,'profile');
let child;
let processId;
let call;
const passed = new Set();
const git = (...args) => execFileSync('git',['-C',workspace,...args],{encoding:'utf8',windowsHide:true});
const timeout = globalThis.setTimeout(() => child?.kill(), 60_000);
try {
  await mkdir(workspace);
  await writeFile(join(workspace,'a file.txt'),'native-quoted-path-marker\n');
  await writeFile(join(workspace,'package.json'), JSON.stringify({name:'lnwjud-dev-fixture',version:'1.0.0',private:true,scripts:Object.fromEntries(['test','build','lint','typecheck','benchmark','dev'].map(name=>[name,'node runner.cjs '+name]))}));
  await writeFile(join(workspace,'runner.cjs'),"console.log('runner:'+process.argv[2]);\n");
  git('init','--initial-branch=main');
  git('config','user.name','lnwjud fixture');
  git('config','user.email','fixture@invalid.example');
  git('config','commit.gpgSign','false');
  git('add','.');
  git('commit','-m','Initial fixture');
  child=spawn(runtime,['--mcp-stdio','--workspace',workspace,'--data-path',profile],{stdio:['pipe','pipe','pipe'],windowsHide:true});
  child.stderr.on('data',chunk=>process.stderr.write(chunk));
  await once(child,'spawn');
  const reader=createInterface({input:child.stdout})[Symbol.asyncIterator]();
  let id=0;
  async function send(method,params,notification=false) {
    const request={jsonrpc:'2.0',method,...(notification?{}:{id:++id}),...(params===undefined?{}:{params})};
    child.stdin.write(JSON.stringify(request)+'\n');
    if(notification)return;
    for(;;){
      const line=await reader.next();
      assert.equal(line.done,false,'runtime stopped before replying to '+method);
      const response=JSON.parse(line.value);
      if(response.id===request.id){ assert.ok(!response.error,JSON.stringify(response.error));return response.result; }
    }
  }
  await send('initialize',{protocolVersion:'2025-11-25',capabilities:{},clientInfo:{name:'native-dev-contract',version:'1.0.0'}});
  await send('notifications/initialized',undefined,true);
  const listing=await send('tools/list',{});
  const catalog=runtimeCatalog(runtime);
  assert.deepEqual(listing.tools.map(t=>t.name).sort(),catalog.map(t=>t.name).sort());
  const projects=(await send('tools/call',{name:'workspace_list',arguments:{}})).structuredContent.value;
  const workspaceId=projects[0].id;
  const schemas=(await send('tools/call',{name:'tool_schema_list',arguments:{}})).structuredContent.schemas;
  assert.deepEqual(schemas.map(schema=>[schema.id,schema.permissions]).sort(([a],[b])=>a.localeCompare(b)),catalog.map(tool=>[tool.name,[tool.permission]]).sort(([a],[b])=>a.localeCompare(b)));
  call=async(name,args={})=>{
    const reply=await send('tools/call',{name,arguments:listing.tools.find(tool=>tool.name===name)?.inputSchema?.properties?.workspaceId?{workspaceId,...args}:args});
    assert.equal(reply.isError,false,name+': '+JSON.stringify(reply.structuredContent));
    return reply.structuredContent;
  };
  const sh=await call('shell',{command:process.platform==='win32'?'type "a file.txt"':'cat "a file.txt"'});
  assert.equal(sh.exitCode,0,JSON.stringify(sh));
  assert.match(sh.stdout,/native-quoted-path-marker/);passed.add('shell');
  await writeFile(join(workspace,'a file.txt'),'changed\n');
  for(const args of [{operation:'status'},{operation:'add',paths:['a file.txt']},{operation:'commit',message:'Native git tool fixture'}]){
    const result=await call('git',args);
    assert.equal(result.result.exitCode,0,JSON.stringify(result));
  }
  assert.equal(git('log','-1','--format=%s').trim(),'Native git tool fixture');passed.add('git');
  for(const task of ['test','build','lint','typecheck']){
    const name='project_'+task;const result=await call(name,{timeoutMs:10000});
    assert.equal(result.exitCode,0,JSON.stringify(result));assert.match(result.stdout,new RegExp('runner:'+task));passed.add(name);
  }
  const perf=await call('benchmark_run',{iterations:2,timeoutMs:10000});
  assert.ok(perf.passed && perf.samplesMs.length===2 && perf.medianMs>=0);
  assert.match(perf.last.stdout,/runner:benchmark/);
  passed.add('benchmark_run');
  const development=await call('project_dev');
  processId=development.processId;
  assert.ok(processId);
  for (let i=0;i<80 && (await call('process_status',{processId})).state==='running';i++) await delay(100);
  const completed = await call('process_status', {processId});
  assert.equal(completed.state, 'exited');
  assert.equal(completed.exitCode, 0);
  assert.equal((await call('task_status', {taskId: processId})).exitCode, 0);
  assert.match(JSON.stringify(await call('process_logs',{processId})),/runner:dev/);
  processId=undefined;
  passed.add('project_dev');
  const clean=await call('verify_incremental');
  assert.equal(clean.reason,'clean_worktree');
  await writeFile(join(workspace,'a file.txt'),'incremental test\n');
  for(const [task,steps] of [['run_affected_tests',['project_test']],['verify_incremental',['project_typecheck','project_test']]]){
    const result=await call(task,{timeoutMs:10000});
    assert.equal(result.passed,true,JSON.stringify(result));
    assert.deepEqual(result.checks.map(step=>step.tool),steps);
    assert.match(result.checks.at(-1).result.stdout,/runner:test/);
    passed.add(task);
  }
  const started=await call('process_start',{executable:process.execPath,args:['-e','console.log("native-process-marker");setInterval(()=>{},1000)']});
  processId=started.processId;assert.ok(processId);passed.add('process_start');
  const list=await call('process_list');assert.ok((list.value??list).some(p=>p.processId===processId));passed.add('process_list');
  const status=await call('process_status',{processId});assert.equal(status.state,'running');passed.add('process_status');
  assert.equal(status.exitCode, null);
  let logs;
  for(let i=0;i<30;i++){logs=await call('process_logs',{processId,maxLines:20});if(logs.lines.includes('native-process-marker'))break;await delay(100);}
  assert.ok(logs.lines.includes('native-process-marker'));passed.add('process_logs');
  assert.equal((await call('process_stop',{processId})).stopped,true);
  assert.equal((await call('process_status',{processId})).state,'stopped');processId=undefined;passed.add('process_stop');
  const failed = await call('process_start', {executable: process.execPath, args: ['-e','process.exit(37)']});
  processId = failed.processId;
  let result;
  for (let i = 0; i < 80; i++) {
    result = await call('task_result', {taskId: processId});
    if (result.terminal) break;
    await delay(100);
  }
  assert.equal(result.state, 'failed');
  assert.equal(result.exitCode, 37);
  assert.equal(result.output.exitCode, 37);
  assert.equal((await call('process_status', {processId})).exitCode, 37);
  const finished = await call('process_list');
  assert.equal((finished.value ?? finished).find(row => row.processId === processId)?.exitCode, 37);
  processId = undefined;
  // A Windows shell timeout and explicit process stop must terminate descendants,
  // not just the direct child. The fixture would write a marker if it escaped.
  if (process.platform === 'win32') {
    await writeFile(join(workspace,'tree-child.cjs'), "console.log('tree-child-ready');setTimeout(()=>require('node:fs').writeFileSync(process.argv[2],'escaped'),3000);\n");
    await writeFile(join(workspace,'tree-parent.cjs'), "const c=require('node:child_process').spawn(process.execPath,['tree-child.cjs',process.argv[2]],{stdio:'inherit',detached:true,windowsHide:true});c.unref();if(process.argv[3]!=='early')setTimeout(()=>{},4500);\n");
    const timeoutResult=await call('shell',{command:'node tree-parent.cjs timeout-escaped.txt',timeoutMs:1500});
    assert.equal(timeoutResult.timedOut,true);
    assert.match(timeoutResult.stdout,/tree-child-ready/);
    const earlyResult=await call('shell',{command:'node tree-parent.cjs early-completed.txt early',timeoutMs:10000});
    assert.equal(earlyResult.exitCode,0,JSON.stringify(earlyResult));
    assert.match(earlyResult.stdout,/tree-child-ready/,JSON.stringify(earlyResult));
    assert.equal(await readFile(join(workspace,'early-completed.txt'),'utf8').catch(()=>JSON.stringify(earlyResult)),'escaped');
    const earlyTimeout=await call('shell',{command:'node tree-parent.cjs early-escaped.txt early',timeoutMs:1500});
    assert.equal(earlyTimeout.timedOut,true);
    const tree=await call('process_start',{executable:process.execPath,args:['tree-parent.cjs','stop-escaped.txt']});
    processId=tree.processId;
    for(let i=0;i<30;i++){logs=await call('process_logs',{processId,maxLines:20});if(logs.lines.includes('tree-child-ready'))break;await delay(50);}
    assert.ok(logs.lines.includes('tree-child-ready'));
    assert.equal((await call('process_stop',{processId})).stopped,true);
    processId=undefined;
    await delay(3200);
    for(const name of ['timeout-escaped.txt','early-escaped.txt','stop-escaped.txt']){
      await assert.rejects(readFile(join(workspace,name)),{code:'ENOENT'});
    }
    console.log('Native Windows command trees: timeout, parent exit and explicit stop leave no surviving fixture descendant.');
  } else if (process.platform === 'darwin' || process.platform === 'linux') {
    for (const [name, action] of [['waiting', 'wait'], ['early', 'exit 0']]) {
      const result = await call('shell', {
        command: `printf ready; (sleep 4; printf escaped > ${name}.txt) & ${action}`,
        timeoutMs: 500,
      });
      assert.equal(result.timedOut, true, JSON.stringify(result));
      assert.equal(result.exitCode, null);
      assert.equal(result.stdout, 'ready');
      assert.ok(result.durationMs < 3000, JSON.stringify(result));
    }
    const complete = await call('shell', {
      command: '(sleep 1; printf tail >&2) & exit 7',
      timeoutMs: 5000,
    });
    assert.equal(complete.exitCode, 7, JSON.stringify(complete));
    assert.equal(complete.stderr, 'tail');

    // A new session can outlive the shell group and keep a pipe open.
    await writeFile(join(workspace, 'detached.cjs'), `
      require('node:child_process').spawn(process.execPath, [
        '-e', "console.error('detached-ready');setTimeout(()=>{},4000)",
      ], {stdio:'inherit', detached:true}).unref();
    `);
    const detached = await call('shell', { command: 'node detached.cjs', timeoutMs: 1000 });
    assert.equal(detached.timedOut, true, JSON.stringify(detached));
    assert.match(detached.stderr, /detached-ready/);
    assert.ok(detached.durationMs < 3000, JSON.stringify(detached));
    assert.equal((await call('shell', { command: 'printf responsive' })).stdout, 'responsive');
    await delay(4100);
    for (const name of ['waiting', 'early']) {
      await assert.rejects(readFile(join(workspace, name + '.txt')), { code: 'ENOENT' });
    }
    console.log('Native Unix shell deadlines cover inherited pipes and stop in-group writers.');
  }
  // Assert persisted Work Log evidence from actual native tool calls, not fabricated UI rows.
  const db = new DatabaseSync(join(profile,'lnwjud.sqlite'),{readOnly:true});
  try {
    const records = db.prepare("SELECT metadata_json FROM native_audit_events WHERE workspace_id=? AND json_extract(metadata_json,'$.phase')='completed'").all(workspaceId).map(row=>JSON.parse(row.metadata_json));
    const details = name => records.filter(row=>row.toolName===name).flatMap(row=>row.activityTargetDetail?.items??[]);
    assert.ok(details('shell').some(item=>item.includes('command:')&&item.includes('a file.txt')));
    assert.ok(details('shell').some(item=>item.includes('result.stdout:')&&item.includes('native-quoted-path-marker')));
    assert.ok(details('project_test').some(item=>item.includes('result.stdout:')&&item.includes('runner:test')));
    assert.ok(details('git').some(item=>item==='result.exitCode=0'));
    assert.ok(details('process_start').some(item=>item.startsWith('args:')&&item.includes('native-process-marker')));
    assert.ok(details('process_logs').some(item=>item.startsWith('result.lines:')&&item.includes('native-process-marker')));
    assert.ok(details('shell').includes('result.timedOut=false'));
    console.log('Native Work Log: actual command, cwd/output, Git, project and process diagnostics retained.');
  } finally { db.close(); }
  console.log('Native development tool functional coverage:',[...passed].sort().join(', '));
  assert.equal(passed.size,15);
  // The schema and permission assertion above is independent of the dev actions.
  passed.add('tool_schema_list');
} finally {
  if(processId&&call)await call('process_stop',{processId}).catch(()=>{});
  if(child&&child.exitCode===null){const exited=once(child,'exit');child.stdin.end();await Promise.race([exited,delay(1500)]);if(child.exitCode===null)child.kill();}
  globalThis.clearTimeout(timeout);
  await rm(root,{recursive:true,force:true,maxRetries:3,retryDelay:100});
}
await finishEvidence(evidence, 'native developer tool fixtures', passed);
