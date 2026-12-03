import { mkdtemp, rm } from 'node:fs/promises';
import { createHash } from 'node:crypto';
import { DatabaseSync } from 'node:sqlite';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { SqliteDatabase } from './database.js';
import { SqliteGoalRepository } from './goal-repository.js';
import { GOAL_CONTINUATION_MIGRATION_SQL } from './migrations/goal-continuation-migration.js';
import { SCHEDULED_CONTINUATION_MIGRATION_SQL } from './migrations/scheduled-continuation-migration.js';

const temporaryRoots: string[] = [];

afterEach(async () => {
  await Promise.all(temporaryRoots.splice(0).map((root) => rm(root, { recursive: true, force: true })));
});

async function openDatabase(): Promise<SqliteDatabase> {
  const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-scheduled-continuation-'));
  temporaryRoots.push(root);
  const database = new SqliteDatabase(path.join(root, 'state.sqlite'));
  database.connection.prepare(`
    INSERT INTO workspaces (id, display_name, root_path, real_root_path, created_at)
    VALUES (?, ?, ?, ?, ?)
  `).run('workspace-1', 'Fixture', root, root, '2026-08-27T00:00:00.000Z');
  database.connection.prepare(`
    INSERT INTO goals (
      id, workspace_id, goal_key, owner_client_id, objective, plan_json, status, revision,
      current_phase, next_action, blockers_json, active_task_ids_json,
      created_at, updated_at, terminal_summary, terminal_evidence_json, terminal_at
    ) VALUES (?, ?, ?, ?, ?, ?, 'active', 0, 'created', ?, '[]', '[]', ?, ?, NULL, NULL, NULL)
  `).run(
    'goal-1',
    'workspace-1',
    'scheduled-continuation-fixture',
    'chatgpt-web-client',
    'Exercise the scheduled continuation migration.',
    JSON.stringify({ steps: [] }),
    'Continue safely.',
    '2026-08-27T00:00:00.000Z',
    '2026-08-27T00:00:00.000Z',
  );
  return database;
}

function insertContinuation(
  database: SqliteDatabase,
  input: { id: string; generation: number; sourceRevision: number; status: string; fingerprint: string },
): void {
  database.connection.prepare(`
    INSERT INTO goal_scheduled_continuations (
      id, goal_id, source_session_id, generation, source_goal_revision, status, occurrence, destination,
      execution_preference, confirmed_runs_on, due_at, native_task_id, request_fingerprint,
      version, last_detail, created_at, updated_at, claimed_at, terminal_at
    ) VALUES (?, 'goal-1', 'session-a', ?, ?, ?, 'once', 'current_chat', 'cloud', NULL, ?, NULL, ?, 0, NULL, ?, ?, NULL, NULL)
  `).run(
    input.id,
    input.generation,
    input.sourceRevision,
    input.status,
    `2026-08-27T00:0${input.generation}:00.000Z`,
    input.fingerprint,
    '2026-08-27T00:00:00.000Z',
    '2026-08-27T00:00:00.000Z',
  );
}

async function openGoal(repository: SqliteGoalRepository, now: string): Promise<void> {
  const result = await repository.acquire({
    goalId: 'unused-new-goal-id',
    workspaceId: 'workspace-1',
    goalKey: 'scheduled-continuation-fixture',
    ownerClientId: 'chatgpt-web-client',
    ownerSessionId: 'session-a',
    now,
  });
  expect(result.acquired).toBe(true);
}

function prepareRequest(
  now: string,
  dueAt: string,
  expectedRevision: number,
  requestFingerprint: string,
  continuationId: string,
  _previousToken?: string,
  ownerSessionId = 'session-a',
): Parameters<SqliteGoalRepository['prepareScheduledContinuation']>[0] {
  return {
    continuationId,
    checkpointId: `checkpoint-${continuationId}`,
    goalId: 'goal-1',
    ownerClientId: 'chatgpt-web-client',
    ownerSessionId,
    expectedRevision,
    plan: { steps: [] },
    currentPhase: 'continuation-ready',
    summary: 'Prepared one successor near the end of the current full work turn.',
    stepUpdates: [],
    nextAction: 'Continue the durable goal in the successor when it wakes.',
    blockers: [],
    evidence: [],
    activeTaskIds: [],
    dueAt,
    executionPreference: 'cloud' as const,
    requestFingerprint,
    now,
  };
}

function claimSuccessorFields(continuationId: string, dueAt: string): {
  readonly claimSuccessorId: string;
  readonly claimSuccessorDueAt: string;
  readonly claimSuccessorRequestFingerprint: string;
} {
  const fingerprint = createHash('sha256')
    .update(`claimed-successor-v1\0${continuationId}`)
    .digest('hex');
  return {
    claimSuccessorId: `wake-${fingerprint.slice(0, 48)}`,
    claimSuccessorDueAt: dueAt,
    claimSuccessorRequestFingerprint: fingerprint,
  };
}

describe('scheduled continuation migration', () => {
  it('applies migration 007 and creates the continuation table', async () => {
    const database = await openDatabase();
    try {
      const migrationIds = database.connection.prepare('SELECT id FROM schema_migrations ORDER BY id').all()
        .map((row) => (row as { id: string }).id);
      const tableNames = database.connection.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name").all()
        .map((row) => (row as { name: string }).name);

      expect(migrationIds).toContain('007_scheduled_continuations');
      expect(tableNames).toContain('goal_scheduled_continuations');
    } finally {
      database.close();
    }
  });

  it('applies migration 016 and adds hourly recurring watchdog storage without dropping one-time compatibility', async () => {
    const database = await openDatabase();
    try {
      const migrationIds = database.connection.prepare('SELECT id FROM schema_migrations ORDER BY id').all()
        .map((row) => (row as { id: string }).id);
      const continuationColumns = database.connection.prepare('PRAGMA table_info(goal_scheduled_continuations)').all()
        .map((row) => (row as { name: string }).name);
      const tableNames = database.connection.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name").all()
        .map((row) => (row as { name: string }).name);
      const continuationSql = database.connection.prepare("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'goal_scheduled_continuations'").get() as { sql: string };

      expect(migrationIds).toContain('016_recurring_scheduled_continuation');
      expect(continuationColumns).toContain('interval_minutes');
      expect(tableNames).toContain('goal_scheduled_continuation_runs');
      expect(continuationSql.sql).toContain("occurrence IN ('once','interval')");
      expect(continuationSql.sql).toContain("occurrence = 'interval' AND interval_minutes = 60");
    } finally {
      database.close();
    }
  });

  it('upgrades a database that already recorded the pre-fence 007 migration', async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), 'lnwjud-scheduled-continuation-upgrade-'));
    temporaryRoots.push(root);
    const filename = path.join(root, 'state.sqlite');
    const legacy = new DatabaseSync(filename);
    legacy.exec('CREATE TABLE schema_migrations (id TEXT PRIMARY KEY NOT NULL);');
    legacy.exec(GOAL_CONTINUATION_MIGRATION_SQL);
    legacy.exec(SCHEDULED_CONTINUATION_MIGRATION_SQL);
    for (const id of ['001_initial','002_audit','003_checkpoints','004_audit_scope','005_workspace_archive','006_goal_continuation','007_scheduled_continuations']) {
      legacy.prepare('INSERT INTO schema_migrations (id) VALUES (?)').run(id);
    }
    legacy.close();

    const upgraded = new SqliteDatabase(filename);
    try {
      const migrationIds = upgraded.connection.prepare('SELECT id FROM schema_migrations ORDER BY id').all()
        .map((row) => (row as { id: string }).id);
      const goalColumns = upgraded.connection.prepare('PRAGMA table_info(goals)').all()
        .map((row) => (row as { name: string }).name);
      const continuationColumns = upgraded.connection.prepare('PRAGMA table_info(goal_scheduled_continuations)').all()
        .map((row) => (row as { name: string }).name);
      expect(migrationIds).toContain('008_scheduled_continuation_session_fence');
      expect(goalColumns).not.toContain('lease_owner_session_id');
      expect(continuationColumns).toContain('source_session_id');
    } finally {
      upgraded.close();
    }
  });

  it('enforces at most one live continuation per goal but allows history followed by a new generation', async () => {
    const database = await openDatabase();
    try {
      insertContinuation(database, { id: 'continuation-1', generation: 1, sourceRevision: 0, status: 'prepared', fingerprint: 'fp-1' });
      expect(() => insertContinuation(database, {
        id: 'continuation-2', generation: 2, sourceRevision: 1, status: 'scheduled', fingerprint: 'fp-2',
      })).toThrow();

      database.connection.prepare(`
        UPDATE goal_scheduled_continuations
        SET status = 'claimed', claimed_at = ?, terminal_at = ?, updated_at = ?, version = version + 1
        WHERE id = ?
      `).run(
        '2026-08-27T00:02:00.000Z',
        '2026-08-27T00:02:00.000Z',
        '2026-08-27T00:02:00.000Z',
        'continuation-1',
      );

      expect(() => insertContinuation(database, {
        id: 'continuation-2', generation: 2, sourceRevision: 1, status: 'prepared', fingerprint: 'fp-2',
      })).not.toThrow();
    } finally {
      database.close();
    }
  });
});

describe('scheduled continuation repository state machine', () => {
  it('never replaces a previously recorded native task ID with a later created receipt', async () => {
    const database = await openDatabase();
    const repository = new SqliteGoalRepository(database);
    try {
      await openGoal(repository, '2026-08-27T00:00:00.000Z');
      const prepared = await repository.prepareScheduledContinuation(prepareRequest(
        '2026-08-27T00:20:00.000Z',
        '2026-08-27T00:25:00.000Z',
        0,
        'native-task-identity-fp',
        'continuation-native-task-identity',
      ));
      const scheduled = await repository.recordScheduledContinuationReceipt({
        continuationId: prepared.continuation.continuationId,
        ownerClientId: 'chatgpt-web-client',
        expectedVersion: prepared.continuation.version,
        outcome: 'created',
        nativeTaskId: 'native-task-original',
        dueAt: prepared.continuation.dueAt,
        runsOn: 'cloud',
        now: '2026-08-27T00:20:05.000Z',
      });

      await expect(repository.recordScheduledContinuationReceipt({
        continuationId: prepared.continuation.continuationId,
        ownerClientId: 'chatgpt-web-client',
        expectedVersion: scheduled.version,
        outcome: 'created',
        nativeTaskId: 'native-task-replacement',
        dueAt: prepared.continuation.dueAt,
        runsOn: 'cloud',
        now: '2026-08-27T00:20:06.000Z',
      })).rejects.toMatchObject({ reason: 'conflict' });
      await expect(repository.getScheduledContinuation({
        continuationId: prepared.continuation.continuationId,
      })).resolves.toMatchObject({ nativeTaskId: 'native-task-original' });
    } finally {
      database.close();
    }
  });

  it('preserves native host coverage when execution mode is unreported while rejecting explicitly local execution', async () => {
    const database = await openDatabase();
    const repository = new SqliteGoalRepository(database);
    try {
      await openGoal(repository, '2026-08-27T00:00:00.000Z');
      const prepared = await repository.prepareScheduledContinuation(prepareRequest(
        '2026-08-27T00:20:00.000Z',
        '2026-08-27T00:25:00.000Z',
        0,
        'native-host-mode-fp',
        'continuation-native-host-mode',
      ));

      await expect(repository.recordScheduledContinuationReceipt({
        continuationId: prepared.continuation.continuationId,
        ownerClientId: 'chatgpt-web-client',
        expectedVersion: prepared.continuation.version,
        outcome: 'created',
        nativeTaskId: 'native-task-explicit-local',
        dueAt: prepared.continuation.dueAt,
        runsOn: 'local',
        now: '2026-08-27T00:20:04.000Z',
      })).rejects.toMatchObject({ reason: 'conflict' });

      const scheduled = await repository.recordScheduledContinuationReceipt({
        continuationId: prepared.continuation.continuationId,
        ownerClientId: 'chatgpt-web-client',
        expectedVersion: prepared.continuation.version,
        outcome: 'created',
        nativeTaskId: 'native-task-mode-unreported',
        dueAt: prepared.continuation.dueAt,
        runsOn: 'unverified',
        now: '2026-08-27T00:20:05.000Z',
      });
      expect(scheduled).toMatchObject({
        status: 'scheduled',
        nativeTaskId: 'native-task-mode-unreported',
        confirmedRunsOn: 'unverified',
      });
    } finally {
      database.close();
    }
  });

  it('does not let historical continuation rows keep fencing a workspace or block a different active scheduled goal', async () => {
    const database = await openDatabase();
    const repository = new SqliteGoalRepository(database);
    try {
      await openGoal(repository, '2026-08-27T00:00:00.000Z');
      const prepared = await repository.prepareScheduledContinuation(prepareRequest(
        '2026-08-27T00:00:10.000Z',
        '2026-08-27T00:25:10.000Z',
        0,
        'historical-fp',
        'continuation-historical',
      ));
      await repository.recordScheduledContinuationReceipt({
        continuationId: prepared.continuation.continuationId,
        ownerClientId: 'chatgpt-web-client',
        expectedVersion: prepared.continuation.version,
        outcome: 'create_failed',
        detail: 'User opted out before a native task was created.',
        now: '2026-08-27T00:00:11.000Z',
      });
      await expect(repository.getLiveScheduledContinuation('goal-1')).resolves.toBeNull();

      const second = await repository.acquire({
        goalId: 'goal-2',
        workspaceId: 'workspace-1',
        goalKey: 'scheduled-continuation-second-goal',
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-b',
        objective: 'Verify historical rows do not own the workspace fence.',
        plan: { steps: [] },
        now: '2026-08-27T00:01:00.000Z',
      });
      expect(second.acquired).toBe(true);
      await expect(repository.prepareScheduledContinuation({
        continuationId: 'continuation-goal-2',
        checkpointId: 'checkpoint-goal-2',
        goalId: 'goal-2',
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-b',
        expectedRevision: 0,
        plan: { steps: [] },
        currentPhase: 'ready',
        summary: 'Second goal may arm after first history is terminal.',
        stepUpdates: [],
        nextAction: 'continue',
        blockers: [],
        evidence: [],
        activeTaskIds: [],
        dueAt: '2026-08-27T00:26:00.000Z',
        executionPreference: 'cloud',
        requestFingerprint: 'goal-2-fp',
        now: '2026-08-27T00:01:00.000Z',
      })).resolves.toMatchObject({ continuation: { continuationId: 'continuation-goal-2', status: 'prepared' } });
    } finally {
      database.close();
    }
  });

  it('keeps useful predecessor work alive until the configured handoff and cancels the exact cloud successor on finish', async () => {
    const database = await openDatabase();
    const repository = new SqliteGoalRepository(database);
    try {
      await openGoal(repository, '2026-08-27T00:00:00.000Z');
      expect(await repository.getLiveScheduledContinuation('goal-1')).toBeNull();

      const preparedB = await repository.prepareScheduledContinuation(prepareRequest(
        '2026-08-27T00:20:00.000Z',
        '2026-08-27T00:22:00.000Z',
        0,
        'fp-b',
        'continuation-b',
      ));
      expect(preparedB.alreadyPrepared).toBe(false);
      expect(preparedB.continuation.dueAt).toBe('2026-08-27T00:22:00.000Z');
      expect(preparedB.goal.revision).toBe(1);
      await repository.recordScheduledContinuationReceipt({
        continuationId: preparedB.continuation.continuationId,
        ownerClientId: 'chatgpt-web-client',
        expectedVersion: preparedB.continuation.version,
        outcome: 'created',
        nativeTaskId: 'native-task-b',
        dueAt: preparedB.continuation.dueAt,
        runsOn: 'cloud',
        now: '2026-08-27T00:20:05.000Z',
      });

      const continuedA = await repository.checkpoint({
        checkpointId: 'checkpoint-a-continued',
        goalId: 'goal-1',
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-a',
        expectedRevision: 1,
        plan: { steps: [] },
        currentPhase: 'still-working',
        summary: 'The current run keeps doing useful work after arming its successor.',
        stepUpdates: [],
        nextAction: 'Finish this work slice before the successor due time.',
        blockers: [],
        evidence: [],
        activeTaskIds: [],
        now: '2026-08-27T00:21:00.000Z',
      });
      expect(continuedA.revision).toBe(2);

      const runBSuccessor = claimSuccessorFields('continuation-b', '2026-08-27T00:32:00.000Z');
      const runB = await repository.claimScheduledContinuation({
        continuationId: 'continuation-b',
        ...runBSuccessor,
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-b',
        now: '2026-08-27T00:22:00.000Z',
      });
      expect(runB.outcome).toBe('acquired');
      if (runB.outcome !== 'acquired') throw new Error('run B did not acquire');
      const preparedC = runB.successor;
      expect(preparedC.generation).toBe(2);
      expect(preparedC.continuationId).toBe(runBSuccessor.claimSuccessorId);
      expect(preparedC.dueAt).toBe('2026-08-27T00:32:00.000Z');

      const scheduledC = await repository.recordScheduledContinuationReceipt({
        continuationId: preparedC.continuationId,
        ownerClientId: 'chatgpt-web-client',
        expectedVersion: preparedC.version,
        outcome: 'created',
        nativeTaskId: 'native-task-c',
        dueAt: preparedC.dueAt,
        runsOn: 'cloud',
        now: '2026-08-27T00:22:05.000Z',
      });
      expect(scheduledC.status).toBe('scheduled');

      await repository.finish({
        checkpointId: 'finish-run-b',
        goalId: 'goal-1',
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-b',
        expectedRevision: runB.goal.revision,
        status: 'completed',
        summary: 'Run B completed before successor C fired.',
        evidence: [],
        now: '2026-08-27T00:23:00.000Z',
      });
      const cancellation = await repository.markGoalFinishedForScheduledContinuation('goal-1', '2026-08-27T00:23:00.000Z');
      expect(cancellation.continuation).toMatchObject({ status: 'cancel_required', nativeTaskId: 'native-task-c' });
      if (cancellation.continuation === null) throw new Error('missing cancellation continuation');

      await expect(repository.recordScheduledContinuationReceipt({
        continuationId: cancellation.continuation.continuationId,
        ownerClientId: 'chatgpt-web-client',
        expectedVersion: cancellation.continuation.version,
        outcome: 'cancelled',
        nativeTaskId: 'native-task-c',
        runsOn: 'cloud',
        now: '2026-08-27T00:23:04.000Z',
      })).rejects.toThrow('Cancelled receipt requires matching native host evidence or explicit user-attested manual deletion');

      const cancelledC = await repository.recordScheduledContinuationReceipt({
        continuationId: cancellation.continuation.continuationId,
        ownerClientId: 'chatgpt-web-client',
        expectedVersion: cancellation.continuation.version,
        outcome: 'cancelled',
        nativeTaskId: 'native-task-c',
        runsOn: 'cloud',
        nativeCancellationReceipt: {
          provider: 'chatgpt_scheduled_task',
          operation: 'delete',
          nativeTaskId: 'native-task-c',
          state: 'deleted',
          observedAt: '2026-08-27T00:23:05.000Z',
        },
        now: '2026-08-27T00:23:05.000Z',
      });
      expect(cancelledC.status).toBe('cancelled');
      expect(await repository.getLiveScheduledContinuation('goal-1')).toBeNull();

      const lateWake = await repository.claimScheduledContinuation({
        continuationId: preparedC.continuationId,
        ...claimSuccessorFields(preparedC.continuationId, '2026-08-27T00:26:00.000Z'),
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-c',
        now: '2026-08-27T00:24:00.000Z',
      });
      expect(lateWake.outcome).toBe('terminal_noop');
    } finally {
      database.close();
    }
  });

  it('reuses the same live watchdog across repeated checkpoints instead of creating a duplicate continuation', async () => {
    const database = await openDatabase();
    const repository = new SqliteGoalRepository(database);
    try {
      await openGoal(repository, '2026-08-27T00:00:00.000Z');
      const request = prepareRequest(
        '2026-08-27T00:20:00.000Z',
        '2026-08-27T00:22:00.000Z',
        0,
        'same-fingerprint',
        'continuation-1',
      );
      const first = await repository.prepareScheduledContinuation(request);
      const retry = await repository.prepareScheduledContinuation(request);
      expect(first.alreadyPrepared).toBe(false);
      expect(retry.alreadyPrepared).toBe(true);
      expect(retry.continuation.continuationId).toBe(first.continuation.continuationId);
      expect(retry.goal.revision).toBe(1);

      const refreshed = await repository.prepareScheduledContinuation(prepareRequest(
        '2026-08-27T00:20:30.000Z',
        '2026-08-27T00:22:30.000Z',
        1,
        'different-fingerprint',
        'continuation-2',
      ));
      expect(refreshed.alreadyPrepared).toBe(true);
      expect(refreshed.continuation.continuationId).toBe(first.continuation.continuationId);
      expect(refreshed.continuation.status).toBe('prepared');
      expect(refreshed.goal.revision).toBe(2);
    } finally {
      database.close();
    }
  });

  it('rejects stale revisions and foreign owners', async () => {
    const database = await openDatabase();
    const repository = new SqliteGoalRepository(database);
    try {
      await openGoal(repository, '2026-08-27T00:00:00.000Z');
      await expect(repository.prepareScheduledContinuation(prepareRequest(
        '2026-08-27T00:20:00.000Z',
        '2026-08-27T00:22:00.000Z',
        1,
        'stale',
        'continuation-stale',
      ))).rejects.toMatchObject({ reason: 'conflict' });
      await expect(repository.prepareScheduledContinuation({
        ...prepareRequest('2026-08-27T00:20:00.000Z', '2026-08-27T00:22:00.000Z', 0, 'foreign-owner', 'continuation-foreign-owner'),
        ownerClientId: 'different-client',
      })).rejects.toMatchObject({ reason: 'owner_mismatch' });
    } finally {
      database.close();
    }
  });

  it('repairs a legacy claim when the successor delivery was interrupted', async () => {
    const database = await openDatabase();
    const repository = new SqliteGoalRepository(database);
    try {
      await openGoal(repository, '2026-08-27T00:00:00.000Z');
      const prepared = await repository.prepareScheduledContinuation(prepareRequest(
        '2026-08-27T00:20:00.000Z',
        '2026-08-27T00:22:00.000Z',
        0,
        'legacy-repair-fingerprint',
        'continuation-legacy-repair',
      ));
      await repository.recordScheduledContinuationReceipt({
        continuationId: prepared.continuation.continuationId,
        ownerClientId: 'chatgpt-web-client',
        expectedVersion: prepared.continuation.version,
        outcome: 'created',
        nativeTaskId: 'native-task-legacy-repair',
        dueAt: prepared.continuation.dueAt,
        runsOn: 'cloud',
        now: '2026-08-27T00:20:05.000Z',
      });
      await repository.checkpoint({
        checkpointId: 'release-before-legacy-claim',
        goalId: 'goal-1',
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-a',
        expectedRevision: prepared.goal.revision,
        plan: { steps: [] },
        currentPhase: 'handoff',
        summary: 'Release before the scheduled wake.',
        stepUpdates: [],
        nextAction: 'The scheduled wake claims the goal.',
        blockers: [],
        evidence: [],
        activeTaskIds: [],
        now: '2026-08-27T00:21:50.000Z',
      });

      const acquired = await repository.claimScheduledContinuation({
        continuationId: prepared.continuation.continuationId,
        ...claimSuccessorFields(prepared.continuation.continuationId, '2026-08-27T00:32:00.000Z'),
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-b',
        now: '2026-08-27T00:22:00.000Z',
      });
      expect(acquired.outcome).toBe('acquired');
      if (acquired.outcome !== 'acquired') throw new Error('scheduled wake did not acquire');
      const released = await repository.checkpoint({
        checkpointId: 'release-after-interrupted-claim',
        goalId: 'goal-1',
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-b',
        expectedRevision: acquired.goal.revision,
        plan: { steps: [] },
        currentPhase: 'interrupted',
        summary: 'Simulate a valid worker release after a legacy claim response was interrupted.',
        stepUpdates: [],
        nextAction: 'Repair the missing successor from a repeated claim.',
        blockers: [],
        evidence: [],
        activeTaskIds: [],
        now: '2026-08-27T00:22:20.000Z',
      });
      database.connection.prepare('DELETE FROM goal_scheduled_continuations WHERE id = ?')
        .run(acquired.successor.continuationId);

      const repaired = await repository.claimScheduledContinuation({
        continuationId: prepared.continuation.continuationId,
        ...claimSuccessorFields(prepared.continuation.continuationId, '2026-08-27T00:32:30.000Z'),
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-c',
        now: '2026-08-27T00:22:30.000Z',
      });
      expect(repaired).toMatchObject({
        outcome: 'successor_required',
        successor: {
          generation: acquired.continuation.generation + 1,
          sourceGoalRevision: released.revision,
          status: 'prepared',
          dueAt: '2026-08-27T00:32:30.000Z',
        },
      });
    } finally {
      database.close();
    }
  });

  it.each([
    ['identity', { claimSuccessorId: 'arbitrary-successor-id' }],
    ['due time', { claimSuccessorDueAt: '2026-08-27T00:25:00.000Z' }],
    ['fingerprint', { claimSuccessorRequestFingerprint: 'arbitrary-successor-fingerprint' }],
  ])('rejects a claimed successor with a non-deterministic %s', async (_field, override) => {
    const database = await openDatabase();
    const repository = new SqliteGoalRepository(database);
    try {
      await openGoal(repository, '2026-08-27T00:00:00.000Z');
      const prepared = await repository.prepareScheduledContinuation(prepareRequest(
        '2026-08-27T00:20:00.000Z',
        '2026-08-27T00:22:00.000Z',
        0,
        'deterministic-claim-fingerprint',
        'continuation-deterministic',
      ));
      await repository.recordScheduledContinuationReceipt({
        continuationId: prepared.continuation.continuationId,
        ownerClientId: 'chatgpt-web-client',
        expectedVersion: prepared.continuation.version,
        outcome: 'created',
        nativeTaskId: 'native-task-deterministic',
        dueAt: prepared.continuation.dueAt,
        runsOn: 'cloud',
        now: '2026-08-27T00:20:05.000Z',
      });
      await repository.checkpoint({
        checkpointId: `release-before-deterministic-${_field}`,
        goalId: 'goal-1',
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-a',
        expectedRevision: prepared.goal.revision,
        plan: { steps: [] },
        currentPhase: 'handoff',
        summary: 'Release before checking the deterministic claim contract.',
        stepUpdates: [],
        nextAction: 'Reject a divergent successor request.',
        blockers: [],
        evidence: [],
        activeTaskIds: [],
        now: '2026-08-27T00:21:50.000Z',
      });

      await expect(repository.claimScheduledContinuation({
        continuationId: prepared.continuation.continuationId,
        ...claimSuccessorFields(prepared.continuation.continuationId, '2026-08-27T00:32:00.000Z'),
        ...override,
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-b',
        now: '2026-08-27T00:22:00.000Z',
      })).rejects.toMatchObject({ reason: 'conflict' });
    } finally {
      database.close();
    }
  });

  it('reuses one hourly recurring native task across active work, duplicate requests, and multiple hourly deliveries', async () => {
    const database = await openDatabase();
    const repository = new SqliteGoalRepository(database);
    try {
      await openGoal(repository, '2026-08-27T00:20:00.000Z');
      const prepared = await repository.prepareScheduledContinuation(prepareRequest(
        '2026-08-27T00:20:00.000Z',
        '2026-08-27T00:22:00.000Z',
        0,
        'recurring-claim-fp',
        'continuation-recurring-claim',
      ));
      await repository.recordScheduledContinuationReceipt({
        continuationId: prepared.continuation.continuationId,
        ownerClientId: 'chatgpt-web-client',
        expectedVersion: prepared.continuation.version,
        outcome: 'created',
        nativeTaskId: 'native-recurring-stable',
        dueAt: prepared.continuation.dueAt,
        runsOn: 'cloud',
        now: '2026-08-27T00:20:05.000Z',
      });
      database.connection.prepare(`
        UPDATE goal_scheduled_continuations
        SET occurrence = 'interval', interval_minutes = 60
        WHERE id = ?
      `).run(prepared.continuation.continuationId);

      const beforeFirstTick = await repository.getById('goal-1');
      if (beforeFirstTick === null) throw new Error('goal missing');
      const firstTick = await repository.claimScheduledContinuation({
        continuationId: prepared.continuation.continuationId,
        ...claimSuccessorFields(prepared.continuation.continuationId, '2026-08-27T00:32:00.000Z'),
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-b',
        earlyToleranceSeconds: 120,
        liveness: {
          trustworthy: true,
          observedAt: '2026-08-27T00:22:00.000Z',
          liveFencedCallCount: 1,
          blockingTaskStates: [],
        },
        now: '2026-08-27T00:22:00.000Z',
      });
      expect(firstTick).toMatchObject({
        outcome: 'workspace_busy_noop',
        runKey: 'interval-0',
        continuation: {
          continuationId: prepared.continuation.continuationId,
          occurrence: 'interval',
          intervalMinutes: 60,
          status: 'scheduled',
          nativeTaskId: 'native-recurring-stable',
        },
      });

      const recoveredFirstTick = await repository.claimScheduledContinuation({
        continuationId: prepared.continuation.continuationId,
        ...claimSuccessorFields(prepared.continuation.continuationId, '2026-08-27T00:33:05.000Z'),
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-b',
        earlyToleranceSeconds: 120,
        liveness: {
          trustworthy: true,
          observedAt: '2026-08-27T00:23:05.000Z',
          liveFencedCallCount: 0,
          blockingTaskStates: [],
        },
        now: '2026-08-27T00:23:05.000Z',
      });
      expect(recoveredFirstTick).toMatchObject({
        outcome: 'recurring_acquired',
        acquisition: 'normal',
        runKey: 'interval-0',
        goal: { revision: beforeFirstTick.revision },
      });

      await expect(repository.claimScheduledContinuation({
        continuationId: prepared.continuation.continuationId,
        ...claimSuccessorFields(prepared.continuation.continuationId, '2026-08-27T00:33:05.000Z'),
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'another-session',
        now: '2026-08-27T00:23:05.000Z',
      })).resolves.toMatchObject({ outcome: 'already_claimed' });
      const secondTick = await repository.claimScheduledContinuation({
        continuationId: prepared.continuation.continuationId,
        ...claimSuccessorFields(prepared.continuation.continuationId, '2026-08-27T01:32:00.000Z'),
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-c',
        earlyToleranceSeconds: 120,
        liveness: {
          trustworthy: true,
          observedAt: '2026-08-27T01:22:00.000Z',
          liveFencedCallCount: 0,
          blockingTaskStates: [],
        },
        now: '2026-08-27T01:22:00.000Z',
      });
      expect(secondTick).toMatchObject({
        outcome: 'recurring_acquired',
        acquisition: 'normal',
        runKey: 'interval-1',
        continuation: {
          continuationId: prepared.continuation.continuationId,
          status: 'scheduled',
          nativeTaskId: 'native-recurring-stable',
        },
      });
      const continuationCount = database.connection.prepare('SELECT COUNT(*) AS count FROM goal_scheduled_continuations WHERE goal_id = ?')
        .get('goal-1') as { count: number };
      const runCount = database.connection.prepare('SELECT COUNT(*) AS count FROM goal_scheduled_continuation_runs WHERE continuation_id = ?')
        .get(prepared.continuation.continuationId) as { count: number };
      expect(continuationCount.count).toBe(1);
      expect(runCount.count).toBe(2);
    } finally {
      database.close();
    }
  });

  it('returns receipt_required instead of throwing when a prepared continuation has no confirmed native task', async () => {
    const database = await openDatabase();
    const repository = new SqliteGoalRepository(database);
    try {
      await openGoal(repository, '2026-08-27T00:00:00.000Z');
      const prepared = await repository.prepareScheduledContinuation(prepareRequest(
        '2026-08-27T00:20:00.000Z',
        '2026-08-27T00:22:00.000Z',
        0,
        'receipt-required-fp',
        'continuation-receipt-required',
      ));
      const goal = await repository.getById('goal-1');
      if (goal === null) throw new Error('goal missing');
      const result = await repository.claimScheduledContinuation({
        continuationId: prepared.continuation.continuationId,
        ...claimSuccessorFields(prepared.continuation.continuationId, '2026-08-27T00:24:00.000Z'),
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-b',
        liveness: {
          trustworthy: false,
          observedAt: '2026-08-27T00:22:00.000Z',
          liveFencedCallCount: 0,
          activeTaskStates: [],
        },
        now: '2026-08-27T00:22:00.000Z',
      });
      expect(result).toMatchObject({
        outcome: 'receipt_required',
        reason: 'native_task_unconfirmed',
        continuation: { continuationId: 'continuation-receipt-required', status: 'prepared' },
      });
      const unchanged = await repository.getScheduledContinuation({ continuationId: 'continuation-receipt-required' });
      expect(unchanged).toMatchObject({ status: 'prepared' });
      expect(unchanged).not.toHaveProperty('nativeTaskId');
    } finally {
      database.close();
    }
  });

  it('retires the firing native task and reserves exactly one fresh successor when the workspace still has running work', async () => {
    const database = await openDatabase();
    const repository = new SqliteGoalRepository(database);
    try {
      await openGoal(repository, '2026-08-27T00:00:00.000Z');
      const prepared = await repository.prepareScheduledContinuation(prepareRequest(
        '2026-08-27T00:20:00.000Z',
        '2026-08-27T00:22:00.000Z',
        0,
        'busy-recovery-fp',
        'continuation-busy-original',
      ));
      await repository.recordScheduledContinuationReceipt({
        continuationId: prepared.continuation.continuationId,
        ownerClientId: 'chatgpt-web-client',
        expectedVersion: prepared.continuation.version,
        outcome: 'created',
        nativeTaskId: 'native-task-busy',
        dueAt: prepared.continuation.dueAt,
        runsOn: 'cloud',
        now: '2026-08-27T00:20:05.000Z',
      });
      const goal = await repository.getById('goal-1');
      if (goal === null) throw new Error('goal missing');
      const liveness = {
        trustworthy: true,
        observedAt: '2026-08-27T00:22:00.000Z',
        liveFencedCallCount: 1,
        activeTaskStates: [],
      } as const;

      const collision = await repository.claimScheduledContinuation({
        continuationId: 'continuation-busy-original',
        ...claimSuccessorFields('continuation-busy-original', '2026-08-27T00:24:00.000Z'),
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-b',
        liveness,
        now: '2026-08-27T00:22:00.000Z',
      });
      expect(collision).toMatchObject({
        outcome: 'successor_required',
        retryAfterSeconds: 240,
        continuation: {
          continuationId: 'continuation-busy-original',
          nativeTaskId: 'native-task-busy',
          status: 'superseded',
        },
        successor: {
          status: 'prepared',
          generation: 2,
          dueAt: '2026-08-27T00:26:00.000Z',
          rescheduleCount: 1,
        },
      });
      if (collision.outcome !== 'successor_required') throw new Error('fresh collision successor missing');
      await expect(repository.getLiveScheduledContinuation('goal-1')).resolves.toMatchObject({
        continuationId: collision.successor.continuationId,
        status: 'prepared',
        dueAt: '2026-08-27T00:26:00.000Z',
      });

      const repeated = await repository.claimScheduledContinuation({
        continuationId: 'continuation-busy-original',
        ...claimSuccessorFields('continuation-busy-original', '2026-08-27T00:32:30.000Z'),
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-c',
        liveness: { ...liveness, observedAt: '2026-08-27T00:22:30.000Z' },
        now: '2026-08-27T00:22:30.000Z',
      });
      expect(repeated).toMatchObject({
        outcome: 'successor_required',
        successor: {
          continuationId: collision.successor.continuationId,
          dueAt: '2026-08-27T00:26:00.000Z',
        },
      });
      expect((await repository.getScheduledContinuation({ goalId: 'goal-1', latest: true }))?.continuationId)
        .toBe(collision.successor.continuationId);
    } finally {
      database.close();
    }
  });

  it('reserves a fresh successor when workspace activity evidence is uncertain', async () => {
    const database = await openDatabase();
    const repository = new SqliteGoalRepository(database);
    try {
      await openGoal(repository, '2026-08-27T00:00:00.000Z');
      const prepared = await repository.prepareScheduledContinuation(prepareRequest(
        '2026-08-27T00:20:00.000Z',
        '2026-08-27T00:22:00.000Z',
        0,
        'busy-uncertain-fp',
        'continuation-busy-uncertain',
      ));
      await repository.recordScheduledContinuationReceipt({
        continuationId: prepared.continuation.continuationId,
        ownerClientId: 'chatgpt-web-client',
        expectedVersion: prepared.continuation.version,
        outcome: 'created',
        nativeTaskId: 'native-task-uncertain',
        dueAt: prepared.continuation.dueAt,
        runsOn: 'cloud',
        now: '2026-08-27T00:20:05.000Z',
      });
      const goal = await repository.getById('goal-1');
      if (goal === null) throw new Error('goal missing');

      const blocked = await repository.claimScheduledContinuation({
        continuationId: 'continuation-busy-uncertain',
        ...claimSuccessorFields('continuation-busy-uncertain', '2026-08-27T00:24:00.000Z'),
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-b',
        liveness: {
          trustworthy: false,
          observedAt: '2026-08-27T00:22:00.000Z',
          liveFencedCallCount: 0,
          activeTaskStates: [],
        },
        now: '2026-08-27T00:22:00.000Z',
      });
      expect(blocked).toMatchObject({
        outcome: 'successor_required',
        retryAfterSeconds: 240,
        continuation: {
          continuationId: 'continuation-busy-uncertain',
          nativeTaskId: 'native-task-uncertain',
          status: 'superseded',
        },
        successor: {
          status: 'prepared',
          dueAt: '2026-08-27T00:26:00.000Z',
          rescheduleCount: 1,
        },
      });
      expect(blocked.outcome).not.toBe('acquired');
    } finally {
      database.close();
    }
  });

  it('defers the one-time wake while its tracked blocking task is still running', async () => {
    const database = await openDatabase();
    const repository = new SqliteGoalRepository(database);
    try {
      await openGoal(repository, '2026-08-27T00:00:00.000Z');
      const prepared = await repository.prepareScheduledContinuation({
        ...prepareRequest(
          '2026-08-27T00:20:00.000Z',
          '2026-08-27T00:22:00.000Z',
          0,
          'expired-live-job-fp',
          'continuation-expired-live-job',
        ),
        trackedTasks: [{ taskId: 'job-1', provider: 'shell', role: 'blocking_job', cancelWithGoal: true }],
      });
      await repository.recordScheduledContinuationReceipt({
        continuationId: prepared.continuation.continuationId,
        ownerClientId: 'chatgpt-web-client',
        expectedVersion: prepared.continuation.version,
        outcome: 'created',
        nativeTaskId: 'native-task-expired-live-job',
        dueAt: prepared.continuation.dueAt,
        runsOn: 'cloud',
        now: '2026-08-27T00:20:05.000Z',
      });
      const goal = await repository.getById('goal-1');
      if (goal === null) throw new Error('goal missing');
      const result = await repository.claimScheduledContinuation({
        continuationId: prepared.continuation.continuationId,
        ...claimSuccessorFields(prepared.continuation.continuationId, '2026-08-27T00:24:00.000Z'),
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-b',
        liveness: {
          trustworthy: true,
          observedAt: '2026-08-27T00:22:00.000Z',
          liveFencedCallCount: 0,
          blockingTaskStates: [{ taskId: 'job-1', provider: 'shell', state: 'running' }],
        },
        now: '2026-08-27T00:22:00.000Z',
      });
      expect(result).toMatchObject({
        outcome: 'successor_required',
        retryAfterSeconds: 240,
        continuation: {
          continuationId: 'continuation-expired-live-job',
          nativeTaskId: 'native-task-expired-live-job',
          status: 'superseded',
        },
        successor: {
          status: 'prepared',
          dueAt: '2026-08-27T00:26:00.000Z',
          rescheduleCount: 1,
        },
      });
    } finally {
      database.close();
    }
  });

  it('turns a scheduled wake into terminal_noop after the goal finishes', async () => {
    const database = await openDatabase();
    const repository = new SqliteGoalRepository(database);
    try {
      await openGoal(repository, '2026-08-27T00:00:00.000Z');
      await repository.prepareScheduledContinuation(prepareRequest(
        '2026-08-27T00:20:00.000Z',
        '2026-08-27T00:22:00.000Z',
        0,
        'terminal-fp',
        'continuation-terminal',
      ));
      await repository.finish({
        checkpointId: 'finish-before-due',
        goalId: 'goal-1',
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-a',
        expectedRevision: 1,
        status: 'completed',
        summary: 'Completed before the pending successor fired.',
        evidence: [],
        now: '2026-08-27T00:21:00.000Z',
      });

      const claim = await repository.claimScheduledContinuation({
        continuationId: 'continuation-terminal',
        ...claimSuccessorFields('continuation-terminal', '2026-08-27T00:24:00.000Z'),
        ownerClientId: 'chatgpt-web-client',
        ownerSessionId: 'session-b',
        now: '2026-08-27T00:22:00.000Z',
      });
      expect(claim.outcome).toBe('terminal_noop');
      expect(claim.goal.status).toBe('completed');
      expect(claim.continuation.status).toBe('terminal_noop');
    } finally {
      database.close();
    }
  });
});
