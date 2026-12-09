use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use crate::{
    Result, RuntimeError, migration, profiles,
    store::{SCHEMA_VERSION, Store, setting_from, write_setting},
};

const BACKUP_DIRECTORY: &str = "backups";
const MANIFEST_LIMIT: u64 = 16 * 1024;
const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";
pub(super) const ORIGIN: &str = "native_backup_origin_id";

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BackupSummary {
    pub(super) id: String,
    created_at: String,
    reason: Reason,
    size_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    platform: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    arch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data_schema_version: Option<u32>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    host_compatibility: Option<HostCompatibility>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    restore_supported: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Reason {
    Daily,
    Manual,
    PreUpdate,
    PreMigration,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum HostCompatibility {
    SameHost,
    CrossHost,
    LegacyUnknown,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    schema_version: u32,
    database_file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_profile_id: Option<Uuid>,
    #[serde(flatten)]
    summary: BackupSummary,
}

pub(super) fn create(store: &Store) -> Result<BackupSummary> {
    let database = store.connection()?;
    create_from(&database, store.profile_dir())
}

pub(super) fn purge(store: &Store) -> Result<u64> {
    let directory = store.profile_dir().join(BACKUP_DIRECTORY);
    let metadata = match fs::symlink_metadata(&directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error.into()),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(RuntimeError::Conflict(
            "The backup directory cannot be verified".to_owned(),
        ));
    }
    let mut deleted = 0u64;
    for entry in fs::read_dir(&directory)? {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.file_type().is_symlink() {
            return Err(RuntimeError::Conflict(
                "The backup directory contains linked content".to_owned(),
            ));
        }
        if metadata.is_file() {
            deleted += 1;
        }
    }
    fs::remove_dir_all(&directory)?;
    Ok(deleted)
}

pub(super) fn create_from(database: &Connection, profile: &Path) -> Result<BackupSummary> {
    create_with_reason(database, profile, Reason::Manual)
}

pub(super) fn emergency(database: &Connection, profile: &Path) -> Result<BackupSummary> {
    create_with_reason(database, profile, Reason::PreMigration)
}

fn create_with_reason(
    database: &Connection,
    profile: &Path,
    reason: Reason,
) -> Result<BackupSummary> {
    let directory = profile.join(BACKUP_DIRECTORY);
    fs::create_dir_all(&directory)?;
    checked_directory(&directory)?;

    let created_at = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(|_| RuntimeError::Unavailable)?;
    let nonce = Uuid::new_v4().simple().to_string();
    let id = format!(
        "backup-{}-{}",
        created_at.replace([':', '.'], "-"),
        &nonce[..8]
    );
    let native_profile_id = match setting_from(database, ORIGIN)? {
        Some(id) => Uuid::parse_str(&id).map_err(|_| RuntimeError::Unavailable)?,
        None => {
            let id = Uuid::new_v4();
            write_setting(database, ORIGIN, &id.to_string())?;
            id
        }
    };
    let database_file = format!("{id}.sqlite");
    let backup = tempfile::NamedTempFile::new_in(&directory)?;
    let mut copy = Connection::open(backup.path())?;
    migration::snapshot(database, &mut copy)?;
    migration::verify_backup(&copy)?;
    let data_schema_version = copy.pragma_query_value(None, "user_version", |row| row.get(0))?;
    drop(copy);
    backup.as_file().sync_all()?;

    let mut manifest = Manifest {
        schema_version: 1,
        database_file,
        native_profile_id: Some(native_profile_id),
        summary: BackupSummary {
            id,
            created_at,
            reason,
            size_bytes: backup.as_file().metadata()?.len(),
            platform: Some(platform().to_owned()),
            arch: Some(architecture().to_owned()),
            data_schema_version: Some(data_schema_version),
            host_compatibility: None,
            restore_supported: None,
        },
    };
    let mut receipt = tempfile::NamedTempFile::new_in(&directory)?;
    serde_json::to_writer(receipt.as_file_mut(), &manifest)
        .map_err(|_| RuntimeError::Unavailable)?;
    receipt.as_file_mut().write_all(b"\n")?;
    receipt.as_file().sync_all()?;

    // Publication of the manifest is the commit point for discovery.
    backup
        .persist_noclobber(directory.join(&manifest.database_file))
        .map_err(|error| error.error)?;
    receipt
        .persist_noclobber(directory.join(format!("{}.json", manifest.summary.id)))
        .map_err(|error| error.error)?;
    manifest.summary.host_compatibility = Some(HostCompatibility::SameHost);
    manifest.summary.restore_supported = Some(true);
    Ok(manifest.summary)
}

pub(super) fn native_backup_path(store: &Store, id: &str) -> Result<std::path::PathBuf> {
    if !valid_id(id) {
        return Err(RuntimeError::Input("Choose a valid backup ID".to_owned()));
    }
    let directory = store.profile_dir().join(BACKUP_DIRECTORY);
    let missing =
        || RuntimeError::NotFound("Choose a native backup created in this profile".to_owned());
    if !checked_directory(&directory)? {
        return Err(missing());
    }
    let current_profile = store
        .setting(ORIGIN)?
        .and_then(|value| Uuid::parse_str(&value).ok());
    let (_, summary) = read_backup(
        &directory,
        &directory.join(format!("{id}.json")),
        current_profile,
    )
    .ok_or_else(missing)?;
    if summary.restore_supported != Some(true) {
        return Err(missing());
    }
    Ok(directory.join(format!("{id}.sqlite")))
}

pub(super) fn list(store: &Store) -> Result<Vec<BackupSummary>> {
    let profile = store.profile_dir();
    let current_profile = store
        .setting(ORIGIN)?
        .and_then(|value| Uuid::parse_str(&value).ok());
    let mut backups = BTreeMap::new();
    collect_backups(
        &profile.join(BACKUP_DIRECTORY),
        current_profile,
        &mut backups,
    )?;
    if let Some(source) = profiles::prepared_source(profile)? {
        collect_backups(&source.join(BACKUP_DIRECTORY), None, &mut backups)?;
    }
    let mut backups: Vec<_> = backups.into_values().collect();
    backups.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| right.1.id.cmp(&left.1.id))
    });
    Ok(backups.into_iter().map(|(_, summary)| summary).collect())
}

fn collect_backups(
    directory: &Path,
    current_profile: Option<Uuid>,
    backups: &mut BTreeMap<String, (OffsetDateTime, BackupSummary)>,
) -> Result<()> {
    if !checked_directory(directory)? {
        return Ok(());
    }
    for entry in fs::read_dir(directory)? {
        let Ok(entry) = entry else { continue };
        if let Some((created, summary)) = read_backup(directory, &entry.path(), current_profile) {
            backups
                .entry(summary.id.clone())
                .or_insert((created, summary));
        }
    }
    Ok(())
}

fn read_backup(
    directory: &Path,
    path: &Path,
    current_profile: Option<Uuid>,
) -> Option<(OffsetDateTime, BackupSummary)> {
    let id = path.file_stem()?.to_str()?;
    if path.extension()?.to_str()? != "json" || !valid_id(id) {
        return None;
    }
    let metadata = fs::symlink_metadata(path).ok()?;
    if !profiles::is_regular(&metadata) || metadata.len() > MANIFEST_LIMIT {
        return None;
    }
    let mut contents = Vec::new();
    File::open(path)
        .ok()?
        .take(MANIFEST_LIMIT + 1)
        .read_to_end(&mut contents)
        .ok()?;
    if contents.len() as u64 > MANIFEST_LIMIT {
        return None;
    }
    let manifest: Manifest = serde_json::from_slice(&contents).ok()?;
    let mut summary = manifest.summary;
    if manifest.schema_version != 1
        || summary.id != id
        || manifest.database_file != format!("{id}.sqlite")
        || summary
            .platform
            .as_deref()
            .is_some_and(|name| name.trim().is_empty())
        || summary
            .arch
            .as_deref()
            .is_some_and(|name| name.trim().is_empty())
    {
        return None;
    }
    let created = OffsetDateTime::parse(&summary.created_at, &Rfc3339).ok()?;
    let backup = directory.join(manifest.database_file);
    let metadata = fs::symlink_metadata(&backup).ok()?;
    if !profiles::is_regular(&metadata) || metadata.len() != summary.size_bytes {
        return None;
    }
    let mut header = [0; SQLITE_HEADER.len()];
    File::open(backup).ok()?.read_exact(&mut header).ok()?;
    if &header != SQLITE_HEADER {
        return None;
    }
    summary.host_compatibility = Some(
        match (summary.platform.as_deref(), summary.arch.as_deref()) {
            (Some(source), Some(arch)) if source == platform() && arch.trim() == architecture() => {
                HostCompatibility::SameHost
            }
            (Some(_), Some(_)) => HostCompatibility::CrossHost,
            _ => HostCompatibility::LegacyUnknown,
        },
    );
    summary.restore_supported = Some(
        current_profile.is_some()
            && manifest.native_profile_id == current_profile
            && matches!(
                summary.host_compatibility,
                Some(HostCompatibility::SameHost)
            )
            // `backup_restore::open_database` accepts a v2 snapshot and migrates
            // it forward, so discovery must not advertise it as unrestorable.
            && summary
                .data_schema_version
                .is_some_and(|version| i64::from(version) == 2 || i64::from(version) == SCHEMA_VERSION),
    );
    Some((created, summary))
}

fn valid_id(id: &str) -> bool {
    let Some((timestamp, nonce)) = id
        .strip_prefix("backup-")
        .and_then(|id| id.rsplit_once('-'))
    else {
        return false;
    };
    !timestamp.is_empty()
        && timestamp.len() < 64
        && timestamp
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'T' | b'Z' | b'-'))
        && nonce.len() == 8
        && nonce.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn checked_directory(path: &Path) -> Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_dir() || dunce::canonicalize(path)? != path {
        return Err(RuntimeError::Conflict(
            "The profile backup directory could not be verified".to_owned(),
        ));
    }
    Ok(true)
}

fn platform() -> &'static str {
    match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    }
}

fn architecture() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "x86" => "ia32",
        "aarch64" => "arm64",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::{
        desktop_profile,
        store::{DATABASE_NAME, write_setting},
    };

    #[test]
    fn manual_backups_are_reopenable_and_merge_verified_legacy_summaries() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let legacy = fixture.path().join("legacy");
        let legacy_backups = legacy.join(BACKUP_DIRECTORY);
        fs::create_dir_all(&legacy_backups)?;
        let legacy_database = legacy.join(DATABASE_NAME);
        let database = Connection::open(&legacy_database)?;
        database.execute_batch(include_str!(
            "../../../../packages/storage/src/migrations/001_initial.sql"
        ))?;
        database.execute_batch(
            "CREATE TABLE schema_migrations (id TEXT PRIMARY KEY NOT NULL);
             INSERT INTO schema_migrations VALUES ('001_initial');",
        )?;
        write_setting(&database, "example", "legacy-value")?;
        drop(database);
        let original = fs::read(&legacy_database)?;

        let old_id = "backup-2001-01-09T12-15-20-000Z-1234abcd";
        write_legacy_snapshot(
            &legacy_backups,
            &legacy_database,
            old_id,
            json!({
                "createdAt": "2001-01-09T12:15:20.000Z",
                "reason": "daily",
                "platform": "foreign-platform",
                "arch": "x64",
                "dataSchemaVersion": 8,
            }),
        )?;
        let unknown_id = "backup-2001-01-01T01-02-03-000Z-4321abcd";
        write_legacy_snapshot(
            &legacy_backups,
            &legacy_database,
            unknown_id,
            json!({"createdAt": "2001-01-01T01:02:03.000Z", "reason": "pre-migration"}),
        )?;
        let invalid_id = "backup-2001-01-04T01-02-03-000Z-cafe1234";
        write_legacy_snapshot(
            &legacy_backups,
            &legacy_database,
            invalid_id,
            json!({"createdAt": "2001-01-04T01:02:03.000Z", "reason": "manual"}),
        )?;
        fs::write(
            legacy_backups.join(format!("{invalid_id}.sqlite")),
            b"incomplete file",
        )?;
        let previous_manifest = fs::read(legacy_backups.join(format!("{old_id}.json")))?;

        let active = desktop_profile::initialize_isolated(
            &fixture.path().join("native"),
            Some(&legacy),
            None,
        )?;
        let store = Store::open(&active.data_path)?;
        assert!(!active.data_path.join(BACKUP_DIRECTORY).exists());
        let listed = json!(list(&store)?);
        assert_eq!(listed[0]["id"], old_id);
        assert_eq!(listed[0]["hostCompatibility"], "cross_host");
        assert_eq!(listed[0]["dataSchemaVersion"], 8);
        assert_eq!(listed[1]["id"], unknown_id);
        assert_eq!(listed[1]["hostCompatibility"], "legacy_unknown");
        assert_eq!(listed.as_array().unwrap().len(), 2);

        let manual = create(&store)?;
        let backups = list(&store)?;
        assert_eq!(json!(manual), json!(backups[0]));
        assert_eq!(json!(manual)["hostCompatibility"], "same_host");
        let reopened_data = fixture.path().join("verification-copy");
        fs::create_dir(&reopened_data)?;
        let manual_database = active
            .data_path
            .join(BACKUP_DIRECTORY)
            .join(format!("{}.sqlite", manual.id));
        fs::copy(manual_database, reopened_data.join(DATABASE_NAME))?;
        let reopened = Store::open(&reopened_data)?;
        assert_eq!(
            reopened.setting("example")?.as_deref(),
            Some("legacy-value")
        );
        write_setting(&*reopened.connection()?, "example", "verification-only")?;
        assert_eq!(store.setting("example")?.as_deref(), Some("legacy-value"));
        assert_eq!(fs::read(&legacy_database)?, original);
        assert_eq!(
            fs::read(legacy_backups.join(format!("{old_id}.json")))?,
            previous_manifest,
        );
        Ok(())
    }

    #[test]
    fn a_schema_v2_snapshot_is_discovered_as_restorable() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let native = fixture.path().join("native");
        let active = desktop_profile::initialize_isolated(&native, None, None)?;
        let store = Store::open(&active.data_path)?;
        let manual = create(&store)?;

        // `backup_restore` migrates a v2 database forward on open, so a snapshot
        // written before the current schema must still be offered for restore.
        let manifest_path = active
            .data_path
            .join(BACKUP_DIRECTORY)
            .join(format!("{}.json", manual.id));
        let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path)?)
            .map_err(|_| RuntimeError::Unavailable)?;
        manifest["dataSchemaVersion"] = 2.into();
        fs::write(&manifest_path, manifest.to_string())?;

        let listed = json!(list(&store)?);
        assert_eq!(listed[0]["dataSchemaVersion"], 2);
        assert_eq!(listed[0]["restoreSupported"], true);
        assert!(native_backup_path(&store, &manual.id).is_ok());
        Ok(())
    }

    fn write_legacy_snapshot(
        directory: &Path,
        database: &Path,
        id: &str,
        mut metadata: Value,
    ) -> Result<()> {
        let filename = format!("{id}.sqlite");
        let size = fs::copy(database, directory.join(&filename))?;
        metadata["schemaVersion"] = 1.into();
        metadata["id"] = id.into();
        metadata["databaseFile"] = filename.into();
        metadata["sizeBytes"] = size.into();
        fs::write(directory.join(format!("{id}.json")), metadata.to_string())?;
        Ok(())
    }
}
