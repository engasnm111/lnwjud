//! Consistent, non-overwriting preparation of a legacy profile database.

use std::{
    fs,
    path::Path,
    thread,
    time::{Duration, Instant},
};

use rusqlite::{
    Connection, OpenFlags,
    backup::{Backup, StepResult},
};
use serde::Serialize;
use tempfile::NamedTempFile;

use crate::{
    Result, RuntimeError,
    store::{APPLICATION_ID, DATABASE_NAME, SCHEMA_VERSION},
};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StagedProfile {
    pub workspace_count: i64,
    pub setting_count: i64,
}

pub fn stage_legacy_database(legacy_database: &Path, stage_dir: &Path) -> Result<StagedProfile> {
    let destination = stage_dir.join(DATABASE_NAME);
    if destination.exists() {
        return Err(stage_exists());
    }
    let source = open_legacy(legacy_database)?;
    fs::create_dir_all(stage_dir)?;
    let staged_file = NamedTempFile::new_in(stage_dir)?;
    let mut staged_database = Connection::open(staged_file.path())?;
    snapshot(&source, &mut staged_database)?;
    verify_backup(&staged_database)?;

    let transaction = staged_database.transaction()?;
    let archived: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('workspaces') WHERE name = 'archived_at')",
        [],
        |row| row.get(0),
    )?;
    if !archived {
        transaction.execute("ALTER TABLE workspaces ADD COLUMN archived_at TEXT", [])?;
    }
    let invalid_rows: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM workspaces WHERE
            typeof(id) != 'text' OR typeof(display_name) != 'text'
            OR typeof(root_path) != 'text' OR typeof(real_root_path) != 'text'
            OR typeof(created_at) != 'text')
         OR EXISTS(SELECT 1 FROM settings WHERE typeof(key) != 'text' OR typeof(value) != 'text')",
        [],
        |row| row.get(0),
    )?;
    if invalid_rows {
        return Err(unsupported_profile());
    }
    let summary = StagedProfile {
        workspace_count: transaction
            .query_row("SELECT count(*) FROM workspaces", [], |row| row.get(0))?,
        setting_count: transaction
            .query_row("SELECT count(*) FROM settings", [], |row| row.get(0))?,
    };
    crate::goals::prepare_schema(&transaction)?;
    transaction.pragma_update(None, "application_id", APPLICATION_ID)?;
    transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    transaction.commit()?;
    drop(staged_database);
    staged_file.as_file().sync_all()?;
    staged_file
        .persist_noclobber(&destination)
        .map_err(|error| {
            if error.error.kind() == std::io::ErrorKind::AlreadyExists {
                stage_exists()
            } else {
                RuntimeError::Io(error.error)
            }
        })?;
    Ok(summary)
}

pub(crate) fn open_legacy(path: &Path) -> Result<Connection> {
    let source = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    source.busy_timeout(Duration::from_secs(3))?;
    source.pragma_update(None, "trusted_schema", "OFF")?;
    let source_application: i64 =
        source.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let known_schema: bool = source.query_row(
        "SELECT count(*) = 3 FROM sqlite_schema
         WHERE type = 'table' AND name IN ('schema_migrations', 'workspaces', 'settings')",
        [],
        |row| row.get(0),
    )?;
    if source_application != 0 || !known_schema {
        return Err(unsupported_profile());
    }
    let initial: bool = source.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE id = '001_initial')",
        [],
        |row| row.get(0),
    )?;
    if !initial {
        return Err(unsupported_profile());
    }
    crate::goals::configure_connection(&source)?;
    Ok(source)
}

pub(crate) fn verify_backup(database: &Connection) -> Result<()> {
    database.pragma_update(None, "trusted_schema", "OFF")?;
    crate::goals::configure_connection(database)?;
    let _: String = database.query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))?;
    let mut statement = database.prepare("PRAGMA quick_check")?;
    let mut rows = statement.query([])?;
    let valid = match rows.next()? {
        Some(row) => row.get::<_, String>(0)? == "ok",
        None => false,
    };
    if !valid || rows.next()?.is_some() {
        return Err(RuntimeError::Conflict(
            "The legacy database did not pass its integrity check".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn snapshot(source: &Connection, target: &mut Connection) -> Result<()> {
    let backup = Backup::new(source, target)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match backup.step(256)? {
            StepResult::Done => return Ok(()),
            StepResult::More => thread::yield_now(),
            StepResult::Busy | StepResult::Locked => thread::sleep(Duration::from_millis(25)),
            _ => return Err(RuntimeError::Unavailable),
        }
        if Instant::now() >= deadline {
            return Err(RuntimeError::Conflict(
                "Could not prepare a consistent legacy backup in time".to_owned(),
            ));
        }
    }
}

fn unsupported_profile() -> RuntimeError {
    RuntimeError::Conflict("The source is not a recognized lnwjud legacy profile".to_owned())
}

fn stage_exists() -> RuntimeError {
    RuntimeError::Conflict("The destination already contains a profile database".to_owned())
}

// Historical records can describe real writes that still lack verified termination.
pub(crate) fn verify_migrated_writes_settled(db: &Connection, workspace: &str) -> Result<()> {
    if migrated_writes_pending(db, workspace)? {
        return Err(RuntimeError::Conflict(
            "A migrated workspace writer still requires verified reconciliation".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn migrated_writes_pending(db: &Connection, workspace: &str) -> Result<bool> {
    let legacy_table: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'goal_fenced_mutation_calls')",
        [],
        |row| row.get(0),
    )?;
    Ok(legacy_table && db.query_row(
        "SELECT EXISTS(SELECT 1 FROM goal_fenced_mutation_calls c JOIN goals g ON g.id = c.goal_id
            WHERE g.workspace_id = ?1 AND c.completed_at IS NULL)",
        [workspace],
        |row| row.get(0),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use rusqlite::params;

    #[test]
    fn stages_legacy_data_without_changing_the_source_or_manual_paths() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let legacy_database = profile.path().join("v5.sqlite");
        let source = Connection::open(&legacy_database)?;
        source.execute_batch(include_str!(
            "../../../packages/storage/src/migrations/001_initial.sql"
        ))?;
        source.execute_batch(
            "CREATE TABLE schema_migrations (id TEXT PRIMARY KEY NOT NULL);
             INSERT INTO schema_migrations VALUES ('001_initial');
             CREATE TABLE previous_goals (summary TEXT NOT NULL);
             INSERT INTO previous_goals VALUES ('keep this history');",
        )?;
        let root = dunce::canonicalize(project.path())?.display().to_string();
        source.execute(
            "INSERT INTO workspaces VALUES ('legacy-id', 'Old workspace', ?1, ?1, '2026-10-01T00:00:00.000Z')",
            [&root],
        )?;
        let manual = "C:\\my tools\\tunnel-client.exe";
        source.execute(
            "INSERT INTO settings VALUES ('tunnel_client_path', ?1)",
            params![manual],
        )?;
        drop(source);
        let original = fs::read(&legacy_database)?;
        let stage = profile.path().join("stage");

        let summary = stage_legacy_database(&legacy_database, &stage)?;
        assert_eq!(summary.workspace_count, 1);
        assert_eq!(summary.setting_count, 1);
        assert_eq!(fs::read(&legacy_database)?, original);

        let native = Store::open(&stage)?;
        assert_eq!(native.register_workspace(project.path())?.id, "legacy-id");
        let state = native.connection()?;
        let preserved_path: String = state.query_row(
            "SELECT value FROM settings WHERE key = 'tunnel_client_path'",
            [],
            |row| row.get(0),
        )?;
        let history: String =
            state.query_row("SELECT summary FROM previous_goals", [], |row| row.get(0))?;
        assert_eq!(preserved_path, manual);
        assert_eq!(history, "keep this history");
        assert!(matches!(
            stage_legacy_database(&legacy_database, &stage),
            Err(RuntimeError::Conflict(_))
        ));
        Ok(())
    }
}
