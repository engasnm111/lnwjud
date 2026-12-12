import assert from 'node:assert/strict';

// The parent harness supplies a disposable project and profile. Advancing a
// run invokes one local read and never registers a scheduler or shell command.
export async function verifyAutomation({call, reject, workspaceId}) {
  const check = async (name, args, validate) => {
    const value = await call(name, args, validate);
    assert.ok(value, 'Automation fixture failed for ' + name);
    return value;
  };
  const goal = await check('run_goal', {
    goalKey: 'audit-read-automation',
    objective: 'Verify a disposable workspace read plan',
    scheduledContinuation: 'off',
  }, v => assert.equal(v.status, 'active'));
  const goalId = goal.goalId;
  const args = run => ({goalId, runId: run.runId, expectedRevision: run.revision});
  const step = {id: 'inspect', tool: 'workspace_info', input: {}, expect: {pointer: '/id', equals: workspaceId}};
  const plan = {name: 'Inspect project', steps: [step, {id: 'index', tool: 'workspace_index_status', input: {}}]};
  await reject('automation_create', {goalId, plan: {...plan, steps: [{...step, tool: 'shell'}]}}, 'INVALID_INPUT');
  await reject('automation_create', {goalId, plan: {...plan, steps: [step, step]}}, 'INVALID_INPUT');
  await reject('automation_create', {goalId, plan: {...plan, steps: [{...step, input: {workspaceId: 'outside'}}]}}, 'PERMISSION_DENIED');

  const run = await check('automation_create', {goalId, plan}, v => {
    assert.equal(v.workspaceId, workspaceId);
    assert.equal(v.status, 'active');
    assert.equal(v.nextStepId, 'inspect');
    assert.equal(v.completedSteps, 0);
    assert.equal(v.revision, 0);
  });
  await reject('automation_finalize', args(run), 'CONFLICT');
  const paused = await check('automation_control', {...args(run), action: 'pause'}, v => {
    assert.equal(v.status, 'paused');
    assert.equal(v.revision, 1);
  });
  await reject('automation_run', args(paused), 'CONFLICT');
  const resumed = await check('automation_control', {...args(paused), action: 'resume'}, v => assert.equal(v.status, 'active'));
  await reject('automation_run', args(run), 'CONFLICT');
  const inspected = await check('automation_run', args(resumed), v => {
    assert.equal(v.result.id, workspaceId);
    assert.equal(v.observation.verified, true);
    assert.match(v.observation.sha256, /^[0-9a-f]{64}$/);
    assert.equal(v.nextStepId, 'index');
    assert.equal(v.completedSteps, 1);
  });
  const advanced = await check('automation_run', args(inspected), v => {
    assert.equal(v.completedSteps, 2);
    assert.equal(v.status, 'completing');
    assert.equal(v.observation.tool, 'workspace_index_status');
  });
  const finalized = await check('automation_finalize', args(advanced), v => {
    assert.equal(v.status, 'completed');
    assert.equal(v.nextStepId, null);
  });
  await check('automation_status', {runId: run.runId}, v => {
    assert.equal(v.status, 'completed');
    assert.equal(v.revision, finalized.revision);
  });
  const page = await check('automation_events', {runId: run.runId, limit: 3}, v => {
    assert.deepEqual(v.events.map(e => e.kind), ['created', 'paused', 'resumed']);
    assert.equal(v.hasMore, true);
    assert.equal(v.nextSequence, 3);
  });
  await check('automation_events', {runId: run.runId, afterSequence: page.nextSequence}, v => {
    assert.deepEqual(v.events.map(e => e.kind), [
      'step_started', 'step_completed', 'step_started', 'step_completed', 'finalized',
    ]);
    assert.equal(v.hasMore, false);
    assert.equal(v.events[1].payload.sha256, inspected.observation.sha256);
    assert.equal('result' in v.events[1].payload, false);
  });

  const mismatch = {...step, expect: {pointer: '/id', equals: 'another-project'}};
  const second = await check('automation_create', {goalId, plan: {...plan, steps: [mismatch]}},
    v => assert.notEqual(v.runId, run.runId));
  const failed = await check('automation_run', args(second), v => {
    assert.equal(v.status, 'blocked');
    assert.equal(v.observation.verified, false);
    assert.equal(v.completedSteps, 0);
  });
  await reject('automation_control', {...args(failed), action: 'cancel'}, 'PERMISSION_DENIED');
  const stopped = await check('automation_control', {...args(failed), action: 'cancel', userConfirmed: true},
    v => assert.equal(v.status, 'cancelled'));
  await reject('automation_run', args(stopped), 'CONFLICT');
  await check('finish_goal', {goalId, expectedRevision: goal.revision, status: 'completed',
    summary: 'Verified independent read-plan transitions in a disposable profile'}, v => assert.equal(v.status, 'completed'));
}
