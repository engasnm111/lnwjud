// Prepare an isolated acceptance project. Never reuse, overwrite or delete an existing directory.
import {execFileSync} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {copyFile, mkdir, readFile, writeFile} from 'node:fs/promises';
import {join, resolve} from 'node:path';
import process from 'node:process';
import {fileURLToPath, URL} from 'node:url';
import {DatabaseSync} from 'node:sqlite';
import {Buffer} from 'node:buffer';
import { samplePdf } from './verify-native-documents.mjs';

const root=fileURLToPath(new URL('../',import.meta.url));
const {version}=JSON.parse(await readFile(join(root,'package.json'),'utf8'));
if(process.argv.length!==3)throw new Error('Supply a new directory outside your source checkout.');
const destination=resolve(process.argv[2]);
const token=randomBytes(5).toString('hex').toUpperCase();
await mkdir(destination);
const file=(name,content)=>writeFile(join(destination,name),content,{flag:'wx'});
const git=(...args)=>execFileSync('git',['-C',destination,'-c','user.name=lnwjud test','-c','user.email=fixture@invalid.example',
  '-c','commit.gpgSign=false','-c','core.hooksPath='+join(destination,'no-hooks'),...args],
{windowsHide:true,env:{...process.env,GIT_CONFIG_NOSYSTEM:'1',GIT_CONFIG_GLOBAL:join(destination,'no-config')},encoding:'utf8'});
await mkdir(join(destination,'src'));
await mkdir(join(destination,'scratch'));
await file('scratch/.gitkeep','');
await file('fixture.json',JSON.stringify({product:'lnwjud',version,token,expectedTotal:42,screenTitle:'LNWJUD TEST '+token},null,2)+'\n');
await file('src/total.js','export function total(a,b) { return a + b; }\n');
await file('src/total.test.js',"import { total } from './total.js';\nimport assert from 'node:assert/strict';\nimport test from 'node:test';\ntest('fixture',()=>assert.equal(total(20,22),42));\n");
await file('package.json',JSON.stringify({name:'lnwjud-local-acceptance',private:true,type:'module',
  scripts:{test:'node --test',build:'node --check src/total.js',lint:'node --check src/total.test.js',typecheck:'node --check src/total.js',
    benchmark:'node src/total.test.js',dev:'node src/total.test.js'}},null,2)+'\n');
await file('note.txt','ทดสอบภาษาไทย ช้าง ๔๒\nLNWJUD '+token+'\n');
await file('demo.ics','BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:local-1\r\nSUMMARY:Demo test\r\nDTSTART:20270101T100000Z\r\nEND:VEVENT\r\nBEGIN:VTODO\r\nUID:local-2\r\nSUMMARY:ตรวจสอบ 42\r\nEND:VTODO\r\nEND:VCALENDAR\r\n');
await file('demo.vcf','BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Test User\r\nEMAIL:fixture@invalid.example\r\nEND:VCARD\r\n');
await file('demo.plugin.json',JSON.stringify({name:'demo-plugin',version:'1.0.0',description:'Local metadata only',skills:['.agents/skills/demo/SKILL.md']}));
await mkdir(join(destination,'.agents','skills','demo'),{recursive:true});
await file('.agents/skills/demo/SKILL.md','---\nname: demo\ndescription: Verify the workspace\n---\n# Demo skill\nThis is test data.\n');
await copyFile(join(root,'native/runtime/src/mcp/desktop_bridge/ocr-fixture.png'),join(destination,'hello.png'));
const wave=Buffer.alloc(124,0);
wave.write('RIFF');wave.writeUInt32LE(116,4);wave.write('WAVEfmt ',8);wave.writeUInt32LE(16,16);
wave.writeUInt16LE(1,20);wave.writeUInt16LE(1,22);wave.writeUInt32LE(8000,24);wave.writeUInt32LE(8000,28);
wave.writeUInt16LE(1,32);wave.writeUInt16LE(8,34);wave.write('data',36);wave.writeUInt32LE(80,40);
await file('silence.wav',wave);
await file('documents-baseline.pdf', samplePdf(1));
await file('documents-actual.pdf', samplePdf(2));
await file('stock.xml', '<dataroot><Stock><Name>ชา</Name><Qty>20</Qty></Stock><Stock><Name>กาแฟ</Name><Qty>22</Qty></Stock></dataroot>\n');
const db=new DatabaseSync(join(destination,'fixture.sqlite'));
try{
  db.exec("CREATE TABLE inventory (id INTEGER PRIMARY KEY, name TEXT, quantity INTEGER); INSERT INTO inventory VALUES(1,'ชา',20),(2,'กาแฟ',22)");
}finally{db.close();}
await file('window.html',`<!doctype html>
<html lang="th"><head><meta charset="utf-8"><title>LNWJUD TEST ${token}</title>
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">
<style>
*{box-sizing:border-box}body{margin:0;background:#eef3f8;color:#102f45;font:20px/1.5 "Segoe UI",sans-serif}main{max-width:760px;margin:8vh auto;background:white;border-radius:24px;padding:44px;box-shadow:0 15px 40px #102f4510}small{color:#16645c;font-weight:bold;letter-spacing:.1em}h1{margin:12px 0 20px;font-size:42px}input,button,output{font:inherit;border-radius:10px;display:block;width:100%;padding:16px;margin:10px 0}input{border:2px solid #53788a}button{color:white;background:#1655aa;border:0;cursor:pointer}output{background:#f4f6f7}output[data-ok=true]{background:#d2f7e6;color:#045032}button:focus,input:focus{outline:4px solid #f0aa2e}
</style></head><body><main><small>LOCAL TEST · LNWJUD ${version}</small><h1>HELLO 123</h1>
<p>รหัสหน้าต่าง <strong>${token}</strong></p>
<label for="check">ข้อความทดสอบ</label><input id="check" type="text" autocomplete="off" autofocus>
<button type="button" id="verify">ตรวจข้อความ</button>
<output id="result" aria-live="polite">พร้อมทดสอบ</output>
<script>
const field=document.getElementById('check');
const result=document.getElementById('result');
document.getElementById('verify').onclick=()=>{
 const ok=field.value==='LNWJUD-${token}';
 result.dataset.ok=String(ok);
 result.textContent=ok?'PASS 42 · ${token}':'FAIL · ข้อความไม่ตรงกับรหัส';
};
</script></main></body></html>`);
git('init','--initial-branch=main');
git('add','.');
git('commit','-m','Local lnwjud acceptance project');
await file('src/change.js',"import {total} from './total.js';\nexport const answer=total(20,22);\n");
process.stdout.write(JSON.stringify({project:destination,version,title:'LNWJUD TEST '+token})+'\n');
