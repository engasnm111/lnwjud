import type { DatabaseSync } from 'node:sqlite';

export const RETIRE_GOAL_WORKER_STATE_MIGRATION_ID = '027_retire_goal_worker_state';
export const RETIRE_GOAL_WORKER_STATE_MIGRATION_SQL = `
UPDATE runtime_compatibility SET minimum_reader = 4 WHERE scope = 'goal_contract';
`;

export function retireGoalWorkerColumns(connection: DatabaseSync): void {
  // Native Rust may have already opened and migrated this database. Its schema
  // can be ahead of the Legacy migration ledger, so remove only present columns.
  const retired = {
    goals: ['lease_owner_client_id', 'lease_owner_session_id', 'lease_token_hash', 'lease_duration_seconds',
      'lease_generation', 'lease_activity_seq', 'lease_heartbeat_at', 'lease_expires_at'],
    goal_scheduled_continuations: ['orphan_probe_started_at', 'orphan_probe_lease_generation', 'orphan_probe_activity_seq'],
  } as const;
  for (const [table, columns] of Object.entries(retired)) {
    const present = new Set(connection.prepare('SELECT name FROM pragma_table_info(?)').all(table).map(row => row.name));
    for (const column of columns) {
      if (present.has(column)) connection.exec(`ALTER TABLE ${table} DROP COLUMN ${column}`);
    }
  }
}
