import assert from 'node:assert/strict';
import {Buffer} from 'node:buffer';
import {runtimeCatalog} from './verify-native-evidence.mjs';
import {verifyPlanning,verifyDatabase} from './verify-native-planning.mjs';
import {verifyDocuments} from './verify-native-documents.mjs';
import {verifyWorkbench} from './verify-native-workbench.mjs';
import {verifyDiagnostics} from './verify-native-diagnostics.mjs';
import {verifyAutomation} from './verify-native-automation.mjs';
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
const catalog=runtimeCatalog(runtime);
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
 await mkdir(join(workspace,'.agents','skills','demo'), {recursive:true});
 await writeFile(join(workspace,'.agents','skills','demo','SKILL.md'),'---\nname: demo\ndescription: Verify the workspace\n---\n# Demo skill\n');
 await writeFile(join(workspace,'demo.plugin.json'),JSON.stringify({name:'demo-plugin',version:'1.0.0',description:'Fixture',skills:['.agents/skills/demo/SKILL.md']}));
 const git=(...args)=>execFileSync('git',['-C',workspace,'-c','user.name=lnwjud fixture','-c','user.email=fixture@invalid.example','-c','commit.gpgSign=false',...args],{encoding:'utf8',windowsHide:true,env:{...process.env,GIT_CONFIG_NOSYSTEM:'1',GIT_CONFIG_GLOBAL:join(root,'empty.gitconfig')}});
 await writeFile(join(workspace,'src','model.ts'),'export interface AuditMarker { value: number }\nexport function AuditMarkerFactory(): AuditMarker { return {value:1}; }\n');
 await writeFile(join(workspace,'src','consumer.ts'),"import { AuditMarkerFactory } from './model';\nexport const AuditMarkerValue = AuditMarkerFactory();\n");
 await writeFile(join(workspace,'src','other.ts'),'export const Other = 9;\n');
 await writeFile(join(workspace,'src','consumer.test.ts'),"import { AuditMarkerValue } from './consumer.js';\n");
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
 const ids=[];
 let offset=0;
 let catalogHash;
 do {
  const page=(await send('tools/call',{name:'tool_schema_list',arguments:{compact:true,limit:40,offset}})).structuredContent;
  catalogHash??=page.catalogInputSchemaSha256;
  assert.equal(page.catalogInputSchemaSha256,catalogHash);
  assert.equal(page.total,listing.length);
  assert.equal(page.offset,ids.length);
  assert.ok(page.schemas.length>0 && page.schemas.every(t=>t.permissions.length===1 && !t.inputSchema));
  ids.push(...page.schemas.map(t=>t.id));
  offset=page.nextOffset;
 } while(offset!==null);
 assert.deepEqual(ids,required);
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
 async function reject(name,args,code){
  const schema=listing.find(t=>t.name===name)?.inputSchema;
  assert.ok(schema,name);
  const reply=await send('tools/call',{name,arguments:schema.properties?.workspaceId?{workspaceId,...args}:args});
  assert.equal(reply.isError,true,name);
  assert.equal(reply.structuredContent.error.code,code,JSON.stringify(reply.structuredContent));
  results.push({name,status:'passed',refused:code});
  return reply.structuredContent.error;
 }
 const isConsumer=x=>pathOf(x)==='src/consumer.ts';
 await call('workspace_info',{},v=>assert.equal(v.id,workspaceId));
 await call('workspace_index',{},v=>{assert.ok(v.entries.some(isModel));assert.ok(v.entries.some(isConsumer));});
 await call('workspace_index_status',{},v=>{assert.equal(v.indexed,true);assert.ok(v.snapshot.entries.some(isModel));assert.match(v.generation,/^[a-f0-9]{64}$/);});
 await call('repo_map',{},v=>{assert.equal(v.indexed,true);assert.ok(v.entries.some(isModel));});
 await call('import_graph',{path:'src/consumer.ts'},v=>assert.ok(v.edges.some(e=>e.from==='src/consumer.ts'&&e.to==='src/model.ts')));
 await call('dependency_graph',{path:'src/model.ts',depth:2},v=>assert.ok(v.dependents.some(e=>e.path==='src/consumer.test.ts'&&e.depth===2)));
 await call('module_graph',{path:'src/consumer.ts'},v=>assert.ok(v.modules.some(m=>m.module==='src'&&m.internalImports===2)));
 await call('trace_symbol',{symbol:'AuditMarkerFactory'},v=>{assert.ok(v.definitions.some(isModel));assert.ok(v.consumers.some(isConsumer));});
 await call('discover_tests',{query:'consumer'},v=>assert.deepEqual(v.tests.map(t=>t.path),['src/consumer.test.ts']));
 await call('test_context',{path:'src/model.ts'},v=>assert.deepEqual(v.tests.map(t=>t.path),['src/consumer.test.ts']));
 await call('symbol_context',{query:'AuditMarkerFactory'},v=>assert.ok(v.matches.some(x=>isModel(x)&&x.exported)));
 await call('context_ranking',{query:'AuditMarkerFactory',limit:1},v=>assert.ok(isModel(v.matches[0])));
 for(const name of ['symbol_search','find_definition','find_references','find_implementations','call_hierarchy','type_search']){
  await call(name,{query:'AuditMarker'},v=>{assert.equal(v.indexed,true);assert.ok(v.matches.some(x=>isModel(x)&&x.symbols.includes('AuditMarker')));assert.ok(v.matches.some(isConsumer));});
 }
 for(const name of ['context_expand','dependency_context'])await call(name,{path:'src/consumer.ts'},v=>assert.ok(v.references.some(x=>isConsumer(x)&&x.imports.includes('./model'))));
 const ctx=await call('workspace_context',{query:'AuditMarker',pageSize:1},v=>{assert.ok(v.files.length===1);assert.equal(v.hasMore,true);assert.ok(v.continuationToken);});
 if(ctx)await call('workspace_context_continue',{continuationToken:ctx.continuationToken,pageSize:1},v=>{assert.equal(v.files.length,1);assert.notEqual(pathOf(v.files[0]),pathOf(ctx.files[0]));});
 const scan=await call('workspace_full_scan',{path:'src',pageSize:1},v=>{assert.equal(v.files.length,1);assert.equal(v.hasMore,true);assert.ok(v.continuationToken);});
 if(scan)await call('workspace_full_scan_continue',{continuationToken:scan.continuationToken,pageSize:3},v=>{assert.equal(v.files.length,3);assert.equal(v.hasMore,false);assert.ok(!v.files.some(x=>pathOf(x)===pathOf(scan.files[0])));});
 await call('workspace_snapshot',{},v=>{assert.equal(v.workspace.id,workspaceId);assert.equal(v.project.git.repository,true);assert.equal(v.project.git.changedFiles,1);});
 await call('project_snapshot',{},v=>{assert.equal(v.project.kind,'node');assert.equal(v.index.indexed,true);});
 for(const name of ['search_all','debug_context']) await call(name,{query:'AuditMarkerFactory'},v=>assert.ok(v.matches.some(isModel)));
 for(const role of ['frontend','backend']) await call(role+'_context',{},v=>{assert.equal(v.role,role);assert.ok(Array.isArray(v.files));});
 await call('dev_context',{},v=>assert.ok(v.tests.some(t=>pathOf(t)==='src/consumer.test.ts')));
 await call('path_context',{executable:'node'},v=>{assert.equal(v.executable,'node');assert.ok(Array.isArray(v.matches));});
 await call('git_context',{},v=>{assert.match(v.unstaged.patch,/Other = 10/);assert.equal(v.staged.patch,'');});
 await call('review_context',{},v=>assert.ok(v.targets.some(t=>pathOf(t)==='src/other.ts')));
 await call('change_context',{},v=>assert.ok(v.changes.some(t=>pathOf(t)==='src/other.ts')));
 await call('changed_symbols',{},v=>assert.ok(v.symbols.some(t=>t.name==='Other' && pathOf(t)==='src/other.ts')));
 await call('coverage_context',{},v=>assert.equal(v.status,'no_report'));
 for(const name of ['test_history','test_failures','regression_report']) await call(name,{},v=>assert.deepEqual(v.runs,[]));
 const image=(await readFile(new URL('../native/runtime/src/mcp/desktop_bridge/ocr-fixture.png',import.meta.url))).toString('base64');
 await call('compare_screenshot',{baseline_base64:image,actual_base64:image},v=>{assert.equal(v.pixelEqual,true);assert.equal(v.comparison,'RGBA8');});
 await call('git_history_context',{maxCommits:1},v=>assert.match(JSON.stringify(v.history),/Fixture baseline/));
 await call('git_blame_context',{path:'src/model.ts'},v=>{assert.equal(v.blame.exitCode,0);assert.match(v.blame.stdout,/AuditMarkerFactory/);});
 await call('affected_modules',{},v=>{assert.ok(v.changedPaths.some(x=>String(x).replaceAll('\\','/')==='src/other.ts'));assert.ok(v.modules.includes('src'));});
 await call('review_changes',{},v=>{assert.match(JSON.stringify(v.diff),/Other = 10/);assert.match(JSON.stringify(v.history),/Fixture baseline/);});
 await call('capabilities',{},v=>{assert.equal(v.primitiveToolsRemainAvailable,true);assert.ok(v.categories);});
 await call('tool_categories',{},v=>assert.ok(v.categories));
 await call('tool_aliases',{},v=>assert.equal(v.aliases.read,'read_file'));
 await call('health',{},v=>{assert.equal(v.status,'ok');assert.equal(v.visibleTools,listing.length);assert.match(v.catalogInputSchemaSha256,/^[a-f0-9]{64}$/);});
 await call('system_info',{},v=>{assert.equal(v.platform,process.platform);assert.equal(v.architecture,process.arch);assert.ok(v.logicalProcessors>0);});
 await call('execution_plan',{prompt:'test the project'},v=>{assert.equal(v.route,'test');assert.deepEqual(v.operations,['workspace_context','discover_tests','test_context']);assert.equal(v.sideEffectsStarted,false);});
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
 const engineering=await call('engineering_start_task',{goalKey:'audit-engineering',objective:'Refactor database migration'},v=>{
  assert.equal(v.acquired,true);assert.equal(v.engineering.nativePolicyVersion,1);
 });
 if(engineering){
  const access={goalId:engineering.goalId,expectedRevision:engineering.revision,expectedUserIntentRevision:engineering.userIntentRevision};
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
  await call('finish_goal',{goalId:goal.goalId,expectedRevision:goal.revision,status:'completed',summary:'Isolated audit complete'},v=>assert.equal(v.status,'completed'));
  const unrelated=await call('run_goal',{goalKey:'audit-unrelated',objective:'Track work independently of a schedule',scheduledContinuation:'off'},v=>assert.ok(v.goalId));
  const scheduled=await call('run_goal',{goalKey:'audit-only-scheduled-fixture',objective:'Validate local reservation lookup',scheduledContinuation:'auto'},v=>assert.ok(v.goalId));
  if(scheduled){
   const prepared=await call('prepare_scheduled_continuation',{goalId:scheduled.goalId,expectedRevision:scheduled.revision,currentPhase:'Fixture',summary:'Isolated database only',nextAction:'Verify readback',blockers:[],stepUpdates:[],evidence:[],activeTaskIds:[]},v=>{assert.equal(v.outcome,'prepared');assert.ok(v.continuation.continuationId);});
   if(prepared){
    await call('get_scheduled_continuation',{continuationId:prepared.continuation.continuationId},v=>{assert.equal(v.continuationId,prepared.continuation.continuationId);assert.equal(v.goalId,scheduled.goalId);assert.equal(v.status,prepared.continuation.status);});
    await call('finish_goal',{goalId:unrelated.goalId,expectedRevision:unrelated.revision,status:'completed',summary:'Isolated audit complete'},v=>assert.equal(v.status,'completed'));
    results.push({name:'independent_goal_completion',status:'passed',note:'An unrelated goal can finish while a schedule is prepared in the same workspace'});
    const cannotFinish=await send('tools/call',{name:'finish_goal',arguments:{goalId:scheduled.goalId,expectedRevision:prepared.goal.revision,status:'completed',summary:'Isolated preparation fixture only'}});
    assert.equal(cannotFinish.isError,true);assert.equal(cannotFinish.structuredContent.error.code,'CONFLICT');
    results.push({name:'scheduled_goal_finish_fence',status:'passed',note:'Prepared synthetic schedule cannot be silently bypassed'});
    // The isolated fixture has never created a native schedule; delete the temporary database in finally.
   }
  }
 }
 await verifyWorkbench({call,reject});
 await verifyDiagnostics({call,send,reject,workspaceId});
 await call('port_context',{},v=>{assert.equal(v.transport,'stdio');assert.equal(v.automatic,v.configuredPort===0);});
 await call('startup_context',{},v=>assert.equal(v.launchAtStartup,false));
 if(process.platform==='win32')await call('registry_context',{},v=>{assert.equal(v.product,'lnwjud');assert.ok(Array.isArray(v.installations));});
 await verifyPlanning({call,send,reject,workspaceId});
 await verifyAutomation({call,send,reject,workspaceId});
 await verifyDatabase({call,reject,workspace});
 await verifyDocuments({call,workspace,workspaceId,reject});
 const monitor=await call('workspace_index_watch',{debounceMs:250},v=>assert.equal(v.running,true));
 if(monitor){
  await writeFile(join(workspace,'src','watch-fixture.txt'),'watch');
  let changed=false;
  for(let poll=0;poll<40;poll++){
   await delay(100);
   const frame=await send('tools/call',{name:'workspace_index_status',arguments:{workspaceId}});
   if(frame.structuredContent?.watcher?.changed){
     assert.equal(frame.structuredContent.watcher.watchId,monitor.watchId);
     changed=true;
     break;
   }
  }
  await reject('workspace_index_stop',{watchId:'other'},'CONFLICT');
  await call('workspace_index_stop',{watchId:monitor.watchId},v=>assert.ok(v.stopped && !v.watcher.running));
  assert.ok(changed,'No change notification from the active workspace monitor');
 }
 if(process.platform==='win32'){
  const wave=Buffer.alloc(124,0);
  wave.write('RIFF');wave.writeUInt32LE(wave.length-8,4);wave.write('WAVEfmt ',8);
  wave.writeUInt32LE(16,16);wave.writeUInt16LE(1,20);wave.writeUInt16LE(1,22);
  wave.writeUInt32LE(8000,24);wave.writeUInt32LE(8000,28);wave.writeUInt16LE(1,32);
  wave.writeUInt16LE(8,34);wave.write('data',36);wave.writeUInt32LE(80,40);
  await writeFile(join(workspace,'test.wav'),wave);
  for(const [name,args] of Object.entries({
   audio:{action:'play',file_path:'test.wav'},
   clipboard:{action:'get_text'},
   notification:{title:'lnwjud',message:'Test preview'},
   file_dialog:{action:'open'},
  })) await call(name,{...args,dry_run:true},v=>{assert.equal(v.dryRun,true);assert.equal(v.executed,false);});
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
