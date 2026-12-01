import assert from 'node:assert/strict';
import { Buffer } from 'node:buffer';
import { execFileSync, spawn } from 'node:child_process';
import console from 'node:console';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { mkdir, mkdtemp, readFile, realpath, rm, unlink, writeFile } from 'node:fs/promises';
import { dirname, join, posix, resolve } from 'node:path';
import process from 'node:process';
import { createInterface } from 'node:readline';
import { DatabaseSync } from 'node:sqlite';
import { clearTimeout, setTimeout } from 'node:timers';
import { URL, fileURLToPath, pathToFileURL } from 'node:url';
import ts from 'typescript';
import { makeLegacyWatcherFixture, verifyNativeWatcher } from './verify-native-watcher.mjs';

const root = fileURLToPath(new URL('..', import.meta.url));
const exe = process.platform === 'win32' ? '.exe' : '';
const binary = resolve(root, process.argv[2] ?? `native/runtime/target/debug/lnwjud-runtime${exe}`);
const versions = process.argv.slice(3);
const tags = versions.length ? versions : [
  'v5.0.0', 'v5.9.0', 'v5.9.7',
];
const goalId = 'existing-scheduled-goal';
const continuationId = 'existing-hourly-continuation';
const taskId = 'fixture-hourly-task-in-current-chat';
const engineeringGoalId = 'existing-engineering-goal';
const engineeringObjective = 'Update the local API documentation';
const previousEngineering = {
  schemaVersion: 1, primaryTaskKind: 'docs', riskTier: 'high', deliveryScope: 'local',
  scopedPath: 'docs', policyDigest: 'v5-engineering-policy',
  gates: [{ id: 'integration', title: 'Integration validation', reason: 'Prior policy requires a check',
    applicability: 'required', status: 'passed', basedOnUserIntentRevision: 3,
    evidence: { source: 'host_observed', observedAt: '2026-01-01T00:00:00.000Z',
      workspaceId: 'recorded-workspace', command: 'fixture test', runId: 'previous-validation' } }],
};
const previousResume = { nextCommand: 'verify the original documentation scope', artifacts: ['proof.txt'] };

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  const cache = join(root, 'apps', 'desktop', 'dist', 'native-build');
  await mkdir(cache, { recursive: true });
  const fixtureRoot = await mkdtemp(join(await realpath(cache), 'legacy-profiles-'));
  try {
    for (const tag of tags) await verifyTag(tag, fixtureRoot);
  } finally {
    assert.equal(dirname(await realpath(fixtureRoot)), await realpath(cache));
    await rm(fixtureRoot, { recursive: true, force: true });
  }
}

export async function openTaggedLegacyProfile(tag, profile, compiled) {
  assert.match(tag, /^v\d+\.\d+\.\d+$/);
  await mkdir(compiled, { recursive: true });
  await writeFile(join(compiled, 'package.json'), '{"type":"module"}');
  const entry = 'packages/storage/src/database.ts';
  await transpileStorage(tag, entry, compiled, new Set());
  const { SqliteDatabase } = await import(pathToFileURL(join(compiled, jsPath(entry))).href);
  return new SqliteDatabase(join(profile, 'lnwjud.sqlite'));
}

async function verifyTag(tag, fixtureRoot) {
  const profile = join(fixtureRoot, tag);
  const project = join(profile, 'projects', 'งานตัวอย่าง');
  await mkdir(project, { recursive: true });
  const path = await realpath(project);
  const manualPath = join(profile, 'manual tool path', `tunnel-client${exe}`);
  const watcher = tag === 'v5.9.7' && process.env.LNWJUD_VERIFY_NATIVE_WATCHER === '1'
    ? await makeLegacyWatcherFixture(profile, root) : null;
  const source = join(profile, 'lnwjud.sqlite');
  const cleanup = tag === 'v5.9.7' && process.env.LNWJUD_VERIFY_NATIVE_LEGACY_CLEANUP === '1';
  const original = await openTaggedLegacyProfile(tag, profile, join(profile, 'migration-source'));
  try {
    original.connection.prepare(`INSERT INTO workspaces
      (id, display_name, root_path, real_root_path, created_at) VALUES (?, ?, ?, ?, ?)`)
      .run('recorded-workspace', 'งานตัวอย่าง', path, path, '2026-01-01T00:00:00.000Z');
    original.connection.prepare('INSERT INTO settings (key, value) VALUES (?, ?)')
      .run('tunnel_client_path', manualPath);
    if (watcher !== null) {
      const privateProject = join(profile, 'projects', 'inactive project');
      await mkdir(privateProject);
      original.connection.prepare(`INSERT INTO workspaces
        (id, display_name, root_path, real_root_path, created_at)
        VALUES ('inactive-workspace', 'Inactive workspace', ?, ?, '2026-01-01T00:00:00.000Z')`)
        .run(privateProject, await realpath(privateProject));
      const insert = original.connection.prepare('INSERT INTO settings (key, value) VALUES (?, ?)');
      insert.run('active_workspace_ids', JSON.stringify(['recorded-workspace']));
      insert.run(watcher.tokenSetting, watcher.envelope);
      insert.run(watcher.instanceSetting, watcher.instanceId);
    }
    original.connection.prepare(`INSERT INTO audit_events
      (id, timestamp, actor_id, actor_name, workspace_id, action, result_code, duration_ms, metadata_json)
      VALUES ('event-before-upgrade', '2026-01-01T00:00:00.000Z', 'user', 'User',
      'recorded-workspace', 'fixture', 'ok', 1, '{}')`).run();
    if (cleanup) {
      await mkdir(join(path, 'docs'));
      insertLegacyContinuation(original.connection);
      insertLegacyEngineering(original.connection);
    }
  } finally {
    original.close();
  }

  const recoveryRelative = join('recovery-trash', 'recorded-workspace', 'fixture-recovery');
  const recoveryDir = join(profile, recoveryRelative);
  const recoveryBytes = Buffer.from([0x50, 0x4b, 0x03, 0x04, 0, 0xff]);
  await mkdir(join(recoveryDir, 'payload', 'nested'), { recursive: true });
  const recoveryMetadata = JSON.stringify({
    version: 2, kind: 'deleted', recoveryId: 'fixture-recovery',
    workspaceId: 'recorded-workspace', relativePath: 'restored-folder',
    deletedAt: '2026-01-01T00:00:00.000Z', isDirectory: true,
  });
  await writeFile(join(recoveryDir, 'metadata.json'), recoveryMetadata);
  await writeFile(join(recoveryDir, 'payload', 'nested', 'report.docx'), recoveryBytes);

  const originalBytes = await readFile(source);
  const fixtureKey = Buffer.from('lnwjud-secret:synthetic-checkpoint-key');
  const keyFilename = 'checkpoint-master.key';
  await writeFile(join(profile, keyFilename), fixtureKey, { mode: 0o600 });
  const candidates = execute('--discover-legacy-profiles',
    '--legacy-profile-path', profile, '--legacy-profile-path', profile,
    '--legacy-profile-path', join(profile, 'missing'));
  assert.equal(candidates.length, 1);
  assert.equal(candidates[0].recognized, true);
  assert.match(candidates[0].latestMigration, /^\d{3}_/);

  const staging = join(profile, 'upgrade-stages');
  const initialize = () => execute('--initialize-desktop-profile', '--native-profile-root', staging,
    '--legacy-profile-source', profile);
  const active = initialize();
  assert.deepEqual(initialize(), active, `${tag}: first-launch retry picked another profile`);
  const receipt = JSON.parse(await readFile(active.upgradeReceipt, 'utf8'));
  assert.equal(active.dataPath, receipt.preparedDataPath);
  assert.deepEqual(receipt.summary, watcher === null
    ? { workspaceCount: 1, settingCount: cleanup ? 2 : 1 }
    : { workspaceCount: 2, settingCount: cleanup ? 5 : 4 });
  assert.equal(receipt.checkpointKeyCopied, true);
  assert.equal(dirname(dirname(receipt.preparedDataPath)), await realpath(staging));
  assert.deepEqual(await readFile(join(receipt.preparedDataPath, keyFilename)), fixtureKey);
  assert.deepEqual(await readFile(join(dirname(receipt.backupDatabase), keyFilename)), fixtureKey);
  assert.equal(receipt.backupSha256, createHash('sha256').update(await readFile(receipt.backupDatabase)).digest('hex'));
  assert.deepEqual(JSON.parse(await readFile(join(dirname(receipt.preparedDataPath), 'prepared.json'), 'utf8')), receipt);
  assert.deepEqual(await readFile(join(profile, keyFilename)), fixtureKey);
  assert.deepEqual(await readFile(source), originalBytes, `${tag}: source database bytes changed`);
  for (const root of [profile, receipt.preparedDataPath, dirname(receipt.backupDatabase)]) {
    assert.equal(await readFile(join(root, recoveryRelative, 'metadata.json'), 'utf8'), recoveryMetadata);
    assert.deepEqual(await readFile(join(root, recoveryRelative, 'payload', 'nested', 'report.docx')), recoveryBytes);
  }

  const before = new DatabaseSync(source, { readOnly: true });
  const backup = new DatabaseSync(receipt.backupDatabase, { readOnly: true });
  const after = new DatabaseSync(join(receipt.preparedDataPath, 'lnwjud.sqlite'), { readOnly: true });
  try {
    for (const query of [
      'SELECT id, display_name, root_path, real_root_path, created_at FROM workspaces',
      'SELECT * FROM settings ORDER BY key',
      'SELECT * FROM audit_events ORDER BY id',
      'SELECT * FROM schema_migrations ORDER BY id',
    ]) {
      const rows = before.prepare(query).all();
      assert.deepEqual(backup.prepare(query).all(), rows, `${tag} backup: ${query}`);
      const actual = after.prepare(query).all();
      if (watcher !== null && query.startsWith('SELECT * FROM settings')) {
        assert.deepEqual(actual.filter(({ key }) => key !== watcher.tokenSetting),
          rows.filter(({ key }) => key !== watcher.tokenSetting), `${tag}: non-Watcher settings changed`);
        assert.match(actual.find(({ key }) => key === watcher.tokenSetting)?.value ?? '', /^lnwjud-dpapi:v1:/);
        assert.ok(receipt.migratedSecrets.includes('watcher_access_token'));
      } else {
        assert.deepEqual(actual, rows, `${tag} import: ${query}`);
      }
    }
    const objects = after.prepare('SELECT name FROM sqlite_schema ORDER BY name').all();
    const copied = new Set(objects.map(({ name }) => name));
    for (const { name } of before.prepare('SELECT name FROM sqlite_schema ORDER BY name').all()) {
      assert.ok(copied.has(name), `${tag}: missing SQLite object ${name}`);
    }
  } finally {
    after.close();
    backup.close();
    before.close();
  }
  if (cleanup) {
    await verifyLegacyCleanup(active.dataPath, path, profile);
    assert.deepEqual(await readFile(source), originalBytes, 'Cleanup changed the original profile database');
  }
  if (watcher !== null) {
    const backupLocalState = join(dirname(receipt.backupDatabase), 'Local State');
    assert.deepEqual(await readFile(backupLocalState), await readFile(join(profile, 'Local State')));
    await verifyNativeWatcher(binary, active.dataPath, path, watcher, { exercise: true });
    // Earlier native candidates preserved the original credential without unsealing it.
    const earlier = new DatabaseSync(join(active.dataPath, 'lnwjud.sqlite'));
    try {
      earlier.prepare('UPDATE settings SET value = ? WHERE key = ?').run(watcher.envelope, watcher.tokenSetting);
      earlier.prepare("DELETE FROM settings WHERE key = 'native_watcher_enabled'").run();
    } finally {
      earlier.close();
    }
    await unlink(backupLocalState);
    await verifyNativeWatcher(binary, active.dataPath, path, watcher);
    const repaired = new DatabaseSync(join(active.dataPath, 'lnwjud.sqlite'), { readOnly: true });
    try {
      assert.match(repaired.prepare('SELECT value FROM settings WHERE key = ?').get(watcher.tokenSetting).value,
        /^lnwjud-dpapi:v1:/);
    } finally {
      repaired.close();
    }
    assert.deepEqual(await readFile(source), originalBytes, 'Watcher startup changed the original profile database');
    console.log('Watcher v0.2.9 paired through a v5.9.7 migration and an earlier native profile, with authenticated snapshots and live events.');
  }
  console.log(`${tag}: first-launch profile activated, SHA-256 backup verified, original schema and data preserved`);
}

function insertLegacyContinuation(database) {
  const created = '2026-01-01T00:00:00.000Z';
  const firstHour = new Date(Date.now() - 120_000).toISOString();
  database.prepare(`INSERT INTO goals (
    id, workspace_id, goal_key, owner_client_id, objective, plan_json, status, revision,
    current_phase, next_action, blockers_json, active_task_ids_json, created_at, updated_at
  ) VALUES (?, 'recorded-workspace', 'existing-schedule', 'cli-mcp-stdio', 'Preserve an older scheduled goal',
    '{"steps":[]}', 'active', 0, 'productive', 'continue', '[]', '[]', ?, ?)`).run(goalId, created, created);
  database.prepare(`INSERT INTO goal_scheduled_continuations (
    id, goal_id, source_session_id, generation, source_goal_revision, status, occurrence, interval_minutes,
    destination, execution_preference, confirmed_runs_on, due_at, native_task_id, request_fingerprint,
    version, created_at, updated_at
  ) VALUES (?, ?, 'old-connector', 1, 0, 'scheduled', 'interval', 60,
    'current_chat', 'cloud', 'unverified', ?, ?, 'fixture-schedule', 0, ?, ?)`)
    .run(continuationId, goalId, firstHour, taskId, created, created);
}

function insertLegacyEngineering(database) {
  const created = '2026-01-01T00:00:00.000Z';
  const oldLeaseToken = createHash('sha256').update('legacy-worker-fixture').digest('hex');
  const plan = { steps: [{ id: 'original-inspect', title: 'Inspect the old documentation',
    status: 'completed', summary: 'Read the source and documentation' }] };
  const acceptance = [{ id: 'original-acceptance', title: 'Preserve the settings text', status: 'completed' }];
  database.prepare(`INSERT INTO settings (key, value) VALUES ('engineering_harness_settings_v1', ?)`)
    .run(JSON.stringify({ schemaVersion: 1, enabled: true, profile: 'standard',
      applyTo: 'all_workspaces', autoProjectAssessment: true }));
  database.prepare(`INSERT INTO goals (
    id, workspace_id, goal_key, owner_client_id, objective, plan_json, status, revision,
    current_phase, next_action, blockers_json, active_task_ids_json, acceptance_criteria_json,
    created_at, updated_at, engineering_metadata_json, user_intent_revision,
    lease_owner_client_id, lease_owner_session_id, lease_token_hash, lease_generation, lease_expires_at
  ) VALUES (?, 'recorded-workspace', 'existing-engineering', 'cli-mcp-stdio', ?, ?, 'active', 4,
    'validation', 'Continue the previous verification', '[]', '[]', ?, ?, ?, ?, 3,
    'cli-mcp-stdio', 'legacy-worker', ?, 7, ?)`).run(engineeringGoalId, engineeringObjective,
      JSON.stringify(plan), JSON.stringify(acceptance), created, created, JSON.stringify(previousEngineering),
      oldLeaseToken, new Date(Date.now() + 10 * 60_000).toISOString());
  database.prepare(`INSERT INTO goal_checkpoints (
    id, goal_id, revision, current_phase, summary, step_updates_json, next_action, blockers_json,
    evidence_json, active_task_ids_json, resume_context_json, created_at
  ) VALUES ('v5-engineering-checkpoint', ?, 4, 'validation', 'Previous Engineering verification',
    '[]', 'Continue the previous verification', '[]', ?, '[]', ?, ?)`)
    .run(engineeringGoalId, JSON.stringify([{ kind: 'note', value: 'Original validation note' }]),
      JSON.stringify(previousResume), created);
}

async function verifyLegacyCleanup(dataPath, workspace, legacyProfile) {
  const child = spawn(binary, ['--mcp-stdio', '--data-path', dataPath, '--workspace', workspace],
    { windowsHide: true, stdio: ['pipe', 'pipe', 'inherit'] });
  const exited = once(child, 'exit');
  const lines = createInterface({ input: child.stdout });
  const reader = lines[Symbol.asyncIterator]();
  const timer = setTimeout(() => child.kill(), 20_000);
  let sequence = 0;
  async function send(method, params) {
    const id = ++sequence;
    child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`);
    for (;;) {
      const line = await reader.next();
      assert.equal(line.done, false, `MCP exited before handling ${method}`);
      const message = JSON.parse(line.value);
      if (message.id !== id) continue;
      assert.equal(message.error, undefined, JSON.stringify(message.error));
      return message.result;
    }
  }
  const call = async (name, args) => (await send('tools/call', { name, arguments: args })).structuredContent;
  try {
    const greeting = await send('initialize', { protocolVersion: '2025-11-25', capabilities: {},
      clientInfo: { name: 'lnwjud-legacy-cleanup-fixture', version: '1.0.0' } });
    assert.equal(greeting.protocolVersion, '2025-11-25');
    child.stdin.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n');
    const original = await call('get_scheduled_continuation', { continuationId });
    assert.equal(original.nativeTaskId, taskId);
    assert.equal(original.status, 'scheduled');
    const exerciseClaim = process.env.LNWJUD_VERIFY_NATIVE_LEGACY_CLAIM === '1';
    if (exerciseClaim) await verifyRecurringClaim(call, dataPath, legacyProfile, original.dueAt);
    const cancel = (expectedVersion) => call('cancel_scheduled_continuation', { goalId, latest: true, expectedVersion });
    assert.equal((await cancel(10)).error.code, 'CONFLICT');
    const pending = await cancel(0);
    assert.equal(pending.outcome, 'cleanup_required');
    assert.equal(pending.cancellation.expectedContinuationVersion, 1);
    assert.equal(pending.cancellation.nativeTaskId, taskId);
    assert.deepEqual(await cancel(1), pending);
    if (exerciseClaim) {
      const cleanup = await call('claim_scheduled_continuation', { continuationId });
      assert.equal(cleanup.outcome, 'terminal_cleanup_required');
      assert.equal(cleanup.leaseToken, undefined);
      assert.equal(cleanup.cancellation.nativeTaskId, taskId);
    }

    const lease = await call('run_goal', { goalKey: 'existing-schedule' });
    assert.equal(lease.acquired, true);
    const complete = () => call('finish_goal', { goalId, status: 'completed', leaseToken: lease.leaseToken,
      expectedRevision: lease.revision, summary: 'Fixture complete', evidence: [] });
    const beforeReceipt = await complete();
    assert.equal(beforeReceipt.error.code, 'CONFLICT');
    assert.match(beforeReceipt.error.message, /non-runnable/);

    const record = (receipt) => call('record_scheduled_continuation_receipt', {
      continuationId, expectedVersion: 1, outcome: 'cancelled', ...receipt,
    });
    const proof = { provider: 'chatgpt_scheduled_task', operation: 'disable', state: 'disabled',
      nativeTaskId: taskId, observedAt: new Date().toISOString() };
    assert.equal((await record({})).error.code, 'INVALID_INPUT');
    assert.equal((await record({ nativeCancellationReceipt: { ...proof, nativeTaskId: 'another-task' } })).error.code, 'CONFLICT');
    const receipt = await record({ nativeCancellationReceipt: proof });
    assert.equal(receipt.status, 'cancelled');
    assert.equal(receipt.nativeTaskId, taskId);
    assert.equal(receipt.version, 2);
    assert.equal((await call('get_goal', { goalId })).status, 'active');
    assert.equal((await complete()).status, 'completed');
    await verifyLegacyEngineering(call, dataPath);
    child.stdin.end();
    assert.deepEqual(await exited, [0, null]);
    console.log('Imported hourly schedule enforced native cleanup proof and retained the independent goal.');
  } finally {
    clearTimeout(timer);
    lines.close();
    if (child.exitCode === null && child.signalCode === null) {
      child.kill();
      await exited.catch(() => {});
    }
  }
}

async function verifyLegacyEngineering(call, dataPath) {
  const goalId = engineeringGoalId;
  const request = { workspaceId: 'recorded-workspace', goalKey: 'existing-engineering',
    objective: engineeringObjective };
  const start = (options) => call('engineering_start_task', { ...request, ...options });
  const before = await call('get_goal', { goalId });
  const status = await call('engineering_get_status', { goalId });
  assert.equal(status.requiresLegacyAdoption, true);
  assert.equal(status.deliveryBoundary, 'policy_adoption_required');
  assert.equal(status.revision, 4);
  assert.equal((await start({})).error.code, 'CONFLICT');
  assert.match((await start({ adoptLegacyRevision: 3 })).error.message, /revision changed/);
  assert.match((await start({ adoptLegacyRevision: 4 })).error.message, /previous lease/);
  assert.equal((await start({ adoptLegacyRevision: 4, scopedPath: 'unrelated' })).error.code, 'PERMISSION_DENIED');
  const fixture = new DatabaseSync(join(dataPath, 'lnwjud.sqlite'));
  try {
    fixture.function('lnwjud_goal_contract_schema', { deterministic: true }, () => 3);
    fixture.prepare("UPDATE goals SET lease_expires_at = '2026-01-01T00:00:00.000Z' WHERE id = ?").run(goalId);
  } finally {
    fixture.close();
  }
  const adopted = await start({ adoptLegacyRevision: 4 });
  assert.equal(adopted.goalId, goalId);
  assert.equal(adopted.acquired, true);
  assert.equal(adopted.revision, 5);
  assert.equal(adopted.leaseGeneration, 8);
  assert.equal(adopted.userIntentRevision, 3);
  assert.deepEqual(adopted.plan, before.plan);
  assert.deepEqual(adopted.acceptanceCriteria, before.acceptanceCriteria);
  assert.equal(adopted.engineering.nativePolicyVersion, 1);
  assert.equal(adopted.engineering.riskTier, 'high');
  assert.equal(adopted.engineering.scopedPath, 'docs');
  const integration = adopted.engineering.gates.find(({ id }) => id === 'integration');
  assert.equal(integration.applicability, 'required');
  assert.equal(integration.status, 'pending');
  assert.equal(integration.evidence, undefined);
  assert.equal(integration.basedOnUserIntentRevision, 3);
  assert.equal((await start({ adoptLegacyRevision: 4 })).error.code, 'CONFLICT');
  assert.equal((await start({})).acquired, false);
  const current = await call('get_goal', { goalId });
  assert.deepEqual(current.lastCheckpoint.resumeContext, previousResume);
  assert.equal(current.lastCheckpoint.revision, 5);
  assert.equal(current.lastCheckpoint.currentPhase, before.lastCheckpoint.currentPhase);
  assert.equal((await call('engineering_get_status', { goalId })).requiresLegacyAdoption, false);
  const archived = new DatabaseSync(join(dataPath, 'lnwjud.sqlite'), { readOnly: true });
  try {
    const row = archived.prepare('SELECT source_revision, metadata_json FROM legacy_engineering_history WHERE goal_id = ?').get(goalId);
    assert.equal(row.source_revision, 4);
    assert.deepEqual(JSON.parse(row.metadata_json), previousEngineering);
    assert.equal(archived.prepare('SELECT count(*) AS count FROM goal_checkpoints WHERE goal_id = ?').get(goalId).count, 2);
  } finally {
    archived.close();
  }
  console.log('Imported Engineering workflow retained its scope, lease guard, checks, plan, and historical evidence.');
}

async function verifyRecurringClaim(call, dataPath, legacyProfile, originalDueAt) {
  const claim = (extra = {}) => call('claim_scheduled_continuation', {
    continuationId, goalId, workspaceId: 'recorded-workspace', leaseSeconds: 600, ...extra,
  });
  const checkpoint = (lease, revision, releaseLease) => call('checkpoint_goal', {
    goalId, leaseToken: lease.leaseToken, expectedRevision: revision,
    currentPhase: 'Continue imported goal', summary: 'Recorded migration fixture', nextAction: 'Use the same hourly task',
    blockers: [], evidence: [], stepUpdates: [], releaseLease,
  });
  assert.equal((await claim({ goalId: 'different-goal' })).error.code, 'CONFLICT');
  assert.equal((await claim({ workspaceId: 'different-workspace' })).error.code, 'CONFLICT');
  const writerPath = join(legacyProfile, 'workspace-writer-leases.sqlite');
  const writer = new DatabaseSync(writerPath);
  try {
    writer.exec(`CREATE TABLE workspace_writer_leases (
      workspace_id TEXT PRIMARY KEY, generation INTEGER NOT NULL, lease_id TEXT, token_hash TEXT,
      owner_client_id TEXT, owner_session_id TEXT, expires_at INTEGER NOT NULL DEFAULT 0,
      last_activity_at INTEGER NOT NULL DEFAULT 0
    ); CREATE TABLE workspace_writer_calls (
      call_id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, generation INTEGER NOT NULL, pid INTEGER NOT NULL
    );`);
    writer.prepare(`INSERT INTO workspace_writer_leases (workspace_id, generation, lease_id, expires_at)
      VALUES ('recorded-workspace', 3, 'old-writer', ?)`)
      .run(Date.now() + 60_000);
    const before = await readFile(writerPath);
    assert.equal((await claim()).outcome, 'worker_busy_noop');
    assert.deepEqual(await readFile(writerPath), before, 'Claim wrote to the original writer database');
    writer.prepare('UPDATE workspace_writer_leases SET lease_id = NULL, expires_at = 0').run();
  } finally {
    writer.close();
  }
  const first = await claim();
  assert.equal(first.outcome, 'recurring_acquired');
  assert.equal(first.acquisition, 'normal');
  assert.equal(first.continuation.nativeTaskId, taskId);
  assert.equal(first.continuation.dueAt, originalDueAt);
  assert.equal((await claim()).outcome, 'worker_busy_noop');

  const database = new DatabaseSync(join(dataPath, 'lnwjud.sqlite'));
  database.function('lnwjud_goal_contract_schema', { deterministic: true }, () => 3);
  const observed = new Date().toISOString();
  try {
    database.prepare('UPDATE goals SET lease_heartbeat_at = ? WHERE id = ?')
      .run(new Date(Date.now() - 90_000).toISOString(), goalId);
    database.prepare(`INSERT INTO goal_fenced_mutation_calls
      (call_id, goal_id, lease_generation, started_at, heartbeat_at, expires_at)
      VALUES ('unresolved-fixture-writer', ?, ?, ?, ?, ?)`)
      .run(goalId, first.leaseGeneration, observed, observed, new Date(Date.now() + 30_000).toISOString());
    assert.equal((await claim()).outcome, 'worker_busy_noop');
    database.prepare("UPDATE goal_fenced_mutation_calls SET completed_at = ? WHERE call_id = 'unresolved-fixture-writer'")
      .run(observed);
  } finally {
    database.close();
  }

  const recovered = await claim();
  assert.equal(recovered.outcome, 'recurring_acquired');
  assert.equal(recovered.acquisition, 'orphan_recovered');
  assert.equal(recovered.runKey, first.runKey);
  assert.equal(recovered.leaseGeneration, first.leaseGeneration + 1);
  assert.equal((await checkpoint(first, recovered.goal.revision, false)).error.code, 'CONFLICT');
  const handoff = await checkpoint(recovered, recovered.goal.revision, true);
  assert.equal(handoff.currentPhase, 'Continue imported goal');
  const resumed = await claim();
  assert.equal(resumed.outcome, 'recurring_acquired');
  assert.equal(resumed.runKey, first.runKey);
  assert.equal(resumed.continuation.nativeTaskId, taskId);
  assert.equal(resumed.continuation.dueAt, originalDueAt);
  assert.equal((await checkpoint(resumed, resumed.goal.revision, true)).status, 'active');
  console.log('Imported hourly schedule resumed, refused an unresolved writer, and recovered within the same interval without replacing its native task.');
}

function execute(...args) {
  return JSON.parse(execFileSync(binary, args, { encoding: 'utf8', timeout: 45_000, windowsHide: true }));
}

async function transpileStorage(tag, sourcePath, output, written) {
  if (written.has(sourcePath)) return;
  assert.ok(sourcePath.startsWith('packages/storage/src/'), `${tag}: unexpected import ${sourcePath}`);
  written.add(sourcePath);
  const source = execFileSync('git', ['show', `${tag}:${sourcePath}`], {
    cwd: root, encoding: 'utf8', windowsHide: true,
  });
  const { outputText } = ts.transpileModule(source, {
    fileName: sourcePath,
    compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2024 },
  });
  const dest = join(output, jsPath(sourcePath));
  await mkdir(dirname(dest), { recursive: true });
  await writeFile(dest, outputText);
  for (const match of outputText.matchAll(/\bfrom ['"](\.{1,2}\/[^'"]+\.js)['"]/g)) {
    const dependency = posix.join(posix.dirname(sourcePath), match[1]).replace(/\.js$/, '.ts');
    await transpileStorage(tag, dependency, output, written);
  }
}

function jsPath(path) {
  return path.replace(/\.ts$/, '.js');
}
