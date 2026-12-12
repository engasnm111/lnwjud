import assert from 'node:assert/strict';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import process from 'node:process';

export async function verifyHub({ call, desktopRequest, project, folder, observeTools }) {
  const fixture = join(folder, 'test-provider.cjs');
  await writeFile(fixture, [
    "require('node:readline').createInterface({input:process.stdin}).on('line', line => {",
    ' const {id,method,params}=JSON.parse(line); if(!id)return;',
    " const result=({'initialize':{protocolVersion:params.protocolVersion,capabilities:{tools:{},resources:{}},serverInfo:{name:'fixture',version:'1'}},",
    " 'tools/list':{tools:[{name:'echo',inputSchema:{type:'object'}}]},'resources/list':{resources:[{uri:'demo://fixture',name:'demo'}]},",
    " 'tools/call':{content:[{type:'text',text:params.arguments?.text}]}})[method];",
    " console.log(JSON.stringify({jsonrpc:'2.0',id,result}));",
    '});',
  ].join('\n'));
  const servers = ['fixture', 'disabled'].map((name) => ({
    name, command: process.execPath, args: [fixture], env: { TEST_PRIVATE: 'local-test-hidden' }, type: 'stdio',
  }));
  const settings = { extensions: { mode: 'allowlist', enabledServers: ['fixture'], extraMcpServers: servers } };
  await desktopRequest('setUserSettings', { settings });
  const base = { workspaceId: project.id };
  const server = { ...base, server: 'fixture' };
  const list = await call('mcp_list', base);
  assert.equal(list.servers.length, 2);
  assert.ok(!JSON.stringify(list).includes('local-test-hidden'));
  assert.equal((await call('mcp_hub', base)).flattened, false);
  assert.deepEqual((await call('mcp_discover', base)).available, ['fixture']);
  assert.equal((await call('mcp_health', { ...base, server: 'disabled' })).error.code, 'PERMISSION_DENIED');
  const approved = async (name, args = server) => {
    const pending = await call(name, args);
    assert.equal(pending.error?.code, 'APPROVAL_REQUIRED', JSON.stringify(pending));
    const { approvalId } = pending.error;
    await desktopRequest('decideApproval', { approvalId, allow: true });
    if (name === 'mcp_call') {
      const mismatch = await call(name, { ...args, arguments: { text: 'changed' }, approvalId });
      assert.equal(mismatch.error.code, 'PERMISSION_DENIED');
    }
    const result = await call(name, { ...args, approvalId });
    assert.ok(!result.error, JSON.stringify(result));
    return result;
  };
  assert.equal((await approved('mcp_health')).serverInfo.name, 'fixture');
  assert.equal((await approved('mcp_describe')).tools[0].name, 'echo');
  assert.equal((await approved('mcp_resources')).resources[0].uri, 'demo://fixture');
  const echo = await approved('mcp_call', { ...server, tool: 'echo', arguments: { text: 'ทดสอบ' }, userConfirmed: true });
  assert.equal(echo.result.content[0].text, 'ทดสอบ');
  await desktopRequest('setUserSettings', { settings: { extensions: {} } });
  assert.deepEqual((await call('mcp_list', base)).servers, []);
  observeTools('mcp_list', 'mcp_hub', 'mcp_discover', 'mcp_health', 'mcp_describe', 'mcp_resources', 'mcp_call');
}
