//! Profile state for the native host. Only an initialized native profile is writable.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, TransactionBehavior, params};
use serde::Serialize;
use uuid::Uuid;

use crate::{Result, RuntimeError, activity::ActivityTracker};

pub(crate) const APPLICATION_ID: i64 = 0x4c4e_574a;
pub(crate) const SCHEMA_VERSION: i64 = 3;
pub(crate) const DATABASE_NAME: &str = "lnwjud.sqlite";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    pub id: String,
    pub display_name: String,
    pub root_path: PathBuf,
    pub real_root_path: PathBuf,
    pub created_at: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRegistration {
    #[serde(flatten)]
    pub workspace: Workspace,
    pub archived_at: Option<String>,
}

pub struct Store {
    profile_dir: PathBuf,
    connection: Mutex<Connection>,
    pub(crate) activity: ActivityTracker,
    pub(crate) mcp_handoff: Arc<tokio::sync::RwLock<()>>,
    pub(crate) update_shutdown: tokio::sync::watch::Sender<bool>,
    pub(crate) mcp_processes: Arc<crate::mcp::ManagedMcpProcesses>,
    pub(crate) desktop_processes: Arc<crate::processes::ManagedProcesses>,
    pub(crate) mutation_gate: crate::writer_lease::MutationGate,
}

impl Store {
    pub fn open(data_dir: &Path) -> Result<Self> {
        fs::create_dir_all(data_dir)?;
        let data_dir = dunce::canonicalize(data_dir)?;
        let mut connection = Connection::open(data_dir.join(DATABASE_NAME))?;
        connection.busy_timeout(Duration::from_secs(3))?;
        connection.pragma_update(None, "foreign_keys", "ON")?;
        connection.pragma_update(None, "trusted_schema", "OFF")?;
        crate::goals::configure_connection(&connection)?;
        initialize(&mut connection)?;
        Ok(Self {
            mutation_gate: crate::writer_lease::MutationGate::new(&data_dir),
            profile_dir: data_dir,
            connection: Mutex::new(connection),
            activity: ActivityTracker::default(),
            mcp_handoff: Arc::new(tokio::sync::RwLock::new(())),
            update_shutdown: tokio::sync::watch::channel(false).0,
            mcp_processes: Arc::default(),
            desktop_processes: Arc::default(),
        })
    }

    /// Admission for mutation paths that do not yet accept writer proof.
    /// Keep the lock until the caller has verified completion or transferred
    /// responsibility to a durable protected job. Never clear a lease here.
    pub(crate) fn enter_unleased_mutation(
        &self,
        workspace: &str,
    ) -> Result<crate::writer_lease::MutationPermit> {
        let permit = self.mutation_gate.enter(workspace)?;
        if crate::writer_lease::blocks_unleased_mutation(&*self.connection()?, workspace)? {
            return Err(RuntimeError::Conflict(
                "A native workspace writer lease or unresolved invocation owns this workspace"
                    .to_owned(),
            ));
        }
        Ok(permit)
    }

    pub(crate) fn profile_dir(&self) -> &Path {
        &self.profile_dir
    }

    pub(crate) fn legacy_writer_is_active(&self, workspace: &str) -> Result<bool> {
        let Some(source) = crate::profiles::prepared_source(&self.profile_dir)? else {
            return Ok(false);
        };
        if !dunce::canonicalize(&source).is_ok_and(|path| path == source && path.is_dir()) {
            return Err(RuntimeError::Conflict(
                "The migrated writer profile identity cannot be verified".to_owned(),
            ));
        }
        let path = source.join("workspace-writer-leases.sqlite");
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        if !crate::profiles::is_regular(&metadata) || metadata.len() > 64 * 1024 * 1024 {
            return Err(RuntimeError::Conflict(
                "The migrated workspace writer database cannot be verified".to_owned(),
            ));
        }
        let database = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        database.busy_timeout(Duration::from_millis(500))?;
        database.pragma_update(None, "trusted_schema", "OFF")?;
        Ok(database.query_row(
            "SELECT EXISTS(SELECT 1 FROM workspace_writer_calls WHERE workspace_id = ?1)
                OR EXISTS(SELECT 1 FROM workspace_writer_leases WHERE workspace_id = ?1
                    AND lease_id IS NOT NULL AND expires_at > CAST(unixepoch('subsec') * 1000 AS INTEGER))",
            [workspace],
            |row| row.get(0),
        )?)
    }

    pub fn list_workspaces(&self) -> Result<Vec<Workspace>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare_cached(
            "SELECT id, display_name, root_path, real_root_path, created_at
             FROM workspaces WHERE archived_at IS NULL ORDER BY created_at, id",
        )?;
        let rows = statement.query_map([], decode_workspace)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn setting(&self, key: &str) -> Result<Option<String>> {
        let connection = self.connection()?;
        setting_from(&connection, key)
    }

    pub fn register_workspace(&self, root: &Path) -> Result<Workspace> {
        workspace_path_text(root)?;
        let canonical = dunce::canonicalize(root)?;
        if !canonical.is_dir() {
            return Err(RuntimeError::Input(
                "Select a workspace directory".to_owned(),
            ));
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let workspace = register_workspace_from(&transaction, &canonical, &canonical)?;
        if workspace.archived_at.is_some() {
            return Err(RuntimeError::Conflict(
                "This workspace is archived".to_owned(),
            ));
        }
        transaction.commit()?;
        Ok(workspace.workspace)
    }

    pub(crate) fn connection(&self) -> Result<MutexGuard<'_, Connection>> {
        self.connection
            .lock()
            .map_err(|_| RuntimeError::Unavailable)
    }
}

pub(crate) fn setting_from(connection: &Connection, key: &str) -> Result<Option<String>> {
    Ok(connection
        .prepare_cached("SELECT value FROM settings WHERE key = ?1")?
        .query_row([key], |row| row.get(0))
        .optional()?)
}

/// Path expansion is independent of application authorization. A bypass is
/// effective only with the explicitly selected Full profile for this transport.
pub(crate) fn full_bypass_enabled(connection: &Connection, actor: &str) -> Result<bool> {
    let (profile, flag) = if actor == crate::profile_ipc::STDIO_ACTOR {
        ("stdio_permission_profile", "stdio_full_bypass_all")
    } else {
        ("permission_profile", "desktop_full_bypass_all")
    };
    Ok(
        setting_from(connection, profile)?.as_deref() == Some("full")
            && setting_from(connection, flag)?
                .as_deref()
                .and_then(parse_flag)
                .unwrap_or(false),
    )
}

pub(crate) fn write_setting(connection: &Connection, key: &str, value: &str) -> Result<()> {
    connection.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        (key, value),
    )?;
    Ok(())
}

pub(crate) fn parse_flag(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

pub(crate) fn parse_integer(value: &str, minimum: u32, maximum: u32) -> Option<u32> {
    let text = value.trim();
    let prefix = text.get(..2).map(str::to_ascii_lowercase);
    let radix = match prefix.as_deref() {
        Some("0x") => Some(16),
        Some("0o") => Some(8),
        Some("0b") => Some(2),
        _ => None,
    };
    let number = match radix {
        Some(radix) => f64::from(u32::from_str_radix(&text[2..], radix).ok()?),
        None if text.is_empty() => 0.0,
        None => text.parse::<f64>().ok()?,
    };
    if number.fract() == 0.0 && (f64::from(minimum)..=f64::from(maximum)).contains(&number) {
        Some(number as u32)
    } else {
        None
    }
}

pub(crate) fn register_workspace_from(
    connection: &Connection,
    root: &Path,
    canonical: &Path,
) -> Result<WorkspaceRegistration> {
    let root = workspace_path_text(root)?;
    let canonical = workspace_path_text(canonical)?;
    let previous = connection
        .query_row(
            "SELECT id, display_name, root_path, real_root_path, created_at, archived_at
             FROM workspaces WHERE root_path = ?1 OR root_path = ?2 OR real_root_path = ?2
                OR (?3 AND (root_path = ?1 COLLATE NOCASE OR root_path = ?2 COLLATE NOCASE
                    OR real_root_path = ?2 COLLATE NOCASE))
             ORDER BY root_path <> ?1, root_path <> ?2, archived_at IS NOT NULL, created_at, id
             LIMIT 1",
            params![root, canonical, cfg!(windows)],
            decode_registration,
        )
        .optional()?;
    if let Some(previous) = previous {
        if !same_workspace_path(&previous.workspace.real_root_path, Path::new(canonical)) {
            return Err(RuntimeError::Conflict(
                "The registered workspace now resolves to a different directory".to_owned(),
            ));
        }
        return Ok(previous);
    }

    let display_name = Path::new(root)
        .file_name()
        .and_then(|entry| entry.to_str())
        .unwrap_or(root);
    let id = Uuid::new_v4().to_string();
    connection.execute(
        "INSERT INTO workspaces (id, display_name, root_path, real_root_path, created_at)
         VALUES (?1, ?2, ?3, ?4, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
        params![id, display_name, root, canonical],
    )?;
    workspace_registration(connection, &id)
}

pub(crate) fn workspace_registration(
    connection: &Connection,
    id: &str,
) -> Result<WorkspaceRegistration> {
    connection
        .query_row(
            "SELECT id, display_name, root_path, real_root_path, created_at, archived_at
             FROM workspaces WHERE id = ?1",
            [id],
            decode_registration,
        )
        .optional()?
        .ok_or_else(|| RuntimeError::NotFound("Workspace was not found".to_owned()))
}

pub(crate) fn workspace_registrations(
    connection: &Connection,
) -> Result<Vec<WorkspaceRegistration>> {
    let mut query = connection.prepare_cached(
        "SELECT id, display_name, root_path, real_root_path, created_at, archived_at
         FROM workspaces ORDER BY created_at, id",
    )?;
    let rows = query.query_map([], decode_registration)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn workspace_path_text(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| {
        RuntimeError::Input("The workspace path must be representable as UTF-8".to_owned())
    })
}

pub(crate) fn same_workspace_path(left: &Path, right: &Path) -> bool {
    #[cfg(windows)]
    {
        dunce::simplified(left) == dunce::simplified(right)
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

pub(crate) fn is_project_path(path: &Path, profile: &Path) -> bool {
    path.is_absolute()
        && path.parent().is_some()
        && !path.starts_with(profile)
        && !profile.starts_with(path)
}

fn initialize(connection: &mut Connection) -> Result<()> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let application_id: i64 =
        transaction.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let version: i64 = transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if application_id == 0 && version == 0 {
        let existing_objects: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%')",
            [],
            |row| row.get(0),
        )?;
        if existing_objects {
            return Err(RuntimeError::Conflict(
                "This profile uses a legacy database. Use an isolated data directory until the profile has been migrated."
                    .to_owned(),
            ));
        }
        transaction.execute_batch(include_str!("schema.sql"))?;
        crate::goals::prepare_schema(&transaction)?;
        transaction.pragma_update(None, "application_id", APPLICATION_ID)?;
        transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    } else if application_id == APPLICATION_ID && matches!(version, 1 | 2) {
        crate::goals::prepare_schema(&transaction)?;
        transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    } else if application_id != APPLICATION_ID || version != SCHEMA_VERSION {
        return Err(RuntimeError::Conflict(
            "This profile uses an unsupported database format".to_owned(),
        ));
    }
    crate::file_edit::prepare_schema(&transaction)?;
    crate::jobs::prepare_schema(&transaction)?;
    crate::writer_lease::prepare_schema(&transaction)?;
    crate::audit::prepare_schema(&transaction)?;
    transaction.commit()?;
    Ok(())
}

fn decode_workspace(row: &Row<'_>) -> rusqlite::Result<Workspace> {
    Ok(Workspace {
        id: row.get(0)?,
        display_name: row.get(1)?,
        root_path: PathBuf::from(row.get::<_, String>(2)?),
        real_root_path: PathBuf::from(row.get::<_, String>(3)?),
        created_at: row.get(4)?,
    })
}

fn decode_registration(row: &Row<'_>) -> rusqlite::Result<WorkspaceRegistration> {
    Ok(WorkspaceRegistration {
        workspace: decode_workspace(row)?,
        archived_at: row.get(5)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registering_the_same_path_preserves_identity_across_restart() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let first = Store::open(profile.path())?.register_workspace(project.path())?;
        let reopened = Store::open(profile.path())?;

        assert_eq!(reopened.register_workspace(project.path())?, first);
        assert_eq!(reopened.list_workspaces()?, [first]);
        Ok(())
    }

    #[test]
    fn opening_a_legacy_profile_does_not_add_native_tables_or_write_its_version() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let database = profile.path().join(DATABASE_NAME);
        let legacy = Connection::open(&database)?;
        legacy.execute_batch(
            "CREATE TABLE old_settings (name TEXT); INSERT INTO old_settings VALUES ('legacy');",
        )?;
        drop(legacy);
        let original = fs::read(&database)?;

        assert!(matches!(
            Store::open(profile.path()),
            Err(RuntimeError::Conflict(_))
        ));
        assert_eq!(fs::read(&database)?, original);
        Ok(())
    }
}
