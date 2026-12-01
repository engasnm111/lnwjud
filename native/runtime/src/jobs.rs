use rusqlite::{Connection, params};

use crate::Result;

pub(crate) fn prepare_schema(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS native_engineering_jobs (
            id TEXT PRIMARY KEY NOT NULL,
            goal_id TEXT NOT NULL REFERENCES goals(id) ON DELETE RESTRICT,
            workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE RESTRICT,
            owner_client TEXT NOT NULL,
            gate_id TEXT NOT NULL,
            provider TEXT NOT NULL,
            binding_json TEXT NOT NULL,
            operation_json TEXT NOT NULL,
            policy_digest TEXT NOT NULL,
            source_commit TEXT,
            source_digest TEXT NOT NULL,
            user_intent_revision INTEGER NOT NULL,
            state TEXT NOT NULL CHECK(state IN ('submitting', 'running', 'unknown', 'not_started', 'completed', 'failed')),
            exit_code INTEGER,
            output_digest TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
         );
         CREATE UNIQUE INDEX IF NOT EXISTS native_engineering_jobs_workspace_active
            ON native_engineering_jobs(workspace_id)
            WHERE state IN ('submitting', 'running', 'unknown');
         CREATE INDEX IF NOT EXISTS native_engineering_jobs_by_goal
            ON native_engineering_jobs(goal_id, created_at DESC);",
    )?;
    Ok(())
}

pub(crate) fn active_for_goal(connection: &Connection, goal: &str) -> Result<Vec<String>> {
    let mut query = connection.prepare_cached(
        "SELECT id FROM native_engineering_jobs WHERE goal_id = ?1
         AND state IN ('submitting', 'running', 'unknown')",
    )?;
    Ok(query
        .query_map([goal], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

pub(crate) fn active_in_workspace(connection: &Connection, workspace: &str) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_engineering_jobs WHERE workspace_id = ?1
         AND state IN ('submitting', 'running', 'unknown'))",
        params![workspace],
        |row| row.get(0),
    )?)
}
