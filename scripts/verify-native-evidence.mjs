import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {createReadStream,existsSync} from 'node:fs';
import {readFile,writeFile} from 'node:fs/promises';
import {dirname,join,resolve} from 'node:path';
import process from 'node:process';
import {URL,pathToFileURL} from 'node:url';

const catalog=JSON.parse(await readFile(new URL('../config/native-tool-catalog.json',import.meta.url),'utf8'));
assert.equal(new Set(catalog.tools.map(tool=>tool.name)).size,catalog.tools.length);
export function runtimeCatalog(runtime){
  const desktop=process.platform==='win32' || existsSync(join(dirname(runtime),
    process.platform==='darwin'?'lnwjud-macos-host':'lnwjud-linux-host'));
  return catalog.tools.filter(tool=>(tool.scope==='default' || (desktop && tool.scope==='desktop'))
    && (!tool.platforms || tool.platforms.includes(process.platform)));
}
const requiredNames=runtime=>runtimeCatalog(runtime).map(tool=>tool.name).sort();
const version=JSON.parse(await readFile(new URL('../package.json',import.meta.url),'utf8')).version;
async function digest(file) {
  const hash=createHash('sha256');
  for await(const bytes of createReadStream(file))hash.update(bytes);
  return hash.digest('hex');
}
function source(){
  const git=args=>execFileSync('git',args,{encoding:'utf8',windowsHide:true}).trim();
  const sourceCommit=git(['rev-parse','HEAD']);
  const sourceDirty=git(['status','--porcelain=v1','--untracked-files=normal']).length>0;
  if(process.env.GITHUB_ACTIONS==='true'){
    assert.equal(sourceCommit,process.env.GITHUB_SHA);
    assert.equal(sourceDirty,false);
  }
  return {sourceCommit,sourceDirty};
}
export async function beginEvidence(runtime,output){
  if(!output)return null;
  assert.equal(execFileSync(runtime,['--version'],{encoding:'utf8',windowsHide:true}).trim(),'lnwjud-runtime '+version);
  return {runtime,output:resolve(output),identity:{...source(),runtimeSha256:await digest(runtime),version,platform:process.platform,architecture:process.arch}};
}
export async function finishEvidence(started,kind,observed){
  if(!started)return;
  const required=requiredNames(started.runtime);
  assert.deepEqual(source(),{sourceCommit:started.identity.sourceCommit,sourceDirty:started.identity.sourceDirty});
  assert.equal(await digest(started.runtime),started.identity.runtimeSha256,'The tested runtime changed');
  const passed=[...new Set(observed)].sort();
  assert.ok(passed.length>0&&passed.every(name=>required.includes(name)));
  await writeFile(started.output,JSON.stringify({
    schemaVersion:1,kind,releaseParity:false,fixtureComplete:true,...started.identity,required,passed,
    notCovered:required.filter(name=>!passed.includes(name)),
  },null,2)+'\n',{flag:'wx'});
}

export async function verifyBehavioralCoverage(directory,runtime){
  const required=requiredNames(runtime);
  const started=await beginEvidence(runtime,join(directory,'mcp-coverage.json'));
  const suites=[
    ['mcp-contract.json','native MCP transport and mutation fixtures'],
    ['dev-tools.json','native developer tool fixtures'],
    ['read-contract.json','isolated native MCP behavioral probes'],
  ];
  const covered=new Map(required.map(name=>[name,[]]));
  const reports=[];
  for(const [file,kind] of suites){
    const path=join(directory,file);
    const report=JSON.parse(await readFile(path,'utf8'));
    assert.equal(report.schemaVersion,1);
    assert.equal(report.kind,kind);
    assert.equal(report.releaseParity,false);
    assert.equal(report.fixtureComplete,true);
    for(const [key,value] of Object.entries(started.identity))assert.equal(report[key],value,file+' identity '+key);
    assert.deepEqual(report.required,required);
    assert.ok(Array.isArray(report.passed)&&report.passed.length>0);
    assert.equal(new Set(report.passed).size,report.passed.length);
    assert.deepEqual(report.notCovered,required.filter(name=>!report.passed.includes(name)));
    for(const name of report.passed){
      assert.ok(covered.has(name),file+' reported unknown tool '+name);
      covered.get(name).push(file);
    }
    reports.push({file,sha256:await digest(path),passed:report.passed.length});
  }
  const missing=[...covered].filter(([,suites])=>suites.length===0).map(([name])=>name);
  assert.deepEqual(missing,[],'Every default catalog tool must have at least one completed behavioral fixture');
  assert.equal(await digest(runtime),started.identity.runtimeSha256);
  return {
    schemaVersion:1,kind:'native MCP catalog behavioral baseline',releaseParity:false,
    ...started.identity,required,passed:required,notCovered:missing,reports,
    coverage:Object.fromEntries(covered),
    limitations:['Representative behavioral fixtures, not all input combinations or legacy feature equivalence','Desktop probes cover input rejection without controlling a live user session','Scheduled receipts are isolated synthetic fixtures, not a live ChatGPT task','Renderer IPC and platform packaging require independent evidence'],
  };
}
async function merge(directory,runtime){
  const report=await verifyBehavioralCoverage(directory,runtime);
  const {required}=report;
  await writeFile(join(directory,'mcp-coverage.json'),JSON.stringify(report,null,2)+'\n',{flag:'wx'});
  process.stdout.write('Verified baseline assertions for '+required.length+'/'+required.length+' default native MCP tools; not full release parity.\n');
}
if(process.argv[1]&&pathToFileURL(resolve(process.argv[1])).href===import.meta.url){
  assert.equal(process.argv.length,4,'Usage: verify-native-evidence.mjs <evidence-directory> <runtime>');
  await merge(resolve(process.argv[2]),resolve(process.argv[3]));
}
