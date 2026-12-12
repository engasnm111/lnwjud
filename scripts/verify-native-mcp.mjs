import assert from 'node:assert/strict';
import { Buffer } from 'node:buffer';
import { execFile, spawn, spawnSync } from 'node:child_process';
import console from 'node:console';
import { createHash, randomBytes, randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { mkdir, mkdtemp, readFile, realpath, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import process from 'node:process';
import { createInterface } from 'node:readline';
import { promisify } from 'node:util';
import { beginEvidence, finishEvidence } from './verify-native-evidence.mjs';
import { verifyHub } from './verify-native-hub.mjs';
import { verifyRepositories } from './verify-native-repositories.mjs';

const { fetch } = globalThis;
const binary = resolve(process.argv[2] ?? `native/runtime/target/debug/lnwjud-runtime${process.platform === 'win32' ? '.exe' : ''}`);
const evidence = await beginEvidence(binary, process.argv[3]);
const probed = new Set();
const observeTools = (...names) => names.forEach(name => probed.add(name));
const legacy = '2025-11-25';
const modern = '2026-07-28';
const clientInfo = { name: 'lnwjud-native-contract', version: '1.0.0' };
const fixtureText = 'ข้อความทดสอบ\r\nsecond line\r\n';
const tempRoot = await realpath(tmpdir());
const folder = await mkdtemp(join(tempRoot, 'lnwjud-native-mcp-'));
const verifyWindowsEngineering = process.platform === 'win32' && process.env.LNWJUD_VERIFY_WINDOWS_ENGINEERING === '1';
const requestTimeout = () => globalThis.AbortSignal.timeout(20_000);
let requestId = 0;

try {
  const workspace = join(folder, 'workspace');
  await mkdir(workspace);
  await writeFile(join(workspace, 'fixture.txt'), fixtureText);
  await mkdir(join(workspace, 'build'));
  await writeFile(join(workspace, 'build', 'artifact.txt'), fixtureText);
  await writeFile(join(workspace, 'sample.generated.txt'), fixtureText);
  await writeFile(join(folder, 'outside.txt'), 'outside the approved directory');
  const git = (...args) => promisify(execFile)('git', ['-C', workspace,
    '-c', 'user.name=lnwjud fixture', '-c', 'user.email=fixture@invalid.example', '-c', 'commit.gpgSign=false', ...args],
  { windowsHide: true, env: { ...process.env, GIT_CONFIG_NOSYSTEM: '1', GIT_CONFIG_GLOBAL: join(folder, 'empty.gitconfig') } });
  await git('init', '--initial-branch=main');
  await writeFile(join(workspace, 'tracked.md'), 'original\n');
  await git('add', '--', 'tracked.md');
  await git('commit', '-m', 'Native contract fixture');
  await writeFile(join(workspace, 'tracked.md'), 'updated content\n');

  const args = ['--workspace', workspace, '--data-path', join(folder, 'data')];
  await withHost([...args, '--mcp-stdio'], verifyStdio);
  const desktopProfile = join(folder, 'desktop-profile');
  await withHost(['--desktop-ipc', '--data-path', desktopProfile], async (desktop) => {
    const lines = createInterface({ input: desktop.stdout });
    try {
      const desktopRequest = desktopRequests(desktop, lines);
      const project = await desktopRequest('addProject', { path: workspace });
      assert.ok(project.id);
      const marker = join(desktopProfile, 'profile-stdio-v1.json');
      assert.ok((await readFile(marker, 'utf8')).trim().length > 32);
      let disconnectedJob;
      await withHost(['--mcp-stdio', '--data-path', desktopProfile, '--workspace', workspace], (adapter) =>
        verifyStdio(adapter, undefined, async (send) => {
          const args = { workspaceId: project.id, path: 'approved.md', content: 'อนุมัติแล้ว\n', userConfirmed: true };
          const write = (extra = {}) => send('tools/call', { name: 'write_file', arguments: { ...args, ...extra } });
          const requested = await write();
          assert.equal(requested.structuredContent.error.code, 'APPROVAL_REQUIRED');
          const approvalId = requested.structuredContent.error.approvalId;
          await assert.rejects(readFile(join(workspace, 'approved.md')), { code: 'ENOENT' });
          const snapshot = await desktopRequest('snapshot', {});
          assert.ok(snapshot.pendingApprovals.some((entry) => entry.approvalId === approvalId && entry.target === args.path));
          assert.equal(await desktopRequest('decideApproval', { approvalId, allow: true }), true);
          const mismatch = await write({ approvalId, content: 'different content' });
          assert.equal(mismatch.structuredContent.error.code, 'PERMISSION_DENIED');
          const accepted = await write({ approvalId });
          assert.equal(accepted.structuredContent.created, true);
          assert.equal(await readFile(join(workspace, 'approved.md'), 'utf8'), args.content);
          const call = async (name, arguments_) =>
            (await send('tools/call', { name, arguments: arguments_ })).structuredContent;
          const toolNames = async () => (await send('tools/list', {})).tools.map((tool) => tool.name);
          const history = await desktopRequest('getCallHistory', {
            workspaceId: project.id, toolName: 'write_file', transport: 'local_stdio', limit: 20,
          });
          assert.ok(history.items.some(item => item.resultCode === 'SUCCESS'));
          assert.ok(history.items.every(item => item.transport === 'local_stdio'));
          assert.ok(!(await toolNames()).includes('office_list_worksheets'));
          await desktopRequest('setOptionalProvider', { provider: 'office', enabled: true });
          assert.ok((await toolNames()).includes('office_list_worksheets'));
          await desktopRequest('setOptionalProvider', { provider: 'office', enabled: false });
          assert.ok(!(await toolNames()).includes('office_list_worksheets'));
          assert.ok(!(await toolNames()).includes('inspect_workbook'));
          await desktopRequest('setNativeToolAvailability', { name: 'inspect_workbook', enabled: true });
          assert.ok((await toolNames()).includes('inspect_workbook'));
          assert.ok(!(await toolNames()).includes('office_list_worksheets'));
          await desktopRequest('setNativeToolAvailability', { name: 'inspect_workbook' });
          assert.ok(!(await toolNames()).includes('inspect_workbook'));
          await desktopRequest('setNativeToolAvailability', { name: 'search_text', enabled: false });
          assert.ok(!(await toolNames()).includes('search_text'));
          assert.equal((await call('search_text', { query: 'updated' })).error.code, 'PERMISSION_DENIED');
          await desktopRequest('setNativeToolAvailability', { name: 'search_text' });
          assert.ok((await toolNames()).includes('search_text'));
          await desktopRequest('setOptionalProvider', { provider: 'browser', enabled: true });
          const refusedUrl = await call('browser_open_url', { workspaceId: project.id, url: 'file:///outside' });
          assert.equal(refusedUrl.error.code, 'INVALID_INPUT');
          for (const name of ['dom_cdp','dom_snapshot','inspect_web_app','browser_debug_context','console_context','network_context']) {
            assert.ok((await toolNames()).includes(name));
            const missingTarget = await call(name, { workspaceId: project.id });
            assert.equal(missingTarget.error.code, 'INVALID_INPUT');
          }
          await desktopRequest('setOptionalProvider', { provider: 'browser', enabled: false });
          assert.ok(!(await toolNames()).includes('dom_cdp'));
          if (process.platform === 'win32') {
            await desktopRequest('setOptionalProvider', { provider: 'wsl', enabled: true });
            const metadata = await call('wsl_fs', { workspaceId: project.id, operation: 'metadata', path: 'fixture.txt' });
            assert.equal(metadata.bytes, Buffer.byteLength(fixtureText));
            const reverse = await call('wsl_fs', { workspaceId: project.id, path: metadata.wslPath, direction: 'wsl_to_windows' });
            assert.equal(reverse.windowsPath, metadata.windowsPath);
            const shellString = await call('wsl_exec', { workspaceId: project.id, distro: 'Ubuntu', executable: 'sh', arguments: ['-c','echo'] });
            assert.equal(shellString.error.code, 'INVALID_INPUT');
            await desktopRequest('setOptionalProvider', { provider: 'wsl', enabled: false });
            assert.ok(!(await toolNames()).includes('wsl_exec'));
          }
          const editArgs = { workspaceId: project.id, path: args.path, oldText: 'อนุมัติแล้ว', newText: 'แก้ไขแล้ว' };
          const stale = await call('edit_file', { ...editArgs, expectedOccurrences: 2 });
          assert.equal(stale.error.code, 'CONFLICT');
          const awaitingEdit = await call('edit_file', editArgs);
          assert.equal(awaitingEdit.error.code, 'APPROVAL_REQUIRED');
          const editApproval = awaitingEdit.error.approvalId;
          await desktopRequest('decideApproval', { approvalId: editApproval, allow: true });
          const edited = await call('edit_file', { ...editArgs, approvalId: editApproval });
          assert.equal(edited.replacements, 1);
          assert.equal(await readFile(join(workspace, 'approved.md'), 'utf8'), 'แก้ไขแล้ว\n');
          const activity = await desktopRequest('getActivitySummary');
          const editRow = activity.workLog.find(row => row.toolName === 'edit_file' && row.kind === 'result' && row.resultCode === 'SUCCESS');
          assert.ok(editRow?.targetDetail?.detailRef);
          const full = await desktopRequest('resolveActivityTargetDetail', { detailRef: editRow.targetDetail.detailRef });
          assert.equal(full.status, 'complete');
          assert.ok(full.detail.items.includes('oldText: อนุมัติแล้ว'));
          assert.ok(full.detail.items.includes('newText: แก้ไขแล้ว'));
          const matches = await desktopRequest('searchActivityTargetDetails', { query: 'แก้ไขแล้ว', candidates: [{id: editRow.id, detailRef: editRow.targetDetail.detailRef}] });
          assert.deepEqual(matches.matchingIds, [editRow.id]);
          const exported = await desktopRequest('exportWorkLog', { rowIds: ['audit:' + editRow.id], locale: 'th' });
          assert.ok(exported.includes('newText: แก้ไขแล้ว'));
          const checkpoints = await call('list_checkpoints', { workspaceId: project.id });
          assert.ok(checkpoints.checkpoints.some((item) => item.checkpointId === edited.checkpointId));
          assert.ok(!JSON.stringify(checkpoints).includes('อนุมัติแล้ว'));
          const restore = { workspaceId: project.id, checkpointId: edited.checkpointId };
          const awaitingRestore = await call('restore_checkpoint', restore);
          assert.equal(awaitingRestore.error.code, 'APPROVAL_REQUIRED');
          const restoreApproval = awaitingRestore.error.approvalId;
          await desktopRequest('decideApproval', { approvalId: restoreApproval, allow: true });
          const restored = await call('restore_checkpoint', { ...restore, approvalId: restoreApproval });
          assert.notEqual(restored.checkpointId, edited.checkpointId);
          assert.equal(await readFile(join(workspace, 'approved.md'), 'utf8'), args.content);
          observeTools('write_file', 'edit_file', 'list_checkpoints', 'restore_checkpoint');
          await verifyFileOperations(call, desktopRequest, project.id, workspace, accepted.structuredContent.operationId);
          const repair = await call('self_heal_plan',{workspaceId:project.id});
          assert.equal(repair.action,'workspace_index',JSON.stringify(repair));
          const repairArgs = {workspaceId:project.id,planSha256:repair.planSha256,userConfirmed:true};
          const repairPending = await call('self_heal_apply',repairArgs);
          assert.equal(repairPending.error.code,'APPROVAL_REQUIRED');
          const repairApproval = repairPending.error.approvalId;
          await desktopRequest('decideApproval',{approvalId:repairApproval,allow:true});
          const fixed = await call('self_heal_apply',{...repairArgs,approvalId:repairApproval});
          assert.equal(fixed.repaired,true,JSON.stringify(fixed));
          assert.equal((await call('self_heal_plan',{workspaceId:project.id})).action,'none');
          observeTools('self_heal_plan','self_heal_apply');
          const registration = { workspaceId: project.id, path: join(workspace, 'build') };
          const outside = await call('workspace_register', { ...registration, path: folder });
          assert.equal(outside.error.code, 'PATH_OUTSIDE_WORKSPACE');
          const register = async () => {
            const pending = await call('workspace_register', registration);
            assert.equal(pending.error.code, 'APPROVAL_REQUIRED');
            const { approvalId } = pending.error;
            await desktopRequest('decideApproval', { approvalId, allow: true });
            return call('workspace_register', { ...registration, approvalId });
          };
          const child = await register();
          assert.ok(child.id && child.id !== project.id);
          assert.equal((await register()).id, child.id);
          const snapshotAfterRegistration = await desktopRequest('snapshot');
          assert.deepEqual(snapshotAfterRegistration.activeWorkspaces, [project.id]);
          assert.ok(snapshotAfterRegistration.workspaces.some((row) => row.id === child.id));
          observeTools('workspace_register');
          await verifyHub({ call, desktopRequest, project, folder, observeTools });
          await verifyRepositories({ call, desktopRequest, project, workspace, observeTools });
          const schedules = await call('scheduler', { workspaceId: project.id, action: 'list', dryRun: true });
          assert.equal(schedules.readOnly, true);
          assert.equal(schedules.enumerated, false);
          assert.equal((await call('scheduler', { workspaceId: project.id, action: 'run', dryRun: true })).error.code, 'INVALID_INPUT');
          observeTools('scheduler');
          const fetchText = (url) => call('web_fetch', { workspaceId: project.id, url });
          for (const url of ['file:///outside','https://127.0.0.1/','https://username:password@example.org/']) {
            assert.equal((await fetchText(url)).error.code,'INVALID_INPUT');
          }
          const webPending = await fetchText('https://example.org/fixture');
          assert.equal(webPending.error.code,'APPROVAL_REQUIRED');
          await desktopRequest('decideApproval', { approvalId: webPending.error.approvalId, allow: false });
          assert.equal((await fetchText('https://example.org/fixture')).error.code, 'PERMISSION_DENIED');
          observeTools('web_fetch');
          if (verifyWindowsEngineering) {
            disconnectedJob = await verifyContainedJob(send, desktopProfile, workspace, project.id);
          }
        }));
      if (verifyWindowsEngineering) {
        assert.ok(disconnectedJob, 'Expected an owned timeout job before disconnect');
        await verifyDisconnectedJob(desktopProfile, disconnectedJob);
      }
      const denied = spawnSync(binary,
        ['--mcp-stdio', '--data-path', desktopProfile, '--workspace', folder],
        { encoding: 'utf8', timeout: 5_000, windowsHide: true });
      assert.equal(denied.status, 1, JSON.stringify(denied));
      assert.match(denied.stderr, /outside its configured allowed roots|registered Active Project/);
      const exited = once(desktop, 'exit');
      desktop.stdin.end();
      const [status] = await exited;
      assert.equal(status, 0);
      await assert.rejects(readFile(marker), {code: 'ENOENT'});
    } finally {
      lines.close();
    }
  });
  await verifyDesktopAttachesToHeadlessProfile(desktopProfile);
  if (process.env.LNWJUD_VERIFY_NATIVE_SCHEDULED_PREPARE === '1') {
    await verifySchedulePreparation(join(folder, 'native-scheduled-profile'), workspace);
  }
  const token = randomBytes(32).toString('hex');
  const tokenPath = join(folder, 'http.token');
  await writeFile(tokenPath, token, { mode: 0o600 });
  await withHost(
    [...args, '--listen', '127.0.0.1:0', '--http-token-file', tokenPath],
    (child) => verifyHttp(child, token),
  );
  if (process.env.LNWJUD_VERIFY_LEGACY === '1') await verifyLegacyProfile(workspace);
  process.stdout.write('Native MCP verified over STDIO and Streamable HTTP (2025-11-25 and 2026-07-28).\n');
} finally {
  assert.equal(dirname(await realpath(folder)), tempRoot);
  await rm(folder, { recursive: true, force: true });
}
await finishEvidence(evidence, 'native MCP transport and mutation fixtures', probed);

async function withHost(args, verify) {
  const child = spawn(binary, args, { windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'] });
  let stderr = '';
  child.stderr.on('data', (chunk) => {
    stderr = (stderr + chunk).slice(-8192);
  });
  // Each host has its own bounded lifetime: earlier STDIO and scheduled
  // fixtures must not exhaust the later HTTP host's time budget.
  const timeout = globalThis.AbortSignal.timeout(verifyWindowsEngineering ? 120_000 : 60_000);
  const abort = () => child.kill();
  timeout.addEventListener('abort', abort, { once: true });
  try {
    await once(child, 'spawn');
    await verify(child);
  } catch (error) {
    if (stderr.trim()) console.error(stderr.trim());
    throw error;
  } finally {
    timeout.removeEventListener('abort', abort);
    if (child.pid !== undefined && child.exitCode === null && child.signalCode === null) {
      const closed = once(child, 'exit');
      child.kill();
      await closed;
    }
  }
}

function desktopRequests(child, lines) {
  const reader = lines[Symbol.asyncIterator]();
  let sequence = 0;
  return async (command, fields = {}) => {
    child.stdin.write(`${JSON.stringify({ command, requestId: ++sequence, ...fields })}\n`);
    const reply = await reader.next();
    assert.equal(reply.done, false, 'desktop runtime exited before replying');
    const { value, error, requestId } = JSON.parse(reply.value);
    assert.equal(requestId, sequence);
    assert.equal(error, undefined, JSON.stringify(error));
    return value;
  };
}

async function verifyDesktopAttachesToHeadlessProfile(profile) {
  const args = ['--data-path', profile];
  const marker = join(profile, 'profile-stdio-v1.json');
  await withHost([...args, '--mcp-stdio'], async (owner) => {
    const send = await openStdio(owner);
    const readMarker = () => readFile(marker, 'utf8');
    const original = await readMarker();
    const port = JSON.parse(original).port;
    const local = `http://127.0.0.1:${port}/desktop`;
    assert.equal((await fetch(local, { signal: requestTimeout() })).status, 401);
    assert.equal((await fetch(local, { headers: { Origin: 'https://fixture.invalid' }, signal: requestTimeout() })).status, 403);

    await withHost([...args, '--desktop-ipc'], async (desktop) => {
      const lines = createInterface({ input: desktop.stdout });
      const request = desktopRequests(desktop, lines);
      try {
        const snapshot = await request('snapshot');
        const [workspaceId] = snapshot.activeWorkspaces;
        assert.ok(workspaceId);
        assert.equal(await readMarker(), original);

        const change = { workspaceId, path: 'headless-approved.md', content: 'From shared runtime\n' };
        const call = async (name, arguments_) =>
          (await send('tools/call', { name, arguments: arguments_ })).structuredContent;
        const pending = (await call('write_file', change)).error;
        assert.equal(pending.code, 'APPROVAL_REQUIRED');
        const { approvalId } = pending;
        assert.ok((await request('snapshot')).pendingApprovals.some((entry) => entry.approvalId === approvalId));
        await request('decideApproval', { approvalId, allow: true });
        assert.equal((await call('write_file', { ...change, approvalId })).created, true);

        await request('setProjectAccess', { workspaceId, enabled: false });
        assert.equal((await call('read_file', { path: change.path })).error.code, 'PERMISSION_DENIED');
        await request('setProjectAccess', { workspaceId, enabled: true });
        assert.equal((await call('read_file', { path: change.path })).content, change.content);

        const endpoint = await request('startMcp', { workspaceId });
        const ownerExited = once(owner, 'exit');
        owner.stdin.end();
        assert.equal((await request('snapshot')).mcpUrl, endpoint.url);
        assert.equal(await readMarker(), original);
        assert.equal(owner.exitCode, null);

        const desktopExited = once(desktop, 'exit');
        desktop.stdin.end();
        assert.deepEqual(await desktopExited, [0, null]);
        assert.deepEqual(await ownerExited, [0, null]);
        await assert.rejects(readMarker, { code: 'ENOENT' });
      } finally {
        lines.close();
      }
    });
  });
}

async function verifySchedulePreparation(profile, workspace) {
  const args = ['--mcp-stdio', '--data-path', profile, '--workspace', workspace];
  await withHost(args, async (runtime) => {
    const send = await openStdio(runtime);
    const call = async (name, arguments_) =>
      (await send('tools/call', { name, arguments: arguments_ })).structuredContent;
    const start = (goalKey, scheduledContinuation) => call('run_goal', {
      goalKey, objective: 'Validate a new hourly Goal', scheduledContinuation,
    });
    const preparedInput = (goal, input = {}) => ({
      goalId: goal.goalId, expectedRevision: goal.revision,
      currentPhase: 'Validation', summary: 'Prepared known work', nextAction: 'Continue private validation',
      blockers: [], stepUpdates: [], evidence: [], activeTaskIds: [], ...input,
    });
    const prepare = (request) => call('prepare_scheduled_continuation', request);
    const refused = await start('scheduled-explicit-off', 'off');
    assert.equal((await prepare(preparedInput(refused))).error.code, 'CONFLICT');
    assert.equal((await call('get_goal', { goalId: refused.goalId })).revision, refused.revision);

    const goal = await start('scheduled-explicit-auto', 'auto');
    const request = preparedInput(goal, { connectorMention: '@lnwjud' });
    assert.equal((await prepare({ ...request, connectorMention: '@untrusted /other' })).error.code, 'INVALID_INPUT');
    const reserved = await prepare(request);
    assert.equal(reserved.outcome, 'prepared');
    assert.equal(reserved.handoffReady, false);
    assert.equal(reserved.watchdogAction, 'create');
    assert.equal(reserved.goal.revision, goal.revision + 1);
    assert.match(reserved.scheduleRequest.schedule, /RRULE:FREQ=HOURLY;INTERVAL=1/);
    assert.match(reserved.scheduleRequest.prompt, /@lnwjud/);
    const { continuationId, dueAt } = reserved.continuation;
    const duplicate = await prepare(request);
    assert.equal(duplicate.outcome, 'already_prepared');
    assert.equal(duplicate.continuation.continuationId, continuationId);
    assert.equal(duplicate.watchdogAction, 'reconcile');
    assert.equal(duplicate.scheduleRequest, undefined);
    assert.equal((await call('claim_scheduled_continuation', { continuationId })).outcome, 'receipt_required');

    const nativeTaskId = 'fixture-native-schedule';
    const receipt = (expectedVersion, fields) => call('record_scheduled_continuation_receipt', {
      continuationId, expectedVersion, ...fields,
    });
    const confirmation = { outcome: 'created', nativeTaskId, dueAt, runsOn: 'unverified' };
    const differentTime = new Date(Date.parse(dueAt) + 60_000).toISOString();
    assert.equal((await receipt(0, { ...confirmation, dueAt: differentTime })).error.code, 'CONFLICT');
    const unconfirmed = await receipt(0, { outcome: 'create_uncertain', nativeTaskId });
    assert.equal(unconfirmed.status, 'create_uncertain');
    assert.equal((await receipt(1, { ...confirmation, nativeTaskId: 'replacement-task' })).error.code, 'CONFLICT');
    const confirmed = await receipt(1, confirmation);
    assert.equal(confirmed.status, 'scheduled');
    assert.equal(confirmed.dueAt, dueAt);
    assert.equal((await call('claim_scheduled_continuation', { continuationId })).outcome, 'not_due');
    const reuse = await prepare({ ...request, expectedRevision: reserved.goal.revision });
    assert.equal(reuse.watchdogAction, 'reuse');
    assert.equal(reuse.handoffReady, true);
    assert.equal(reuse.continuation.nativeTaskId, nativeTaskId);
    assert.equal(reuse.continuation.dueAt, dueAt);

    const ending = await call('cancel_scheduled_continuation', { continuationId, expectedVersion: 2 });
    assert.equal(ending.cancellation.nativeTaskId, nativeTaskId);
    const cancelled = await receipt(3, { outcome: 'cancelled', nativeCancellationReceipt: {
      provider: 'chatgpt_scheduled_task', operation: 'delete', state: 'deleted', nativeTaskId,
      observedAt: new Date().toISOString(),
    } });
    assert.equal(cancelled.status, 'cancelled');
    observeTools('prepare_scheduled_continuation', 'claim_scheduled_continuation', 'record_scheduled_continuation_receipt', 'cancel_scheduled_continuation');
    console.log('Native hourly task preparation is opt-in and idempotent, with exact creation and cleanup receipts.');
  });
}

function rpc(method, params, notification = false) {
  return {
    jsonrpc: '2.0',
    ...(notification ? {} : { id: ++requestId }),
    method,
    ...(params === undefined ? {} : { params }),
  };
}

async function openStdio(child) {
  const reader = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  async function send(method, params, notification = false) {
    const request = rpc(method, params, notification);
    child.stdin.write(`${JSON.stringify(request)}\n`);
    if (notification) return;
    for (;;) {
      const line = await reader.next();
      assert.equal(line.done, false, 'server exited before returning a response');
      const message = JSON.parse(line.value);
      if (message.id === request.id) return unwrap(message);
    }
  }

  const greeting = await send('initialize', { protocolVersion: legacy, capabilities: {}, clientInfo });
  assert.equal(greeting.protocolVersion, legacy);
  await send('notifications/initialized', undefined, true);
  return send;
}

async function verifyStdio(child, imported, extra) {
  const send = await openStdio(child);
  await verifyTools(send);
  if (extra) await extra(send);
  if (imported) {
    const workspace = await send('tools/call', { name: 'workspace_list', arguments: {} });
    assert.equal(workspace.structuredContent.value[0].id, imported.workspaceId);
    const goal = await send('tools/call', { name: 'get_goal', arguments: { goalId: imported.goalId } });
    assert.equal(goal.structuredContent.objective, 'Preserve the old goal');
    assert.equal(goal.structuredContent.status, 'active');
  }
}

async function verifyContainedJob(send, profile, workspace, workspaceId) {
  const { DatabaseSync } = await import('node:sqlite');
  const database = new DatabaseSync(join(profile, 'lnwjud.sqlite'));
  try {
    database.prepare('INSERT OR REPLACE INTO settings (key, value) VALUES (?, ?)').run(
      'engineering_harness_settings_v1',
      JSON.stringify({ schemaVersion: 1, enabled: true, profile: 'senior', applyTo: 'all_workspaces', autoProjectAssessment: true }),
    );
  } finally {
    database.close();
  }
  const call = async (name, args) => (await send('tools/call', { name, arguments: args })).structuredContent;
  const goal = await call('engineering_start_task', {
    goalKey: 'contained-test-fixture',
    workspaceId,
    objective: 'Refactor database migration and verify restart persistence',
  });
  assert.equal(goal.acquired, true);
  const access = {
    goalId: goal.goalId,
    expectedRevision: goal.revision,
    expectedUserIntentRevision: goal.userIntentRevision,
  };
  const jobId = randomUUID();
  function job(action, expectedRevision = access.expectedRevision, id = jobId, expectedUserIntentRevision = access.expectedUserIntentRevision) {
    const child = spawnSync(binary, ['--data-path', profile, '--workspace', workspace, '--engineering-job'], {
      input: JSON.stringify({ client: 'stdio', access: { ...access, expectedRevision, expectedUserIntentRevision }, jobId: id, action }),
      windowsHide: true, encoding: 'utf8', timeout: 25000,
    });
    assert.equal(child.status, 0, child.stderr);
    return JSON.parse(child.stdout);
  }
  try {
    const run = {
      type: 'run', gateId: 'restart_persistence', executable: process.execPath,
      arguments: ['-e', "const fs=require('node:fs'); if (!fs.readFileSync('fixture.txt').equals(fs.readFileSync('build/artifact.txt'))) process.exit(3); process.stdout.write('verified');"],
      timeoutMs: 10000,
    };
    let result = job(run);
    if (result.state === 'running') {
      const blocked = await call('finish_goal', { ...access, status: 'blocked', summary: 'Fixture active' });
      assert.equal(blocked.error.code, 'CONFLICT');
    }
    const deadline = Date.now() + 20000;
    while (['running', 'unknown'].includes(result.state) && Date.now() < deadline) {
      await new Promise((resolve) => globalThis.setTimeout(resolve, 150));
      result = job({ type: 'inspect' });
    }
    assert.equal(result.state, 'completed', JSON.stringify(result));
    assert.equal(result.exitCode, 0);
    const length = Buffer.alloc(8);
    length.writeBigUInt64LE(8n);
    assert.equal(result.outputDigest, createHash('sha256').update(length).update('verified').digest('hex'));
    assert.deepEqual(job(run), result, 'Retrying an existing job ID must observe the original result');
    const recorded = job({ type: 'record' });
    assert.equal(recorded.evidence.jobId, jobId);
    assert.equal(recorded.evidence.source, 'host_observed');
    assert.equal(recorded.evidence.outputDigest, result.outputDigest);
    assert.deepEqual(job({ type: 'record' }, recorded.revision), recorded);
    const status = await call('engineering_get_status', { goalId: goal.goalId });
    assert.equal(status.goalId, goal.goalId);
    const reviewer = 'lnwjud fixture reviewer';
    const review = spawnSync(binary, ['--data-path', profile, '--workspace', workspace, '--engineering-review'], {
      input: JSON.stringify({
        client: 'stdio', access: { ...access, expectedRevision: recorded.revision }, reviewId: randomUUID(),
        gateId: 'docs_impact', reviewer, note: 'Reviewed the fixture documentation and its local regression scope.',
      }),
      windowsHide: true, encoding: 'utf8', timeout: 10000,
    });
    assert.equal(review.status, 0, review.stderr);
    const verifiedReview = JSON.parse(review.stdout);
    assert.equal(verifiedReview.evidence.source, 'local_review');
    assert.equal(verifiedReview.evidence.reviewer, reviewer);
    const revised = await call('revise_goal_intent', {
      ...access, expectedRevision: verifiedReview.revision, steering: 'Verify restart persistence again.',
      staleEngineeringGateIds: ['restart_persistence'],
    });
    assert.equal(revised.userIntentRevision, access.expectedUserIntentRevision + 1);
    const staleGate = revised.engineering.gates.find((gate) => gate.id === 'restart_persistence');
    assert.equal(staleGate.status, 'stale');
    assert.equal(revised.engineering.gates.find((gate) => gate.id === 'docs_impact').status, 'passed');
    console.log('Verified the Windows containment service, immutable job retry, local review, and selective intent revision.');
    // This bounded job must outlive the one-shot submission and STDIO adapter.
    // Observe its terminal database state only after that adapter disconnects.
    const timeoutId = randomUUID();
    const timed = job({ type: 'run', gateId: 'restart_persistence', executable: process.execPath,
      arguments: ['-e', 'setTimeout(() => {}, 30000)'], timeoutMs: 5000,
    }, revised.revision, timeoutId, revised.userIntentRevision);
    assert.equal(timed.state, 'running', JSON.stringify(timed));
    return timeoutId;
  } catch (error) {
    try {
      job({ type: 'cancel' });
    } catch {
      console.error('The isolated Windows proof fixture could not cancel its check.');
    }
    throw error;
  }
}

async function verifyDisconnectedJob(profile, jobId) {
  const { DatabaseSync } = await import('node:sqlite');
  const database = new DatabaseSync(join(profile, 'lnwjud.sqlite'), { readOnly: true, timeout: 3000 });
  try {
    const read = database.prepare('SELECT state, exit_code AS exitCode, output_digest AS outputDigest FROM native_engineering_jobs WHERE id = ?');
    const deadline = Date.now() + 45000;
    let row;
    do {
      row = read.get(jobId);
      assert.ok(row, 'The disconnected native job disappeared');
      if (['completed', 'failed', 'not_started'].includes(row.state)) break;
      await new Promise(resolve => globalThis.setTimeout(resolve, 200));
    } while (Date.now() < deadline);
    assert.equal(row.state, 'failed', 'No automatic authenticated terminal reconciliation: ' + JSON.stringify(row));
    assert.equal(row.exitCode, 1);
    assert.equal(row.outputDigest, null);
    console.log('Verified an owned Windows timeout is reconciled after STDIO disconnect, without inspection, another writer, or cancellation.');
  } finally {
    database.close();
  }
}

async function verifyLegacyProfile(workspacePath) {
  const { SqliteDatabase, SqliteSettingsRepository, SqliteWorkspaceRepository } = await import('@lnwjud/storage');
  const { WorkspaceService } = await import('@lnwjud/workspace');
  const oldDatabase = join(folder, 'legacy.sqlite');
  const old = new SqliteDatabase(oldDatabase);
  const goalId = '5457c298-b44c-49e1-a2fc-1b09a6e11188';
  const manual = join(folder, 'user-selected', process.platform === 'win32' ? 'tunnel-client.exe' : 'tunnel-client');
  let workspaceId;
  try {
    const result = await new WorkspaceService(new SqliteWorkspaceRepository(old)).add('Legacy workspace', workspacePath);
    assert.equal(result.ok, true);
    workspaceId = result.value.id;
    new SqliteSettingsRepository(old).set('tunnel_client_path', manual);
    old.connection.prepare(`
      INSERT INTO goals (id, workspace_id, goal_key, owner_client_id, objective, plan_json,
        status, revision, current_phase, next_action, blockers_json, active_task_ids_json, created_at, updated_at)
      VALUES (?, ?, 'old-goal', 'cli-mcp-stdio', 'Preserve the old goal', '{
        "steps": [{"id":"old","title":"Resume the old work","status":"pending"}]
      }', 'active', 0, 'Legacy', 'Resume work', '[]', '[]',
      '2026-11-01T00:00:00.000Z', '2026-11-01T00:00:00.000Z')`
    ).run(goalId, workspaceId);
  } finally {
    old.close();
  }

  const originalBytes = await readFile(oldDatabase);
  const destination = join(folder, 'migrated');
  const result = await promisify(execFile)(binary, [
    '--stage-legacy-database', oldDatabase, '--data-path', destination,
  ], { windowsHide: true, signal: requestTimeout() });
  assert.deepEqual(JSON.parse(result.stdout), { workspaceCount: 1, settingCount: 1 });
  assert.deepEqual(await readFile(oldDatabase), originalBytes);

  const { DatabaseSync } = await import('node:sqlite');
  const staged = new DatabaseSync(join(destination, 'lnwjud.sqlite'), { readOnly: true });
  try {
    assert.equal(staged.prepare("SELECT value FROM settings WHERE key = 'tunnel_client_path'").get().value, manual);
  } finally {
    staged.close();
  }
  await withHost(
    ['--workspace', workspacePath, '--data-path', destination, '--mcp-stdio'],
    (child) => verifyStdio(child, { workspaceId, goalId }),
  );
  process.stdout.write('Legacy application schema import preserved workspace identity, manual path, and durable goal.\n');
}

async function verifyHttp(child, token) {
  const endpoint = await readEndpoint(child);
  const contentType = { 'content-type': 'application/json', accept: 'application/json, text/event-stream' };
  const init = { protocolVersion: legacy, capabilities: {}, clientInfo };
  const refused = await globalThis.fetch(endpoint, {
    method: 'POST',
    headers: contentType,
    body: JSON.stringify(rpc('initialize', init)),
    signal: requestTimeout(),
  });
  assert.equal(refused.status, 401);
  await refused.text();

  const headers = { ...contentType, authorization: `Bearer ${token}` };
  async function post(method, params, headers, notification = false) {
    const response = await globalThis.fetch(endpoint, {
      method: 'POST',
      headers,
      body: JSON.stringify(rpc(method, params, notification)),
      signal: requestTimeout(),
    });
    const body = await response.text();
    assert.ok(response.ok, `${method} HTTP ${response.status}: ${body}`);
    const isEventStream = response.headers.get('content-type')?.startsWith('text/event-stream');
    return [body && parseResponse(body, isEventStream), response.headers];
  }

  const [legacyBody, legacyHeaders] = await post('initialize', init, headers);
  assert.equal(unwrap(legacyBody).protocolVersion, legacy);
  const session = legacyHeaders.get('mcp-session-id');
  assert.ok(session, 'the legacy transport should establish a session');
  const sessionHeaders = { ...headers, 'mcp-session-id': session, 'mcp-protocol-version': legacy };
  await post('notifications/initialized', undefined, sessionHeaders, true);
  await verifyTools(async (method, params) => unwrap((await post(method, params, sessionHeaders))[0]));

  const meta = {
    'io.modelcontextprotocol/protocolVersion': modern,
    'io.modelcontextprotocol/clientInfo': clientInfo,
    'io.modelcontextprotocol/clientCapabilities': {},
  };
  await verifyTools(async (method, params) => {
    const [body, responseHeaders] = await post(method, { ...params, _meta: meta }, {
      ...headers,
      'mcp-protocol-version': modern,
      'mcp-method': method,
      ...(method === 'tools/call' ? { 'mcp-name': params.name } : {}),
    });
    assert.equal(responseHeaders.get('mcp-session-id'), null);
    return unwrap(body);
  });
}

function parseResponse(body, isEventStream) {
  if (!isEventStream) return JSON.parse(body);
  for (const event of body.split(/\r?\n\r?\n/)) {
    const data = event.split(/\r?\n/).filter((line) => line.startsWith('data:')).map((line) => line.slice(5)).join('\n').trim();
    if (!data) continue;
    const message = JSON.parse(data);
    if (message.id !== undefined) return message;
  }
  assert.fail(`Expected a JSON-RPC response in the event stream: ${body}`);
}

async function readEndpoint(child) {
  const lines = createInterface({ input: child.stderr });
  for await (const line of lines) {
    const match = line.match(/lnwjud MCP listening at (http:\/\/127\.0\.0\.1:\d+\/mcp)$/);
    if (match) return match[1];
  }
  assert.fail('HTTP host closed before announcing its local endpoint');
}

async function verifyTools(request) {
  const listing = await request('tools/list', {});
  assert.ok(listing.tools.some((tool) => tool.name === 'read_file'));
  assert.ok(listing.tools.some((tool) => tool.name === 'read_files'));
  assert.equal(listing.tools.find(tool => tool.name==='read_many_files').inputSchema.properties.files.maxItems,500);
  const workspaces = await request('tools/call', { name: 'workspace_list', arguments: {} });
  assert.equal(workspaces.isError, false, JSON.stringify(workspaces));
  assert.ok(workspaces.structuredContent, JSON.stringify(workspaces));
  const [workspace] = workspaces.structuredContent.value;
  assert.deepEqual(JSON.parse(workspaces.content[0].text), [workspace]);
  assert.ok(workspace.id);

  const read = await request('tools/call', {
    name: 'read_file',
    arguments: { path: 'fixture.txt', workspaceId: workspace.id, startLine: 1, endLine: 1 },
  });
  assert.equal(read.structuredContent.content, 'ข้อความทดสอบ\r\n');
  assert.equal(read.structuredContent.endLine, 1);
  assert.equal(read.structuredContent.mimeType, 'text/plain');

  const outside = await request('tools/call', {
    name: 'read_file',
    arguments: { path: '../outside.txt', workspaceId: workspace.id },
  });
  assert.equal(outside.isError, true);
  assert.equal(outside.structuredContent.error.code, 'PATH_OUTSIDE_WORKSPACE');

  const search = (name, args) => request('tools/call', {
    name, arguments: { workspaceId: workspace.id, ...args },
  });
  const found = await search('search_files', { glob: '*.txt', maxResults: 1 });
  assert.deepEqual(found.structuredContent, { paths: ['fixture.txt'], truncated: false });
  const expanded = await search('search_files', { glob: '*.txt', includeIgnored: true, maxResults: 2 });
  assert.deepEqual(expanded.structuredContent, { paths: ['build/artifact.txt', 'fixture.txt'], truncated: true });
  const exact = await search('search_text', { query: '^ข้อความ', path: 'fixture.txt' });
  assert.deepEqual(exact.structuredContent, { matches: [], truncated: false });
  const pattern = await search('search_text', { query: '^ข้อความ', regex: true, maxResults: 1 });
  assert.deepEqual(pattern.structuredContent, {
    matches: [{ path: 'fixture.txt', line: 1, text: 'ข้อความทดสอบ' }], truncated: false,
  });
  const denied = await search('search_text', { query: 'outside', path: '../outside.txt' });
  assert.equal(denied.structuredContent.error.code, 'PATH_OUTSIDE_WORKSPACE');
  const tree = await search('workspace_tree', { path: 'build', maxDepth: 1, maxEntries: 1 });
  assert.deepEqual(tree.structuredContent, { entries: [{ path: 'artifact.txt', type: 'file' }], truncated: false });
  const status = await search('git_status', {});
  assert.deepEqual(status.structuredContent.entries.find((entry) => entry.path === 'tracked.md'), {
    path: 'tracked.md', kind: 'modified', indexStatus: ' ', worktreeStatus: 'M',
  });
  const diff = await search('git_diff', { path: 'tracked.md' });
  assert.match(diff.structuredContent.patch, /-original\r?\n\+updated content/);
  const clipped = await search('git_diff', { path: 'tracked.md', maxBytes: 12 });
  assert.equal(clipped.structuredContent.truncated, true);
  assert.equal(clipped.structuredContent.patch.length, 12);
  const log = await search('git_log', { maxCommits: 1 });
  assert.equal(log.structuredContent.entries[0].subject, 'Native contract fixture');
  const prepared = await search('engineering_prepare_task', { objective: 'Refactor database migration, do not push' });
  assert.equal(prepared.structuredContent.policy.enabled, false);
  assert.equal(prepared.structuredContent.workflow.riskTier, 'high');
  assert.equal(prepared.structuredContent.workflow.deliveryScope, 'local');
  assert.deepEqual(prepared.structuredContent.assessment.instructions, []);

  const files = [{ path: 'fixture.txt', endLine: 1 }, { path: 'missing.txt' }];
  const compatibility = await request('tools/call', {
    name: 'read_many_files',
    arguments: { workspaceId: workspace.id, files },
  });
  assert.equal(compatibility.isError, false);
  assert.equal(compatibility.structuredContent.files[0].result.content, 'ข้อความทดสอบ\r\n');
  assert.equal(compatibility.structuredContent.files[1].error.code, 'FILE_NOT_FOUND');
  assert.equal(compatibility.structuredContent.completeness, 'partial');
  assert.equal(compatibility.structuredContent.totalFiles, 2);
  assert.equal(compatibility.structuredContent.failedFiles, 1);
  observeTools('read_many_files');
  assert.equal(compatibility.structuredContent.observations[0].state, 'complete');
  const strict = await request('tools/call', {
    name: 'read_files',
    arguments: { workspaceId: workspace.id, files },
  });
  assert.equal(strict.isError, true);
  const complete = await request('tools/call', {
    name: 'read_files',
    arguments: { workspaceId: workspace.id, files: [{path:'fixture.txt',endLine:1},{path:'tracked.md'}] },
  });
  assert.equal(complete.isError, false);
  assert.equal(complete.structuredContent.files.length, 2);
  assert.equal(complete.structuredContent.files[0].content, 'ข้อความทดสอบ\r\n');
  assert.match(complete.structuredContent.files[1].content, /updated content/);

  const observe = (name, arguments_ = {}) =>
    request('tools/call', { name, arguments: arguments_ }).then((result) => {
      assert.equal(result.isError, false, JSON.stringify(result));
      return result.structuredContent;
    });
  for (const tool of listing.tools) {
    assert.doesNotMatch(tool.name, /writer_lease/);
    assert.doesNotMatch(JSON.stringify(tool.inputSchema), /"(?:writerLease|writer_lease|leaseToken|leaseId)"/i, tool.name);
  }
  for (const operation of ['acquire','renew','status','release']) {
    const name = 'workspace_writer_lease_' + operation;
    assert.equal((await observe('dry_run', {tool:name,input:{workspaceId:workspace.id}})).decision, 'deny');
    const missing = await request('tools/call', {name, arguments:{workspaceId:workspace.id}});
    assert.equal(missing.isError, true, name);
  }
  const available = await observe('tool_search', { query: 'read_file', topK: 3, reranker: 'local' });
  assert.equal(available.rankedCandidates[0].name, 'read_file');
  assert.equal(available.rankedCandidates[0].permissionMetadata.authorization, 'not_granted_by_ranking');
  assert.equal(available.reranker.deterministicFallbackApplied, true);
  assert.ok(available.matches.every((match) => listing.tools.some((tool) => tool.name === match.name)));
  const contract = await observe('tool_describe', { name: 'read_file' });
  assert.deepEqual(contract.inputSchema, listing.tools.find((tool) => tool.name === 'read_file').inputSchema);
  assert.match(contract.schemaDiagnostic.inputSchemaSha256, /^[a-f0-9]{64}$/);
  const permission = await observe('permission_check', { tool: 'read_file', input: { path: 'fixture.txt' } });
  assert.equal(permission.decision, 'allow');
  assert.equal(permission.sideEffectsStarted, false);
  const preview = await observe('dry_run', { tool: 'read_file', input: { path: 'fixture.txt' } });
  assert.equal(preview.validInput, true);
  assert.equal(preview.decision, 'allow');
  assert.equal(preview.sideEffectsStarted, false);
  const invalid = await observe('dry_run', { tool: 'read_file', input: {} });
  assert.equal(invalid.validInput, false);
  assert.equal(invalid.decision, 'deny');
  observeTools('dry_run');
  // Exercise the actual decoder for each available desktop action without
  // taking screenshots, synthesizing input or changing the focused window.
  for (const [name, args] of Object.entries({
    accessibility: { action: 'find_element' },
    input_event: { operation: 'status', expected_window_id: '0' },
    vision: { action: 'capture_region', region: { x: 0, y: 0, width: -1, height: 1 } },
    window: { operation: 'get_active', timeout_seconds: -1 },
    computer_use: { action: 'inspect', max_items: 0 },
    vision_annotated_capture: { max_marks: 0 },
    ui_target_action: { action: 'read_value' },
    capture_screenshot: { window_id: '0' },
    screen_record: { window_id: '0', frames: 2, interval_ms: 500, output_path: 'rejected.png' },
    capture_ui_state: { window_id: '0' },
    visual_context: { window_id: '0' },
    layout_metadata: { window_id: '0' },
    form_context: { window_id: '0' },
    debug_ui: { window_id: '0' },
  })) {
    if (!listing.tools.some(tool => tool.name === name)) continue;
    const check = await observe('dry_run', { tool: name, input: args });
    assert.equal(check.validInput, false, name);
    assert.equal(check.decision, 'deny', name);
    const refused = await search(name, args);
    assert.equal(refused.isError, true, name);
    assert.equal(refused.structuredContent.error.code, 'INVALID_INPUT', name);
    observeTools(name);
  }
  const failedRead = await observe('live_logs_query', {
    workspaceId: workspace.id, toolName: 'read_file', phase: 'completed',
    resultCode: 'PATH_OUTSIDE_WORKSPACE', limit: 10,
  });
  assert.ok(failedRead.events.length > 0, 'live logs preserve the actual read failure code');
  assert.ok(failedRead.events.every(event => event.resultCode === 'PATH_OUTSIDE_WORKSPACE'
    && typeof event.sessionId === 'string' && event.sessionId.length > 0));
  const page = await observe('read_file_page', { workspaceId: workspace.id, path: 'fixture.txt', pageSize: 1 });
  assert.equal(page.content, 'ข้อความทดสอบ\r\n');
  assert.equal(typeof page.continuationToken, 'string');
  const next = await observe('read_file_page_continue', { continuationToken: page.continuationToken });
  assert.match(next.content, /^second line/);

  await verifyGoal(request, workspace.id);
  observeTools('workspace_list', 'read_file', 'search_files', 'search_text', 'workspace_tree',
    'git_status', 'git_diff', 'git_log', 'engineering_prepare_task', 'read_files',
    'tool_search', 'tool_describe', 'permission_check', 'permission_profile', 'live_logs_query',
    'read_file_page', 'read_file_page_continue');
}

async function verifyFileOperations(call, desktopRequest, workspaceId, workspace, operationId) {
  const read = async (name, args = {}) => {
    const value = await call(name, {workspaceId, ...args});
    assert.ok(!value.error, JSON.stringify(value.error));
    observeTools(name);
    return value;
  };
  const approve = async (name, args) => {
    const pending = await call(name, {workspaceId, ...args});
    assert.equal(pending.error?.code, 'APPROVAL_REQUIRED', JSON.stringify(pending));
    const approvalId = pending.error.approvalId;
    await desktopRequest('decideApproval', {approvalId, allow: true});
    if (name === 'apply_patch') {
      const changed = await call(name, {workspaceId, files: [{path:'copy.md',content:'changed'}], approvalId});
      assert.equal(changed.error.code, 'PERMISSION_DENIED');
      await assert.rejects(readFile(join(workspace,'copy.md')), {code:'ENOENT'});
    }
    return read(name, {...args, approvalId});
  };
  assert.equal((await read('write_file_status', {operationId})).resultCode, 'SUCCESS');
  assert.equal((await read('workspace_path_preflight', {path:'approved.md'})).kind, 'file');
  const patched = await approve('apply_patch', {files: [
    {path:'patch-a.md',content:'ตัวอย่าง'}, {path:'patch-b.md',content:'test'}
  ]});
  assert.equal(patched.files.length, 2);
  await approve('copy_file', {sourcePath:'patch-a.md',destinationPath:'copy.md'});
  await approve('move_file', {sourcePath:'copy.md',destinationPath:'moved.md'});
  await assert.rejects(readFile(join(workspace,'copy.md')), {code:'ENOENT'});
  assert.equal(await readFile(join(workspace,'moved.md'),'utf8'), 'ตัวอย่าง');
  const {recoveryId} = await approve('delete_file', {path:'moved.md',userConfirmed:true});
  await assert.rejects(readFile(join(workspace,'moved.md')), {code:'ENOENT'});
  assert.ok((await read('list_recovery_items')).items.some(item=>item.recoveryId===recoveryId));
  assert.equal((await read('recovery_status')).items.find(item=>item.recoveryId===recoveryId).status,'restorable');
  await approve('restore_deleted_file', {recoveryId,userConfirmed:true});
  assert.equal(await readFile(join(workspace,'moved.md'),'utf8'), 'ตัวอย่าง');
  const refused = await call('restore_deleted_file',{workspaceId,recoveryId,userConfirmed:true});
  assert.equal(refused.error.code,'CONFLICT');
  for (const path of ['../outside.txt','.env','.git/config']) {
    assert.ok((await call('delete_file',{workspaceId,path,userConfirmed:true})).error);
  }
}

async function verifyGoal(request, workspaceId) {
  const call = (name, args) => request('tools/call', { name, arguments: args });
  const read = async (name, args) => {
    const result = await call(name, args);
    assert.equal(result.isError, false, JSON.stringify(result));
    return result.structuredContent;
  };
  const goalKey = `fixture-${randomBytes(8).toString('hex')}`;
  const draft = {
    workspaceId,
    goalKey,
    objective: 'Verify persistence over this transport',
    plan: { steps: [{ id: 'probe', title: 'Check the protocol' }] },
    acceptanceCriteria: [{ id: 'verified', title: 'Evidence captured' }],
    scheduledContinuation: 'off',
  };
  const goal = await read('run_goal', draft);
  assert.equal(goal.acquired, true);
  assert.equal(goal.revision, 0);
  const resumed = await read('run_goal', { workspaceId, goalKey });
  assert.equal(resumed.goalId, goal.goalId);
  assert.equal(resumed.revision, goal.revision);
  assert.equal('leaseToken' in resumed, false);
  const access = { goalId: goal.goalId, expectedRevision: goal.revision };
  const checkpoint = {
    ...access,
    currentPhase: 'Verification',
    summary: 'Read scoped data through the native host',
    nextAction: 'Review acceptance',
    blockers: [],
    stepUpdates: [{ stepId: 'probe', status: 'completed' }],
    evidence: [{ kind: 'note', value: 'Native MCP fixture read passed' }],
    resumeContext: { changedFiles: ['fixture.txt'] },
  };
  const updated = await read('checkpoint_goal', checkpoint);
  assert.equal(updated.revision, 1);
  assert.equal(updated.completedSteps[0].id, 'probe');
  assert.deepEqual(updated.lastCheckpoint.resumeContext.changedFiles, ['fixture.txt']);
  assert.equal((await call('checkpoint_goal', checkpoint)).isError, true);
  assert.equal((await call('finish_goal', { ...access, expectedRevision: 1, status: 'completed', summary: 'Done' })).isError, true);

  const accepted = await read('update_goal_acceptance', {
    ...access,
    expectedRevision: 1,
    updates: [{ criterionId: 'verified', status: 'completed' }],
  });
  assert.equal(accepted.revision, 2);
  const finished = await read('finish_goal', { ...access, expectedRevision: 2, status: 'completed', summary: 'Done' });
  const persisted = await read('get_goal', { goalId: goal.goalId });
  assert.equal(finished.status, 'completed');
  assert.equal(persisted.revision, 3);
  assert.equal(persisted.terminalSummary, 'Done');
  observeTools('run_goal', 'checkpoint_goal', 'finish_goal', 'update_goal_acceptance', 'get_goal');
}

function unwrap(response) {
  assert.equal(response.error, undefined, JSON.stringify(response.error));
  return response.result;
}
