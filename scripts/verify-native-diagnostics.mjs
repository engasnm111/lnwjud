import assert from 'node:assert/strict';
import process from 'node:process';

// Exercise diagnostics entirely through the isolated STDIO workspace. The
// invalid provider below deliberately produces a real failed native request.
export async function verifyDiagnostics({call, send, reject, workspaceId}) {
  const check = async (name, args, validate) => {
    const result = await call(name, args, value => {
      assert.equal(value.workspaceId, workspaceId);
      validate(value);
    });
    assert.ok(result, 'Native diagnostic fixture failed for ' + name);
    return result;
  };
  await check('process_context', {topCount: 4}, value => {
    assert.equal(value.scope, 'current_workspace_and_connection');
    assert.ok(value.processes.length <= 4);
    assert.equal(Object.values(value.counts).reduce((sum, n) => sum + n, 0), value.total);
    for (const item of value.processes) assert.deepEqual(Object.keys(item).sort(), ['processId', 'state']);
  });
  await check('installed_runtime_context', {}, value => {
    assert.equal(value.platform, process.platform);
    assert.equal(value.architecture, process.arch);
    assert.match(value.version, /^\d+\.\d+\.\d+$/);
    assert.match(value.sqliteVersion, /^\d+\./);
    assert.ok(value.sizeBytes > 0);
    assert.ok(value.project.platforms.includes('node'));
    assert.ok(value.providerSettings.some(p => p.provider === 'browser' && typeof p.enabled === 'boolean'));
  });
  if (process.platform === 'win32') {
    await check('windows_environment', {}, value => {
      assert.equal(value.platform, process.platform);
      assert.equal(value.available, true);
      assert.equal(value.status, 'ready');
      assert.ok(!Object.hasOwn(value, 'environment'));
    });
  }
  await check('service_context', {service: 'lnwjud'}, value => {
    assert.equal(value.source, 'current_native_mcp_host');
    assert.equal(value.status, 'running');
  });
  await reject('service_context', {service: 'unrelated-service'}, 'INVALID_INPUT');
  const identity = await send('tools/call', {name: 'workspace_info', arguments: {workspaceId}});
  assert.equal(identity.structuredContent.id, workspaceId);
  const latest = await check('event_log_context', {toolName: 'workspace_info', maxEvents: 1}, value => {
    assert.equal(value.returned, 1);
    assert.equal(value.resultCounts.SUCCESS, 1);
    assert.equal(value.events[0].toolName, 'workspace_info');
    assert.ok(value.events[0].callId);
    assert.ok(!Object.hasOwn(value.events[0], 'sessionId'));
  });
  await check('event_watch', {
    toolName: 'workspace_info', since: '1970-01-01T00:00:00Z', waitMs: 0, maxEvents: 200,
  }, value => {
    assert.ok(value.events.some(e => e.callId === latest.events[0].callId));
    assert.equal(value.timedOut, false);
    assert.equal(value.persistentSubscription, false);
  });
  await check('event_watch', {toolName: 'workspace_info', waitMs: 1}, value => {
    assert.equal(value.returned, 0);
    assert.equal(value.timedOut, true);
  });
  await reject('event_watch', {waitMs: 2001}, 'INVALID_INPUT');
  await reject('event_log_context', {provider: 'unrelated-provider'}, 'INVALID_INPUT');
  await check('crash_trace', {toolName: 'event_log_context'}, value => {
    assert.equal(value.status, 'failure_evidence');
    assert.equal(value.systemCrashDataAvailable, false);
    assert.ok(value.events.some(e => e.resultCode === 'INVALID_INPUT'));
    assert.ok(value.events.every(e => e.toolName === 'event_log_context' && e.resultCode !== 'SUCCESS'));
  });
}
