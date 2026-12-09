use std::{
    fs::{self, File},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
};

use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use uuid::Uuid;

use crate::{
    Result, RuntimeError, migration, profiles,
    store::{APPLICATION_ID, DATABASE_NAME, SCHEMA_VERSION, Store, setting_from, write_setting},
};

use super::backup;

const PENDING: &str = "native-restore-pending.json";
const REJECTED: &str = "native-restore-pending.rejected.json";
const APPLIED: &str = "native_completed_backup_restore";
const MARKER_LIMIT: u64 = 4096;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BackupChoice {
    pub(super) backup_id: String,
    pub(super) sha256: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PendingRestore {
    schema_version: u8,
    id: Uuid,
    backup_id: String,
    sha256: String,
}

pub(super) fn inspect(store: &Store, backup_id: String) -> Result<BackupChoice> {
    reject_pending(store.profile_dir())?;
    let profile_id = current_origin(store)?;
    let backup = backup::native_backup_path(store, &backup_id)?;
    let sha256 = digest(&mut open_regular(&backup)?)?;
    let database = open_database(&backup, true)?;
    verify_source(&database, &profile_id)?;
    Ok(BackupChoice { backup_id, sha256 })
}

pub(super) fn schedule(
    store: &Store,
    backup_id: String,
    expected_sha256: &str,
    user_confirmed: bool,
) -> Result<()> {
    if !user_confirmed || !valid_digest(expected_sha256) {
        return Err(RuntimeError::Denied(
            "Confirm the backup restore before scheduling it".to_owned(),
        ));
    }
    reject_pending(store.profile_dir())?;
    let profile_id = current_origin(store)?;
    let path = backup::native_backup_path(store, &backup_id)?;
    let mut input = open_regular(&path)?;
    let mut staged = NamedTempFile::new_in(store.profile_dir())?;
    io::copy(&mut input, staged.as_file_mut())?;
    staged.as_file().sync_all()?;
    let observed = digest(staged.as_file_mut())?;
    if observed != expected_sha256 {
        return Err(RuntimeError::Conflict(
            "The backup changed before it could be scheduled".to_owned(),
        ));
    }
    let id = Uuid::new_v4();
    {
        let mut database = open_database(staged.path(), false)?;
        verify_source(&database, &profile_id)?;
        let changed = database.transaction()?;
        crate::goals::prepare_schema(&changed)?;
        changed.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        changed.execute("DELETE FROM native_approvals", [])?;
        if has_native_writer_tables(&changed)? {
            // Expired ownership is not authority to revive a historical token.
            // Keep the generation history but revoke snapshot credentials.
            changed.execute(
                "UPDATE native_writer_leases SET lease_id=NULL,token_hash=NULL,
                 owner_client=NULL,owner_session=NULL,expires_ms=0,activity_ms=0
                 WHERE lease_id IS NOT NULL",
                [],
            )?;
        }
        write_setting(&changed, super::TUNNEL_DESIRED, "stopped")?;
        write_setting(&changed, APPLIED, &id.to_string())?;
        changed.commit()?;
        migration::verify_backup(&database)?;
    }
    staged.as_file().sync_all()?;
    let restore = PendingRestore {
        schema_version: 1,
        id,
        backup_id,
        sha256: digest(staged.as_file_mut())?,
    };
    let mut marker = NamedTempFile::new_in(store.profile_dir())?;
    serde_json::to_writer(marker.as_file_mut(), &restore).map_err(|_| invalid_marker())?;
    marker.as_file_mut().write_all(b"\n")?;
    marker.as_file().sync_all()?;
    let source = stage_path(store.profile_dir(), id);
    staged
        .persist_noclobber(&source)
        .map_err(|error| error.error)?;
    if let Err(error) = marker.persist_noclobber(store.profile_dir().join(PENDING)) {
        let _ = fs::remove_file(source);
        return Err(error.error.into());
    }
    Ok(())
}

pub(super) fn apply_pending(profile: &Path) -> Result<()> {
    let marker = profile.join(PENDING);
    let restore = match pending(&marker) {
        Ok(Some(restore)) => restore,
        Ok(None) => return Ok(()),
        // A marker that cannot be read or parsed can never become valid, and
        // leaving it in place would block every future inspect()/schedule().
        Err(error) if unsalvageable(&error) => return quarantine(profile),
        Err(error) => return Err(error),
    };
    // The profile owner lock does not cover independent Engineering CLI
    // processes. Hold the same exclusive fence used by application updates.
    let _mutation = crate::writer_lease::MutationGate::new(profile).block_for_update()?;
    let database_path = profile.join(DATABASE_NAME);
    let mut live = open_database(&database_path, false)?;
    let id = restore.id.to_string();
    let applied = setting_from(&live, APPLIED)?.as_deref() == Some(id.as_str());
    let staged_path = if applied {
        stage_path(profile, restore.id)
    } else {
        // Active goals, jobs and writers can settle, so their conflict keeps the
        // marker for the next start instead of discarding the scheduled restore.
        ensure_quiescent(&live)?;
        let (staged_path, snapshot) = match verified_staged(profile, &live, &restore) {
            Ok(verified) => verified,
            // The staged copy is a fixed property of the files on disk; a copy
            // that is missing, changed or foreign never becomes applicable.
            Err(error) if unsalvageable(&error) => return quarantine(profile),
            Err(error) => return Err(error),
        };
        let candidate = NamedTempFile::new_in(profile)?;
        let mut target = Connection::open(candidate.path())?;
        migration::snapshot(&snapshot, &mut target)?;
        migration::verify_backup(&target)?;
        // The OS credential store is outside SQLite and may have changed since
        // the backup. The watcher token locator must keep pointing at the live
        // credential, not at one the snapshot no longer has.
        let settings = target.transaction()?;
        for key in [
            crate::tunnel_credentials::ID,
            "native_openai_tunnel_key",
            crate::watcher::TOKEN_SETTING,
        ] {
            if let Some(value) = setting_from(&live, key)? {
                write_setting(&settings, key, &value)?;
            } else {
                settings.execute("DELETE FROM settings WHERE key = ?1", [key])?;
            }
        }
        settings.commit()?;
        backup::emergency(&live, profile)?;
        migration::snapshot(&target, &mut live)?;
        if setting_from(&live, APPLIED)?.as_deref() != Some(id.as_str()) {
            return Err(invalid_marker());
        }
        staged_path
    };
    match fs::remove_file(&staged_path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    fs::remove_file(marker)?;
    Ok(())
}

/// Verifies the staged copy against the scheduled restore.
///
/// Returns the staged path with its verified snapshot so `apply_pending` has a
/// single place that decides when the staged file and the marker are removed.
fn verified_staged(
    profile: &Path,
    live: &Connection,
    restore: &PendingRestore,
) -> Result<(PathBuf, Connection)> {
    let staged_path = stage_path(profile, restore.id);
    if digest(&mut open_regular(&staged_path)?)? != restore.sha256 {
        return Err(invalid_marker());
    }
    let id = restore.id.to_string();
    let profile_id = setting_from(live, backup::ORIGIN)?.ok_or_else(invalid_marker)?;
    let snapshot = open_database(&staged_path, true)?;
    verify_source(&snapshot, &profile_id)?;
    if setting_from(&snapshot, APPLIED)?.as_deref() != Some(id.as_str()) {
        return Err(invalid_marker());
    }
    Ok((staged_path, snapshot))
}

fn current_origin(store: &Store) -> Result<String> {
    let database = store.connection()?;
    ensure_quiescent(&database)?;
    setting_from(&database, backup::ORIGIN)?.ok_or_else(|| {
        RuntimeError::NotFound("Choose a native backup created in this profile".to_owned())
    })
}

fn verify_source(database: &Connection, profile_id: &str) -> Result<()> {
    if setting_from(database, backup::ORIGIN)?.as_deref() != Some(profile_id) {
        return Err(RuntimeError::Conflict(
            "The backup belongs to another native profile".to_owned(),
        ));
    }
    ensure_quiescent(database)?;
    let report: String = database.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
    if report != "ok" {
        return Err(RuntimeError::Conflict(
            "The backup database failed its integrity check".to_owned(),
        ));
    }
    Ok(())
}

fn has_native_writer_tables(database: &Connection) -> Result<bool> {
    let count: i64 = database.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE type='table'
         AND name IN ('native_writer_leases','native_writer_calls')",
        [],
        |row| row.get(0),
    )?;
    match count {
        0 => Ok(false), // Older native snapshots did not have either table.
        2 => Ok(true),
        _ => Err(RuntimeError::Conflict(
            "The backup has an incomplete native writer schema".to_owned(),
        )),
    }
}

fn ensure_quiescent(database: &Connection) -> Result<()> {
    let running: bool = database.query_row(
        "SELECT EXISTS(SELECT 1 FROM goals WHERE status = 'active')
         OR EXISTS(SELECT 1 FROM native_engineering_jobs
                   WHERE state IN ('submitting', 'running', 'unknown'))",
        [],
        |row| row.get(0),
    )?;
    let has_continuations: bool = database.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table'
            AND name = 'goal_scheduled_continuations')",
        [],
        |row| row.get(0),
    )?;
    let scheduled = has_continuations && database.query_row(
        "SELECT EXISTS(SELECT 1 FROM goal_scheduled_continuations
            WHERE status NOT IN ('create_failed','claimed','terminal_noop','superseded','cancelled'))",
        [],
        |row| row.get(0),
    )?;
    let has_legacy_writer: bool = database.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table'
            AND name = 'goal_fenced_mutation_calls')",
        [],
        |row| row.get(0),
    )?;
    let legacy_writer = has_legacy_writer
        && database.query_row(
            "SELECT EXISTS(SELECT 1 FROM goal_fenced_mutation_calls WHERE completed_at IS NULL)",
            [],
            |row| row.get(0),
        )?;
    let native_writer = has_native_writer_tables(database)?
        && crate::writer_lease::blocks_profile_update(database)?;
    if running || scheduled || legacy_writer || native_writer {
        return Err(RuntimeError::Conflict(
            "This database has active goals, scheduled continuations, writers or unresolved jobs"
                .to_owned(),
        ));
    }
    Ok(())
}

fn open_database(path: &Path, read_only: bool) -> Result<Connection> {
    open_regular(path)?;
    let flags = if read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    };
    let database = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    database.pragma_update(None, "trusted_schema", "OFF")?;
    if database.pragma_query_value(None, "application_id", |row| row.get::<_, i64>(0))?
        != APPLICATION_ID
        || !matches!(
            database.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))?,
            2 | SCHEMA_VERSION
        )
    {
        return Err(RuntimeError::Conflict(
            "The backup belongs to another database format".to_owned(),
        ));
    }
    crate::goals::configure_connection(&database)?;
    Ok(database)
}

fn open_regular(path: &Path) -> Result<File> {
    let metadata = fs::symlink_metadata(path)?;
    if !profiles::is_regular(&metadata) || dunce::canonicalize(path)? != path {
        return Err(invalid_marker());
    }
    Ok(File::open(path)?)
}

fn digest(file: &mut File) -> Result<String> {
    file.rewind()?;
    let mut sha = Sha256::new();
    let mut bytes = [0u8; 32 * 1024];
    loop {
        let count = file.read(&mut bytes)?;
        if count == 0 {
            break;
        }
        sha.update(&bytes[..count]);
    }
    Ok(hex::encode(sha.finalize()))
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn reject_pending(profile: &Path) -> Result<()> {
    let marker = profile.join(PENDING);
    let restore = match pending(&marker) {
        Ok(Some(restore)) => restore,
        Ok(None) => return Ok(()),
        // An unreadable marker can never be applied, so it must not block new
        // restores for the lifetime of the profile.
        Err(error) if unsalvageable(&error) => return quarantine(profile),
        Err(error) => return Err(error),
    };
    match fs::symlink_metadata(stage_path(profile, restore.id)) {
        Ok(_) => Err(RuntimeError::Conflict(
            "A backup restore is already scheduled".to_owned(),
        )),
        // Without its staged copy the marker is only a permanent lock.
        Err(error) if error.kind() == io::ErrorKind::NotFound => quarantine(profile),
        Err(error) => Err(error.into()),
    }
}

/// Moves an unusable pending marker aside instead of leaving it in place.
///
/// The marker is kept next to the profile as evidence, but no longer blocks
/// `inspect()` or `schedule()`. A previously quarantined marker is replaced so
/// repeated rejections stay deterministic on Windows, where renaming onto an
/// existing file fails.
fn quarantine(profile: &Path) -> Result<()> {
    let rejected = profile.join(REJECTED);
    match fs::remove_file(&rejected) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    match fs::rename(profile.join(PENDING), &rejected) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Reports whether a failure can never be repaired by a later startup.
///
/// `ensure_quiescent` and the mutation gate report conflicts that settle once
/// goals, jobs and writers finish, so callers check them before reaching this
/// predicate. Everything else this module can observe about a staged restore is
/// a fixed property of the bytes on disk.
fn unsalvageable(error: &RuntimeError) -> bool {
    match error {
        RuntimeError::Conflict(_) => true,
        RuntimeError::Io(error) => error.kind() == io::ErrorKind::NotFound,
        _ => false,
    }
}

fn pending(marker: &Path) -> Result<Option<PendingRestore>> {
    let metadata = match fs::symlink_metadata(marker) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !profiles::is_regular(&metadata) || metadata.len() > MARKER_LIMIT {
        return Err(invalid_marker());
    }
    let mut contents = Vec::new();
    open_regular(marker)?
        .take(MARKER_LIMIT + 1)
        .read_to_end(&mut contents)?;
    if contents.len() as u64 > MARKER_LIMIT {
        return Err(invalid_marker());
    }
    let restore: PendingRestore =
        serde_json::from_slice(&contents).map_err(|_| invalid_marker())?;
    if restore.schema_version != 1 || !valid_digest(&restore.sha256) || restore.id.is_nil() {
        return Err(invalid_marker());
    }
    Ok(Some(restore))
}

fn stage_path(profile: &Path, id: Uuid) -> PathBuf {
    profile.join(format!("native-restore-{}.sqlite", id.simple()))
}

fn invalid_marker() -> RuntimeError {
    RuntimeError::Conflict("The scheduled backup restore could not be verified".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::ProfileHost;

    #[test]
    fn applies_a_confirmed_restore_once_and_keeps_the_previous_database() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let profile = dunce::canonicalize(fixture.path())?;
        let host = ProfileHost::open(&profile)?;
        {
            let database = host.state.connection()?;
            write_setting(&database, "restore-fixture", "in backup")?;
            write_setting(&database, crate::tunnel_credentials::ID, "backup-identity")?;
        }
        let backup = backup::create(&host.state)?;
        {
            let database = host.state.connection()?;
            write_setting(&database, "restore-fixture", "after backup")?;
            write_setting(&database, crate::tunnel_credentials::ID, "current-identity")?;
            // The watcher credential itself lives in the OS store; the setting
            // only locates it, and the snapshot predates this token.
            write_setting(
                &database,
                crate::watcher::TOKEN_SETTING,
                "current-watcher-locator",
            )?;
        }
        let choice = inspect(&host.state, backup.id.clone())?;
        assert!(matches!(
            schedule(&host.state, backup.id.clone(), &choice.sha256, false),
            Err(RuntimeError::Denied(_))
        ));
        assert!(matches!(
            schedule(&host.state, backup.id.clone(), &"0".repeat(64), true),
            Err(RuntimeError::Conflict(_))
        ));
        schedule(&host.state, backup.id, &choice.sha256, true)?;
        assert_eq!(
            host.state.setting("restore-fixture")?.as_deref(),
            Some("after backup")
        );
        let receipt = fs::read(profile.join(PENDING))?;
        drop(host);

        let host = ProfileHost::open(&profile)?;
        assert!(host.backup_restore_error.is_none());
        assert_eq!(
            host.state.setting("restore-fixture")?.as_deref(),
            Some("in backup")
        );
        assert_eq!(
            host.state
                .setting(crate::tunnel_credentials::ID)?
                .as_deref(),
            Some("current-identity")
        );
        // Restoring the snapshot must not revive a watcher token locator that
        // no longer matches the credential in the OS store.
        assert_eq!(
            host.state
                .setting(crate::watcher::TOKEN_SETTING)?
                .as_deref(),
            Some("current-watcher-locator")
        );
        let recovery = backup::list(&host.state)?
            .into_iter()
            .find(|value| {
                serde_json::to_value(value)
                    .is_ok_and(|summary| summary["reason"] == "pre-migration")
            })
            .expect("the previous database has a recovery snapshot");
        let previous = open_database(
            &backup::native_backup_path(&host.state, &recovery.id)?,
            true,
        )?;
        assert_eq!(
            setting_from(&previous, "restore-fixture")?.as_deref(),
            Some("after backup")
        );
        assert!(!profile.join(PENDING).exists());
        {
            let database = host.state.connection()?;
            write_setting(&database, "restore-fixture", "after restore")?;
        }
        // Simulate restarting after SQLite committed and before pending-marker cleanup finished.
        fs::write(profile.join(PENDING), receipt)?;
        drop(host);
        let host = ProfileHost::open(&profile)?;
        assert!(host.backup_restore_error.is_none());
        assert!(!profile.join(PENDING).exists());
        assert_eq!(
            host.state.setting("restore-fixture")?.as_deref(),
            Some("after restore")
        );
        Ok(())
    }

    #[test]
    fn backup_restore_does_not_discard_unsettled_writer_or_revive_expired_token() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let profile = dunce::canonicalize(fixture.path())?;
        let host = ProfileHost::open(&profile)?;
        let workspace = host.state.register_workspace(project.path())?.id;
        let proof: crate::writer_lease::Proof = serde_json::from_value(
            crate::writer_lease::acquire(&host.state, &workspace, "client", "session", 60, false)?,
        )
        .unwrap();
        let call = Uuid::new_v4();
        let generation = crate::writer_lease::begin(
            &host.state,
            &workspace,
            "client",
            "session",
            call,
            Some(&proof),
        )?;
        host.state
            .connection()?
            .execute("UPDATE native_writer_leases SET expires_ms=0", [])?;
        let unsafe_backup = backup::create(&host.state)?;
        assert!(matches!(
            inspect(&host.state, unsafe_backup.id.clone()),
            Err(RuntimeError::Conflict(_))
        ));
        crate::writer_lease::settle(
            &host.state,
            &workspace,
            "client",
            "session",
            call,
            generation,
        )?;
        // An old snapshot containing an unresolved call also remains ineligible.
        assert!(matches!(
            inspect(&host.state, unsafe_backup.id),
            Err(RuntimeError::Conflict(_))
        ));
        let safe_backup = backup::create(&host.state)?;
        let choice = inspect(&host.state, safe_backup.id.clone())?;
        schedule(&host.state, safe_backup.id, &choice.sha256, true)?;
        let permit = host.state.mutation_gate.enter(&workspace)?;
        drop(host);
        assert!(apply_pending(&profile).is_err());
        drop(permit);
        let host = ProfileHost::open(&profile)?;
        assert!(host.backup_restore_error.is_none());
        assert!(
            crate::writer_lease::renew(&host.state, &workspace, "client", "session", &proof, 60)
                .is_err()
        );
        assert_eq!(
            crate::writer_lease::status(&host.state, &workspace)?["state"],
            "unleased"
        );
        Ok(())
    }

    #[test]
    fn changed_staging_is_quarantined_so_future_restores_still_work() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let profile = dunce::canonicalize(fixture.path())?;
        let host = ProfileHost::open(&profile)?;
        let backup = backup::create(&host.state)?;
        let choice = inspect(&host.state, backup.id.clone())?;
        schedule(&host.state, backup.id.clone(), &choice.sha256, true)?;
        let restore = pending(&profile.join(PENDING))?.unwrap();
        drop(host);
        fs::OpenOptions::new()
            .append(true)
            .open(stage_path(&profile, restore.id))?
            .write_all(b"changed")?;

        let host = ProfileHost::open(&profile)?;
        // A staged copy that no longer matches its marker can never be applied.
        // Leaving the marker behind used to fail every later start and made
        // reject_pending() refuse every future restore.
        assert!(host.backup_restore_error.is_none());
        assert!(host.state.setting(APPLIED)?.is_none());
        assert!(!profile.join(PENDING).exists());
        assert!(profile.join(REJECTED).exists());
        let choice = inspect(&host.state, backup.id.clone())?;
        schedule(&host.state, backup.id, &choice.sha256, true)?;
        drop(host);

        let host = ProfileHost::open(&profile)?;
        assert!(host.backup_restore_error.is_none());
        assert!(host.state.setting(APPLIED)?.is_some());
        assert!(!profile.join(PENDING).exists());
        Ok(())
    }

    #[test]
    fn a_staged_copy_removed_while_running_is_quarantined_before_the_next_restore() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let profile = dunce::canonicalize(fixture.path())?;
        let host = ProfileHost::open(&profile)?;
        let backup = backup::create(&host.state)?;
        let choice = inspect(&host.state, backup.id.clone())?;
        schedule(&host.state, backup.id.clone(), &choice.sha256, true)?;
        let restore = pending(&profile.join(PENDING))?.unwrap();
        fs::remove_file(stage_path(&profile, restore.id))?;

        // `inspect`/`schedule` run on a live host, so they must not report
        // "already scheduled" forever for a marker whose staged copy is gone.
        let choice = inspect(&host.state, backup.id.clone())?;
        schedule(&host.state, backup.id, &choice.sha256, true)?;
        assert!(profile.join(REJECTED).exists());
        Ok(())
    }

    #[test]
    fn a_corrupt_pending_marker_is_quarantined_and_does_not_block_restores() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let profile = dunce::canonicalize(fixture.path())?;
        let host = ProfileHost::open(&profile)?;
        let backup = backup::create(&host.state)?;
        drop(host);
        fs::write(profile.join(PENDING), b"{not json")?;

        let host = ProfileHost::open(&profile)?;
        assert!(host.backup_restore_error.is_none());
        assert!(!profile.join(PENDING).exists());
        assert_eq!(fs::read(profile.join(REJECTED))?, b"{not json");
        let choice = inspect(&host.state, backup.id.clone())?;
        schedule(&host.state, backup.id, &choice.sha256, true)?;
        Ok(())
    }

    #[test]
    fn a_missing_staged_copy_is_quarantined_and_does_not_block_restores() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let profile = dunce::canonicalize(fixture.path())?;
        let host = ProfileHost::open(&profile)?;
        let backup = backup::create(&host.state)?;
        let choice = inspect(&host.state, backup.id.clone())?;
        schedule(&host.state, backup.id.clone(), &choice.sha256, true)?;
        let restore = pending(&profile.join(PENDING))?.unwrap();
        drop(host);
        fs::remove_file(stage_path(&profile, restore.id))?;

        let host = ProfileHost::open(&profile)?;
        assert!(host.backup_restore_error.is_none());
        assert!(host.state.setting(APPLIED)?.is_none());
        assert!(!profile.join(PENDING).exists());
        assert!(profile.join(REJECTED).exists());
        let choice = inspect(&host.state, backup.id.clone())?;
        schedule(&host.state, backup.id, &choice.sha256, true)?;
        Ok(())
    }
}
