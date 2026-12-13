import assert from 'node:assert/strict';
import process from 'node:process';
import {readFile, unlink} from 'node:fs/promises';
import {join} from 'node:path';
import {DatabaseSync} from 'node:sqlite';
import {setTimeout as delay} from 'node:timers/promises';

// Invoked only inside verify-native-read-contract's disposable, harness-enabled profile.
// No external schedulers, network requests or messaging providers are involved.
export async function verifyPlanning({call, send, reject, workspaceId}) {
  const check = async (name, args, validate) => {
    const value = await call(name, args, validate);
    assert.ok(value, 'Planning fixture failed for ' + name);
    return value;
  };
  const access = g => ({
    goalId: g.goalId,
    expectedRevision: g.revision,
    expectedUserIntentRevision: g.userIntentRevision,
  });
  const start = (goalKey, objective) => check('run_goal',
    {goalKey, objective, scheduledContinuation: 'off'}, v => {
      assert.ok(v.goalId);
      assert.equal(v.status, 'active');
    });
  const next = previous => v => assert.equal(v.revision, previous.revision + 1);

  await check('workflow_templates', {}, v => assert.ok(v.value.some(t => t.id === 'project-check')));
  const draft = await check('workflow_prepare', {templateId: 'project-check', inputs: {projectPath: '.', focus: 'general'}}, v => {
    assert.equal(v.workspaceId, workspaceId);
    assert.equal(v.readiness, 'ready');
    assert.match(v.digest, /^[0-9a-f]{64}$/);
  });
  const workflow = {draft, idempotencyKey: 'planning-audit'};
  await reject('workflow_start', {...workflow, draft: {...draft, objective: 'Modified'}}, 'CONFLICT');
  const started = await check('workflow_start', workflow, v => {
    assert.equal(v.goal.workflow.digest, draft.digest);
    assert.equal(v.goal.plan.steps.length, draft.steps.length);
    assert.equal(v.replayed, false);
  });
  await check('workflow_start', workflow, v => {
    assert.equal(v.goalId, started.goalId);
    assert.equal(v.replayed, true);
  });

  const initial = await start('planning-manual', 'Isolated planning audit');
  const ref = {goalId: initial.goalId};
  const steps = [{id: 'probe', title: 'Check the isolated project', status: 'in_progress'}];
  const change = {...access(initial), steps, summary: 'Begin the probe', iterationPolicy: {maxIterations: 2}};
  const planned = await check('update_goal_plan', change, next(initial));
  await reject('update_goal_plan', change, 'CONFLICT');
  await check('get_goal_plan', ref, v => {
    assert.deepEqual(v.plan.steps, steps);
    assert.equal(v.iterationPolicy.maxIterations, 2);
  });
  const iteration = await check('advance_goal_iteration', {
    ...access(planned), evidenceAdded: true, nextAction: 'Review the result',
  }, v => assert.equal(v.iterationPolicy.currentIteration, 1));
  const resumeContext = {marker: 'planning handoff', next: 'Read results'};
  const marked = await check('checkpoint_goal', {
    ...access(iteration), currentPhase: 'Checking', summary: 'Fixture marker',
    nextAction: 'Review the result', resumeContext,
  }, next(iteration));
  await check('context_pressure', ref, v => {
    assert.ok(v.goalBytes > v.resumeBytes);
    assert.ok(v.resumeBytes > 0);
  });
  const publish = {...access(marked), decisions: ['Keep this isolated'], validation: [{kind: 'note', value: 'Fixture only'}]};
  const linked = await check('create_context_capsule', publish, v => {
    assert.equal(v.goal.currentContextCapsuleId, v.capsule.id);
    assert.deepEqual(v.goal.lastCheckpoint.resumeContext, resumeContext);
    next(marked)(v.goal);
  });
  await reject('create_context_capsule', publish, 'CONFLICT');
  await check('get_context_capsule', {capsuleId: linked.capsule.id}, v => {
    assert.equal(v.goalId, initial.goalId);
    assert.deepEqual(v.payload.decisions, publish.decisions);
  });
  await check('list_context_capsules', ref, v => {
    assert.deepEqual(v.capsules.map(c => c.id), [linked.capsule.id]);
  });
  const receipt = {...ref, receiptId: 'local-receipt', state: 'reserved',
    basedOnUserIntentRevision: linked.goal.userIntentRevision, channel: 'offline-fixture'};
  await check('record_delivery_receipt', receipt, v => assert.equal(v.state, 'reserved'));
  await reject('record_delivery_receipt', {...receipt, state: 'completed'}, 'CONFLICT');
  await check('record_delivery_receipt', {...receipt, state: 'cancelled'}, v => assert.equal(v.state, 'cancelled'));
  await check('list_delivery_receipts', ref, v => {
    assert.equal(v.receipts.length, 1);
    assert.equal(v.receipts[0].state, 'cancelled');
  });

  const summary = 'Isolated planning audit';
  const point = await check('session_checkpoint', {summary, resumeContext}, v => {
    assert.ok(v.id);
    assert.match(v.inputDigest, /^[0-9a-f]{64}$/);
  });
  await check('session_history', {limit: 1}, v => assert.equal(v.checkpoints[0].id, point.id));
  await check('session_resume', {checkpointId: point.id}, v => assert.deepEqual(v.checkpoints[0].resumeContext, resumeContext));
  await check('session_context', {}, v => assert.equal(v.checkpoints[0].sessionId, point.sessionId));
  await check('session_handoff', ref, v => {
    assert.deepEqual(v.goals[0].lastCheckpoint.resumeContext, resumeContext);
    assert.deepEqual(v.checkpoints[0].resumeContext, resumeContext);
  });
  await check('handoff_context', {query: summary}, v => {
    assert.ok(v.goals.some(g => g.goalId === initial.goalId));
    assert.ok(v.checkpoints.some(c => c.id === point.id));
  });
  await check('call_history', {toolName: 'session_checkpoint'}, v => {
    assert.ok(v.items.some(row => row.toolName === 'session_checkpoint' && row.resultCode === 'SUCCESS'));
  });
  await check('telemetry_dashboard', {}, v => {
    assert.ok(v.successes > 0);
    assert.equal(v.calls, v.successes + v.failures);
  });
  await check('context_economy_stats', {}, v => {
    assert.ok(v.payloadBytes > v.summaryBytes);
    assert.equal(v.potentialBytesAvoided, v.payloadBytes - v.summaryBytes);
  });
  await check('resource_snapshot', ref, v => {
    assert.equal(v.sampledGoals, 1);
    assert.deepEqual(v.resources, []);
  });

  const blocked = await check('finish_goal', {
    ...access(linked.goal), status: 'blocked', summary: 'Await fixture review',
  }, v => assert.equal(v.status, 'blocked'));
  const recover = {...access(blocked), reason: 'Resume the fixture', userConfirmed: true};
  await reject('recover_blocked_goal', {...recover, userConfirmed: false}, 'PERMISSION_DENIED');
  const active = await check('recover_blocked_goal', recover, v => {
    assert.equal(v.status, 'active');
    assert.deepEqual(v.lastCheckpoint.resumeContext, resumeContext);
  });
  await check('cancel_goal', {...access(active), summary: 'End isolated test'}, v => assert.equal(v.status, 'cancelled'));
  await check('goal_result', ref, v => {
    assert.equal(v.status, 'cancelled');
    assert.equal(v.progress.terminalSummary, 'End isolated test');
  });
  const review = {goalIds: [started.goalId], reason: 'abandoned', summary: 'Fixture cleanup', apply: false};
  const preview = await check('reconcile_goals', review, v => {
    assert.equal(v.applied, false);
    assert.equal(v.goals[0].canCancel, true);
  });
  await check('reconcile_goals', {...review, apply: true, userConfirmed: true,
    expectedRevisions: preview.expectedRevisions}, v => assert.equal(v.goals[0].status, 'cancelled'));

  const engineering = await check('engineering_start_task', {
    goalKey: 'planning-engineering', objective: 'Review the isolated fixture code', scheduledContinuation: 'off',
  }, v => assert.equal(v.engineering.nativePolicyVersion, 1));
  const checkpoint = await check('checkpoint_goal_engineering', {
    ...access(engineering), currentPhase: 'Fixture review', summary: 'Observed prerequisites',
    nextAction: 'Inspect isolated files', resumeContext,
  }, v => {
    assert.deepEqual(v.lastCheckpoint.resumeContext, resumeContext);
    assert.ok(Array.isArray(v.readiness.unresolvedGateIds));
  });
  await check('cancel_goal', {...access(checkpoint), summary: 'End fixture review'}, v => assert.equal(v.status, 'cancelled'));

  const task = await check('task_create', {executable: process.execPath, arguments: ['--version']}, v => {
    assert.equal(v.scope, 'connection');
    assert.ok(v.taskId);
  });
  const taskRef = {taskId: task.taskId};
  await check('task_list', {}, v => assert.ok(v.tasks.some(t => t.taskId === task.taskId)));
  await check('task_status', taskRef, v => assert.equal(v.taskId, task.taskId));
  const deadline = Date.now() + 8_000;
  for (;;) {
    const reply = await send('tools/call', {name: 'task_result', arguments: {workspaceId, ...taskRef}});
    assert.equal(reply.isError, false, JSON.stringify(reply.structuredContent));
    const result = reply.structuredContent;
    if (result.terminal && result.output.lines.some(line => line.includes(process.version))) break;
    assert.ok(Date.now() < deadline, 'Missing managed node version output ' + JSON.stringify(result));
    await delay(30);
  }
  await check('task_result', taskRef, v => {
    assert.equal(v.state, 'exited');
    assert.equal(v.exitCode, 0);
    assert.ok(v.output.lines.some(line => line.includes(process.version)));
  });
  await reject('task_cancel', {...taskRef, userConfirmed: true}, 'NOT_FOUND');
  const running = await check('task_create', {
    executable: process.execPath, arguments: ['-e', 'setTimeout(() => {}, 30000)'],
  }, v => assert.equal(v.state, 'running'));
  const runningRef = {taskId: running.taskId};
  await reject('task_cancel', {...runningRef, userConfirmed: false}, 'PERMISSION_DENIED');
  await check('task_cancel', {...runningRef, userConfirmed: true}, v => assert.equal(v.stopped, true));
  await check('task_result', runningRef, v => {
    assert.equal(v.state, 'stopped');
    assert.equal(v.exitCode, null);
  });
}

export async function verifyDatabase({call, reject, workspace}) {
  const target = 'native-planning-probe.sqlite';
  const path = join(workspace, target);
  const fixture = new DatabaseSync(path);
  try {
    fixture.exec(`
      PRAGMA journal_mode = DELETE;
      CREATE TABLE inventory(id INTEGER PRIMARY KEY, name TEXT, category TEXT, api_key TEXT);
      INSERT INTO inventory VALUES(1,'แมว','pet','private'),(2,'หมา','pet','private'),(3,'bird',NULL,'private');
      CREATE VIEW report AS SELECT * FROM inventory;
      CREATE TABLE sessions(id TEXT);
    `);
  } finally {
    fixture.close();
  }
  try {
    const before = await readFile(path);
    const inspected = await call('db_inspect', {target}, v => {
      assert.equal(v.readOnly, true);
      assert.deepEqual(v.tables.map(t => t.name), ['inventory']);
      assert.deepEqual(v.tables[0].columns.map(c => c.name), ['id', 'name', 'category']);
      assert.match(v.snapshotSha256, /^[a-f0-9]{64}$/);
    });
    assert.ok(inspected, 'Database metadata probe failed');
    const base = {target, table: 'inventory', columns: ['id', 'name'], snapshotSha256: inspected.snapshotSha256};
    const first = await call('db_query', {...base, filters: {category: 'pet'}, limit: 1}, v => {
      assert.deepEqual(v.result, [{id: 1, name: 'แมว'}]);
      assert.equal(v.nextOffset, 1);
      assert.equal(v.truncated, true);
    });
    assert.ok(first, 'Database typed-filter probe failed');
    await call('db_query', {...base, filters: {category: 'pet'}, offset: first.nextOffset}, v => {
      assert.deepEqual(v.result, [{id: 2, name: 'หมา'}]);
      assert.equal(v.truncated, false);
    });
    await call('db_query', {...base, filters: {category: null}}, v => assert.deepEqual(v.result, [{id: 3, name: 'bird'}]));
    await reject('db_query', {...base, sql: 'SELECT 1'}, 'INVALID_INPUT');
    await reject('db_query', {...base, table: 'report'}, 'INVALID_INPUT');
    await reject('db_query', {...base, columns: ['api_key']}, 'INVALID_INPUT');
    await reject('db_query', {...base, snapshotSha256: '0'.repeat(64)}, 'CONFLICT');
    await reject('db_inspect', {target: '.env/private.sqlite'}, 'SECRET_ACCESS_DENIED');
    assert.deepEqual(await readFile(path), before, 'The inspected SQLite file changed');
  } finally {
    await unlink(path);
  }
}
