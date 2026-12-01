import assert from 'node:assert/strict';
import {spawn,execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {createReadStream} from 'node:fs';
import process from 'node:process';
import {parseArgs} from 'node:util';
import {URL} from 'node:url';
import {setTimeout,clearTimeout} from 'node:timers';
import {once} from 'node:events';
import {mkdir,mkdtemp,writeFile,rm,readFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {DatabaseSync} from 'node:sqlite';
import {join,resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';
// Portable semantic probes in an isolated workspace and profile.
// Candidate evidence only: indexed symbol candidates are not LSP results.
// The schedule-preparation fixture never creates a real Native ChatGPT task.
const {values} = parseArgs({options:{runtime:{type:'string'},output:{type:'string'}}});
assert.ok(values.runtime && values.output, 'Supply --runtime and --output');
const runtime=resolve(values.runtime);
const report=resolve(values.output);
async function digest(path) {
 const hash=createHash('sha256');
 for await (const bytes of createReadStream(path)) hash.update(bytes);
 return hash.digest('hex');
}
const runtimeSha256=await digest(runtime);
const sourceCommit=execFileSync('git',['rev-parse','HEAD'],{encoding:'utf8',windowsHide:true}).trim();
const sourceDirty=execFileSync('git',['status','--porcelain=v1','--untracked-files=normal'],{encoding:'utf8',windowsHide:true}).trim().length>0;
if(process.env.GITHUB_ACTIONS==='true'){
 assert.equal(sourceCommit,process.env.GITHUB_SHA);
 assert.equal(sourceDirty,false);
}
const version=JSON.parse(await readFile(new URL('../package.json',import.meta.url),'utf8')).version;
assert.equal(execFileSync(runtime,['--version'],{encoding:'utf8',windowsHide:true}).trim(),'lnwjud-runtime '+version);
const catalog=JSON.parse(await readFile(new URL('../config/native-tool-catalog.json',import.meta.url),'utf8')).tools.filter(t=>t.scope==='default');
const required=catalog.map(t=>t.name).sort();
const root=await mkdtemp(join(tmpdir(),'l6-audit-'));
const workspace=join(root,'ws');
const results=[];
let child;
const timeout=setTimeout(()=>child?.kill(),90000);
let fixtureComplete=false;
try{
 await mkdir(workspace);
 await mkdir(join(workspace,'src'));
 const git=(...args)=>execFileSync('git',['-C',workspace,'-c','user.name=lnwjud fixture','-c','user.email=fixture@invalid.example','-c','commit.gpgSign=false',...args],{encoding:'utf8',windowsHide:true,env:{...process.env,GIT_CONFIG_NOSYSTEM:'1',GIT_CONFIG_GLOBAL:join(root,'empty.gitconfig')}});
 await writeFile(join(workspace,'src','model.ts'),'export interface AuditMarker { value: number }\nexport function AuditMarkerFactory(): AuditMarker { return {value:1}; }\n');
 await writeFile(join(workspace,'src','consumer.ts'),"import { AuditMarkerFactory } from './model';\nexport const AuditMarkerValue = AuditMarkerFactory();\n");
 await writeFile(join(workspace,'src','other.ts'),'export const Other = 9;\n');
 await writeFile(join(workspace,'package.json'),JSON.stringify({name:'native-audit-fixture',version:'1.0.0'}));
 git('init','--initial-branch=main'); git('add','.');git('commit','-m','Fixture baseline');
 await writeFile(join(workspace,'src','other.ts'),'export const Other = 10;\n');
 child=spawn(runtime,['--mcp-stdio','--workspace',workspace,'--data-path',join(root,'profile')],{stdio:['pipe','pipe','pipe'],windowsHide:true});
 child.stderr.on('data',x=>process.stderr.write(x)); await once(child,'spawn');
 const reader=createInterface({input:child.stdout})[Symbol.asyncIterator](); let id=0;
 async function send(method,params,notification=false){
  const request={jsonrpc:'2.0',method,...(notification?{}:{id:++id}),...(params===undefined?{}:{params})};child.stdin.write(JSON.stringify(request)+'\n');if(notification)return;
  for(;;){const line=await reader.next();assert.equal(line.done,false);const reply=JSON.parse(line.value);if(reply.id===request.id){assert.ok(!reply.error,JSON.stringify(reply.error));return reply.result;}}
 }
 await send('initialize',{protocolVersion:'2025-11-25',capabilities:{},clientInfo:{name:'native-read-contract',version:'1.0.0'}});
 await send('notifications/initialized',undefined,true);
 const listing=(await send('tools/list',{})).tools;
 assert.deepEqual(listing.map(t=>t.name).sort(),required);
 const projects=(await send('tools/call',{name:'workspace_list',arguments:{}})).structuredContent.value;
 assert.equal(projects.length,1);
 const workspaceId=projects[0].id;
 assert.ok(workspaceId);
 const pathOf=x=>String(x.path??x.relativePath??'').replaceAll('\\','/');
 async function call(name,args,validate){
  try{
   const schema=listing.find(t=>t.name===name)?.inputSchema;assert.ok(schema);
   const reply=await send('tools/call',{name,arguments:schema.properties?.workspaceId?{workspaceId,...args}:args});
   assert.equal(reply.isError,false,JSON.stringify(reply.structuredContent));
   const v=reply.structuredContent; await validate(v); results.push({name,status:'passed',keys:Object.keys(v)}); return v;
  }catch(e){results.push({name,status:'failed',reason:String(e).slice(0,1800)});return null;}
 }
 const isModel=x=>pathOf(x)==='src/model.ts';
 const isConsumer=x=>pathOf(x)==='src/consumer.ts';
 await call('workspace_info',{},v=>assert.equal(v.id,workspaceId));
 await call('workspace_index',{},v=>{assert.ok(v.entries.some(isModel));assert.ok(v.entries.some(isConsumer));});
 await call('workspace_index_status',{},v=>{assert.equal(v.indexed,true);assert.ok(v.snapshot.entries.some(isModel));assert.match(v.generation,/^[a-f0-9]{64}$/);});
 await call('repo_map',{},v=>{assert.equal(v.indexed,true);assert.ok(v.entries.some(isModel));});
 for(const name of ['symbol_search','find_definition','find_references','find_implementations','call_hierarchy','type_search']){
  await call(name,{query:'AuditMarker'},v=>{assert.equal(v.indexed,true);assert.ok(v.matches.some(x=>isModel(x)&&x.symbols.includes('AuditMarker')));assert.ok(v.matches.some(isConsumer));});
 }
 for(const name of ['context_expand','dependency_context'])await call(name,{path:'src/consumer.ts'},v=>assert.ok(v.references.some(x=>isConsumer(x)&&x.imports.includes('./model'))));
 const ctx=await call('workspace_context',{query:'AuditMarker',pageSize:1},v=>{assert.ok(v.files.length===1);assert.equal(v.hasMore,true);assert.ok(v.continuationToken);});
 if(ctx)await call('workspace_context_continue',{continuationToken:ctx.continuationToken,pageSize:1},v=>{assert.equal(v.files.length,1);assert.notEqual(pathOf(v.files[0]),pathOf(ctx.files[0]));});
 const scan=await call('workspace_full_scan',{path:'src',pageSize:1},v=>{assert.equal(v.files.length,1);assert.equal(v.hasMore,true);assert.ok(v.continuationToken);});
 if(scan)await call('workspace_full_scan_continue',{continuationToken:scan.continuationToken,pageSize:2},v=>{assert.equal(v.files.length,2);assert.equal(v.hasMore,false);assert.ok(!v.files.some(x=>pathOf(x)===pathOf(scan.files[0])));});
 await call('workspace_snapshot',{},v=>{assert.equal(v.workspace.id,workspaceId);assert.equal(v.project.git.repository,true);assert.equal(v.project.git.changedFiles,1);});
 await call('git_history_context',{maxCommits:1},v=>assert.match(JSON.stringify(v.history),/Fixture baseline/));
 await call('git_blame_context',{path:'src/model.ts'},v=>{assert.equal(v.blame.exitCode,0);assert.match(v.blame.stdout,/AuditMarkerFactory/);});
 await call('affected_modules',{},v=>{assert.ok(v.changedPaths.some(x=>String(x).replaceAll('\\','/')==='src/other.ts'));assert.ok(v.modules.includes('src'));});
 await call('review_changes',{},v=>{assert.match(JSON.stringify(v.diff),/Other = 10/);assert.match(JSON.stringify(v.history),/Fixture baseline/);});
 await call('capabilities',{},v=>{assert.equal(v.primitiveToolsRemainAvailable,true);assert.ok(v.categories);});
 await call('tool_categories',{},v=>assert.ok(v.categories));
 await call('tool_aliases',{},v=>assert.equal(v.aliases.read,'read_file'));
 for(const name of ['tool_dynamic_filter','tool_function_find'])await call(name,{query:'read_file',limit:10},v=>{assert.ok(v.matches.some(x=>x.name==='read_file'));assert.equal(v.authorizationUnchanged,true);});
 await call('route_intent',{prompt:'find and read source file'},v=>{assert.equal(v.authorizationUnchanged,true);assert.equal(v.selectedModel,'deterministic');assert.ok(v.route);});
 await call('live_logs_status',{},v=>{assert.equal(v.source,'native-activity');assert.equal(v.sourceState,'active');});
 // Exercise host-observed diff evidence on all native platforms, independently
 // of the Windows-only protected engineering-job execution fixture.
 const database=new DatabaseSync(join(root,'profile','lnwjud.sqlite'));
 try {
  database.prepare('INSERT OR REPLACE INTO settings (key, value) VALUES (?, ?)').run(
   'engineering_harness_settings_v1',JSON.stringify({schemaVersion:1,enabled:true,profile:'senior',applyTo:'all_workspaces',autoProjectAssessment:true}));
 }finally{database.close();}
 const engineering=await call('engineering_start_task',{goalKey:'audit-engineering',objective:'Refactor database migration',leaseSeconds:120},v=>{
  assert.equal(v.acquired,true);assert.equal(v.engineering.nativePolicyVersion,1);
 });
 if(engineering){
  const access={goalId:engineering.goalId,leaseToken:engineering.leaseToken,expectedRevision:engineering.revision,expectedUserIntentRevision:engineering.userIntentRevision};
  const diff=await call('engineering_inspect_diff',access,v=>{
   assert.equal(v.evidence.source,'host_observed');
   assert.match(v.evidence.sourceDigest,/^[a-f0-9]{64}$/);
   assert.equal(v.revision,engineering.revision+1);
  });
  if(diff){
   await call('engineering_get_status',{goalId:engineering.goalId},v=>{
    assert.equal(v.goalId,engineering.goalId);
    assert.ok(!v.unresolvedGateIds.includes('diff'));
   });
   const stale=await send('tools/call',{name:'engineering_inspect_diff',arguments:access});
   assert.equal(stale.isError,true);assert.equal(stale.structuredContent.error.code,'CONFLICT');
   results.push({name:'engineering_stale_diff_revision',status:'passed'});
   const revised=await call('revise_goal_intent',{...access,expectedRevision:diff.revision,steering:'Recheck the diff after revised scope',staleEngineeringGateIds:['diff'],userConfirmed:true},v=>{
    assert.equal(v.userIntentRevision,engineering.userIntentRevision+1);
    assert.equal(v.engineering.gates.find(gate=>gate.id==='diff').status,'stale');
   });
   if(revised)await call('finish_goal',{...access,expectedRevision:revised.revision,expectedUserIntentRevision:revised.userIntentRevision,status:'blocked',summary:'Isolated evidence fixture; validation gates not claimed complete'},v=>assert.equal(v.status,'blocked'));
  }
 }
 const goal=await call('run_goal',{goalKey:'audit-only-fixture',objective:'Test owned goal enumeration',scheduledContinuation:'off'},v=>assert.ok(v.goalId));
 if(goal){
  await call('list_goals',{status:'active'},v=>assert.match(JSON.stringify(v),new RegExp(goal.goalId)));
  const missing=await send('tools/call',{name:'get_scheduled_continuation',arguments:{goalId:goal.goalId,latest:true}});
  assert.equal(missing.isError,true);
  assert.equal(missing.structuredContent.error.code,'INVALID_INPUT');
  await call('finish_goal',{goalId:goal.goalId,leaseToken:goal.leaseToken,expectedRevision:goal.revision,status:'completed',summary:'Isolated audit complete'},v=>assert.equal(v.status,'completed'));
  const unrelated=await call('run_goal',{goalKey:'audit-unrelated',objective:'Verify unrelated goal is fenced',scheduledContinuation:'off'},v=>assert.ok(v.goalId));
  const scheduled=await call('run_goal',{goalKey:'audit-only-scheduled-fixture',objective:'Validate local reservation lookup',scheduledContinuation:'auto'},v=>assert.ok(v.goalId));
  if(scheduled){
   const prepared=await call('prepare_scheduled_continuation',{goalId:scheduled.goalId,leaseToken:scheduled.leaseToken,expectedRevision:scheduled.revision,currentPhase:'Fixture',summary:'Isolated database only',nextAction:'Verify readback',blockers:[],stepUpdates:[],evidence:[],activeTaskIds:[]},v=>{assert.equal(v.outcome,'prepared');assert.ok(v.continuation.continuationId);});
   if(prepared){
    await call('get_scheduled_continuation',{continuationId:prepared.continuation.continuationId},v=>{assert.equal(v.continuationId,prepared.continuation.continuationId);assert.equal(v.goalId,scheduled.goalId);assert.equal(v.status,prepared.continuation.status);});
    const denied=await send('tools/call',{name:'finish_goal',arguments:{goalId:unrelated.goalId,leaseToken:unrelated.leaseToken,expectedRevision:unrelated.revision,status:'completed',summary:'Isolated audit complete'}});
    assert.equal(denied.isError,true);assert.equal(denied.structuredContent.error.code,'CONFLICT');
    results.push({name:'rolling_goal_fence',status:'passed',note:'Unrelated goal cannot finish while a rolling goal reserves the workspace'});
    const cannotFinish=await send('tools/call',{name:'finish_goal',arguments:{goalId:scheduled.goalId,leaseToken:scheduled.leaseToken,expectedRevision:prepared.goal.revision,status:'completed',summary:'Isolated preparation fixture only'}});
    assert.equal(cannotFinish.isError,true);assert.equal(cannotFinish.structuredContent.error.code,'CONFLICT');
    results.push({name:'scheduled_goal_finish_fence',status:'passed',note:'Prepared synthetic schedule cannot be silently bypassed'});
    // The isolated fixture has never created a native schedule; delete the temporary database in finally.
   }
  }
 }
 fixtureComplete=true;
}finally{
 clearTimeout(timeout);
 try {
  if(child&&child.exitCode===null&&child.signalCode===null){
   const exited=once(child,'exit').then(()=>true);
   child.stdin.end();
   if(!await Promise.race([exited,delay(3000,false,{ref:false})])){
    child.kill();
    assert.ok(await Promise.race([exited,delay(5000,false,{ref:false})]),'Audit runtime did not exit');
   }
  }
 }finally{
  await rm(root,{recursive:true,force:true,maxRetries:5,retryDelay:100});
 }
 const passed=[...new Set(results.filter(x=>x.status==='passed'&&required.includes(x.name)).map(x=>x.name))].sort();
 assert.equal(await digest(runtime),runtimeSha256,'The audited runtime changed');
 const evidence={schemaVersion:1,kind:'isolated native MCP behavioral probes',releaseParity:false,sourceCommit,sourceDirty,version,runtimeSha256,platform:process.platform,architecture:process.arch,fixtureComplete,required,passed,notCovered:required.filter(name=>!passed.includes(name)),results};
 await writeFile(report,JSON.stringify(evidence,null,2)+'\n',{flag:'wx'});
 process.stdout.write('Native read-contract audit: '+results.filter(x=>x.status==='passed').length+'/'+results.length+' assertion cases, '+passed.length+'/'+required.length+' distinct catalog tools probed; not full parity.\n');
 for(const failure of results.filter(x=>x.status==='failed'))process.stderr.write(failure.name+': '+failure.reason+'\n');
}
assert.ok(fixtureComplete&&results.length>0&&results.every(x=>x.status==='passed'),'Native read-contract behavioral probes failed');
