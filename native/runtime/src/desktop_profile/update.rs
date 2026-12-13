#[cfg(any(windows, target_os = "linux"))]
use super::POINTER_LIMIT;
#[cfg(any(windows, test))]
use super::read_portable_active;
use super::{
    ActiveProfile, POINTER, PROFILE_HOST_LOCK, invalid_pointer, lock_profile_host,
    lock_profile_preparation, read_active, validate_active,
};
#[cfg(any(windows, test))]
use super::{PortableMigrationStatus, PortableProfileImportResult};
use crate::{
    Result, RuntimeError, migration,
    profile_ipc::RUNTIME_MARKER,
    profiles::{self, ProfileFlavor, is_regular},
    store::{DATABASE_NAME, Store},
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tempfile::NamedTempFile;

const UPDATE_PROFILE: &str = "app-update-profile.json";
/// The STDIO broker drains live calls for a bounded time before it releases
/// `profile-host.lock`. An updater that gives up on the first refusal turns an
/// ordinary clean shutdown — the one that precedes every in-app update — into
/// a hard "profile is locked" failure.
const PROFILE_HOST_WAIT: Duration = Duration::from_secs(15);
const PROFILE_HOST_RETRY: Duration = Duration::from_millis(100);
const PORTABLE_MIGRATION_RECORD: &str = "portable-migration.json";
const PREPARED_RECEIPT_LIMIT: u64 = 64 * 1024;
const PORTABLE_MIGRATION_LIMIT: u64 = 16 * 1024;

/// The old profile stays selected and exclusively held while the new binary
/// starts with a copy. A failed launch cannot migrate the old profile in place.
pub struct AppUpdateProfile {
    root: PathBuf,
    original: ActiveProfile,
    candidate: ActiveProfile,
    _original_owner: File,
}

impl AppUpdateProfile {
    pub fn prepare(root: &Path) -> Result<Self> {
        let root = dunce::canonicalize(root)?;
        let _preparation = lock_profile_preparation(&root)?;
        let original = read_active(&root)?.ok_or_else(invalid_pointer)?;
        let owner = lock_profile_host_waiting(&original.data_path)?;
        let previous_generation = original.data_path.parent().ok_or_else(invalid_pointer)?;
        let staging = tempfile::Builder::new()
            .prefix("profile-")
            .tempdir_in(&root)?;
        let candidate_data = staging.path().join("data");
        copy_generation(previous_generation, staging.path(), &original.data_path)?;
        copy_database(&original.data_path, &candidate_data)?;
        let candidate_receipt = original
            .upgrade_receipt
            .as_ref()
            .map(|receipt| translate_receipt(receipt, previous_generation, staging.path()))
            .transpose()?;
        let candidate = ActiveProfile {
            data_path: candidate_data,
            source: original.source.clone(),
            upgrade_receipt: candidate_receipt,
        };
        validate_active(&root, &candidate)?;
        write_record(staging.path(), UPDATE_PROFILE, &candidate, false)?;
        let _ = staging.keep();
        Ok(Self {
            root,
            original,
            candidate,
            _original_owner: owner,
        })
    }

    pub fn candidate_path(&self) -> &Path {
        &self.candidate.data_path
    }

    pub fn promote(self) -> Result<()> {
        let _lock = lock_profile_preparation(&self.root)?;
        if read_active(&self.root)?.as_ref() != Some(&self.original) {
            return Err(RuntimeError::Conflict(
                "The active profile changed during the app update".to_owned(),
            ));
        }
        validate_active(&self.root, &self.candidate)?;
        write_record(&self.root, POINTER, &self.candidate, true)
    }
}

/// Take the outgoing profile owner's lock, giving a clean shutdown time to
/// finish its drain first.
///
/// Only `ProfileLocked` is retried: an IO or permission error means the lock
/// itself is unusable and waiting cannot fix it.
fn lock_profile_host_waiting(data: &Path) -> Result<File> {
    let deadline = Instant::now() + PROFILE_HOST_WAIT;
    loop {
        match lock_profile_host(data) {
            Ok(owner) => return Ok(owner),
            Err(RuntimeError::ProfileLocked) if Instant::now() < deadline => {
                std::thread::sleep(PROFILE_HOST_RETRY);
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(any(windows, test))]
#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PortableMigrationRecord {
    #[serde(default)]
    prompt_dismissed: bool,
    #[serde(default)]
    prior_portable_data: bool,
}

#[cfg(any(windows, test))]
fn verify_portable_root(root: &Path) -> Result<PathBuf> {
    if !root.is_absolute() {
        return Err(invalid_pointer());
    }
    let root = dunce::canonicalize(root)?;
    if root
        .file_name()
        .is_none_or(|name| !name.eq_ignore_ascii_case("lnwjud-portable"))
    {
        return Err(invalid_pointer());
    }
    #[cfg(windows)]
    let valid_layout = crate::windows_deploy::portable_layout(&root)?;
    #[cfg(not(windows))]
    let valid_layout = {
        let marker = root.join("portable-layout.txt");
        is_regular(&fs::symlink_metadata(&marker)?) && fs::read(&marker)? == b"lnwjud-portable-v1"
    };
    if !valid_layout {
        return Err(invalid_pointer());
    }
    Ok(root)
}

#[cfg(any(windows, test))]
fn read_portable_migration_record(profiles: &Path) -> Result<PortableMigrationRecord> {
    let path = profiles.join(PORTABLE_MIGRATION_RECORD);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(PortableMigrationRecord::default());
        }
        Err(error) => return Err(error.into()),
    };
    if !is_regular(&metadata) || metadata.len() > PORTABLE_MIGRATION_LIMIT {
        return Err(invalid_pointer());
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(PORTABLE_MIGRATION_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > PORTABLE_MIGRATION_LIMIT {
        return Err(invalid_pointer());
    }
    serde_json::from_slice(&bytes).map_err(|_| invalid_pointer())
}

#[cfg(any(windows, test))]
fn write_portable_migration_record(
    profiles: &Path,
    record: &PortableMigrationRecord,
) -> Result<()> {
    let mut staged = NamedTempFile::new_in(profiles)?;
    serde_json::to_writer(staged.as_file_mut(), record).map_err(|_| invalid_pointer())?;
    staged.as_file_mut().write_all(b"\n")?;
    staged.as_file().sync_all()?;
    staged
        .persist(profiles.join(PORTABLE_MIGRATION_RECORD))
        .map_err(|error| error.error)?;
    Ok(())
}

#[cfg(any(windows, test))]
pub fn initialize_windows_portable(root: &Path) -> Result<ActiveProfile> {
    let root = verify_portable_root(root)?;
    let profiles = root.join("profiles");
    fs::create_dir_all(&profiles)?;
    if dunce::canonicalize(&profiles)? != profiles {
        return Err(invalid_pointer());
    }
    let _preparation = lock_profile_preparation(&profiles)?;
    if let Some(selected) = read_portable_active(&profiles)? {
        return Ok(selected);
    }
    if let Some(selected) = super::recover_missing_pointer(&profiles, None)? {
        return Ok(selected);
    }

    let staging = tempfile::Builder::new()
        .prefix("profile-")
        .tempdir_in(&profiles)?;
    let candidate_data = staging.path().join("data");
    fs::create_dir(&candidate_data)?;
    let previous = root.join("data");
    let mut had_prior_database = false;
    if previous.try_exists()? {
        if dunce::canonicalize(&previous)? != previous {
            return Err(invalid_pointer());
        }
        let _owner = lock_profile_host(&previous)?;
        copy_generation(&previous, &candidate_data, &previous)?;
        if previous.join(DATABASE_NAME).try_exists()? {
            had_prior_database = true;
            copy_database(&previous, &candidate_data)?;
        }
    }
    // Initialize an empty database and verify that a copied profile can open
    // before making either launcher select the new generation.
    drop(Store::open(&candidate_data)?);
    let active = ActiveProfile {
        data_path: candidate_data,
        source: None,
        upgrade_receipt: None,
    };
    validate_active(&profiles, &active)?;
    write_record(&profiles, POINTER, &active, false)?;
    if had_prior_database {
        let mut record = read_portable_migration_record(&profiles)?;
        record.prior_portable_data = true;
        write_portable_migration_record(&profiles, &record)?;
    }
    let _ = staging.keep();
    Ok(active)
}

#[cfg(any(windows, test))]
pub fn portable_migration_status(root: &Path) -> Result<PortableMigrationStatus> {
    let native_setup_root = super::default_root().ok();
    let search_paths = profiles::standard_legacy_search_paths();
    portable_migration_status_with(root, native_setup_root.as_deref(), &search_paths)
}

#[cfg(any(windows, test))]
pub(crate) fn portable_migration_status_with(
    root: &Path,
    native_setup_root: Option<&Path>,
    search_paths: &[PathBuf],
) -> Result<PortableMigrationStatus> {
    let root = verify_portable_root(root)?;
    let profiles_dir = root.join("profiles");
    let active = read_portable_active(&profiles_dir)?.ok_or_else(invalid_pointer)?;
    let record = read_portable_migration_record(&profiles_dir)?;
    let current =
        profiles::inspect_profile_summary(&active.data_path, ProfileFlavor::NativeSetup, true)?
            .ok_or_else(invalid_pointer)?;
    let candidates = profiles::discover_existing_installed_profiles_with(
        &root,
        native_setup_root,
        search_paths,
    )?;
    Ok(PortableMigrationStatus {
        is_portable: true,
        prompt_dismissed: record.prompt_dismissed,
        already_imported: active.source.is_some() || record.prior_portable_data,
        current_workspace_count: current.workspace_count,
        current_settings_count: current.settings_count,
        candidates,
    })
}

#[cfg(any(windows, test))]
pub fn dismiss_portable_migration_prompt(root: &Path) -> Result<bool> {
    let root = verify_portable_root(root)?;
    let profiles_dir = root.join("profiles");
    if !profiles_dir.is_dir() || dunce::canonicalize(&profiles_dir)? != profiles_dir {
        return Err(invalid_pointer());
    }
    let _preparation = lock_profile_preparation(&profiles_dir)?;
    let mut record = read_portable_migration_record(&profiles_dir)?;
    record.prompt_dismissed = true;
    write_portable_migration_record(&profiles_dir, &record)?;
    Ok(true)
}

#[cfg(any(windows, test))]
pub struct StagedPortableImport {
    profiles_dir: PathBuf,
    staging_dir: PathBuf,
    candidate: ActiveProfile,
    source_path: PathBuf,
    workspace_count: usize,
    settings_count: usize,
    committed: bool,
}

#[cfg(any(windows, test))]
impl StagedPortableImport {
    pub fn commit(mut self) -> Result<PortableProfileImportResult> {
        let _preparation = lock_profile_preparation(&self.profiles_dir)?;
        validate_active(&self.profiles_dir, &self.candidate)?;
        write_record(&self.profiles_dir, POINTER, &self.candidate, true)?;
        let mut record = read_portable_migration_record(&self.profiles_dir)?;
        record.prompt_dismissed = true;
        write_portable_migration_record(&self.profiles_dir, &record)?;
        self.committed = true;
        Ok(PortableProfileImportResult {
            imported: true,
            source_path: self.source_path.clone(),
            workspace_count: self.workspace_count,
            settings_count: self.settings_count,
        })
    }
}

#[cfg(any(windows, test))]
impl Drop for StagedPortableImport {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_dir_all(&self.staging_dir);
        }
    }
}

#[cfg(any(windows, test))]
pub fn stage_portable_profile_import(
    root: &Path,
    source_path: &Path,
    legacy_tunnel: Option<&Path>,
) -> Result<StagedPortableImport> {
    let default_tunnel = legacy_tunnel
        .map(Path::to_path_buf)
        .or_else(|| profiles::default_legacy_tunnel_dir().filter(|path| path.is_dir()));
    stage_portable_profile_import_with(root, source_path, default_tunnel.as_deref())
}

#[cfg(any(windows, test))]
pub(crate) fn stage_portable_profile_import_with(
    root: &Path,
    source_path: &Path,
    legacy_tunnel: Option<&Path>,
) -> Result<StagedPortableImport> {
    let root = verify_portable_root(root)?;
    let profiles_dir = root.join("profiles");
    if !profiles_dir.is_dir() || dunce::canonicalize(&profiles_dir)? != profiles_dir {
        return Err(invalid_pointer());
    }
    if !source_path.is_absolute() {
        return Err(RuntimeError::Input(
            "Select an absolute installation profile directory to import".to_owned(),
        ));
    }
    let canonical_source = dunce::canonicalize(source_path)?;
    if canonical_source.starts_with(&root) {
        return Err(RuntimeError::Input(
            "Select an existing installation profile outside this Portable folder".to_owned(),
        ));
    }
    let Some(summary) =
        profiles::inspect_profile_summary(&canonical_source, ProfileFlavor::Legacy5x, true)?
    else {
        return Err(RuntimeError::NotFound(
            "The selected installation profile database was not found".to_owned(),
        ));
    };
    if !summary.recognized {
        return Err(RuntimeError::Conflict(
            "The selected profile could not be verified. Its original files were not modified."
                .to_owned(),
        ));
    }

    match summary.flavor {
        ProfileFlavor::Legacy5x => {
            let prepared =
                profiles::stage_legacy_profile(&canonical_source, &profiles_dir, legacy_tunnel)?;
            let staging_dir = prepared
                .prepared_data_path
                .parent()
                .ok_or_else(invalid_pointer)?
                .to_path_buf();
            let receipt = staging_dir.join("prepared.json");
            let candidate = ActiveProfile {
                data_path: prepared.prepared_data_path,
                source: Some(prepared.source_data_path.clone()),
                upgrade_receipt: Some(receipt),
            };
            validate_active(&profiles_dir, &candidate)?;
            Ok(StagedPortableImport {
                profiles_dir,
                staging_dir,
                candidate,
                source_path: prepared.source_data_path,
                workspace_count: usize::try_from(prepared.summary.workspace_count).unwrap_or(0),
                settings_count: usize::try_from(prepared.summary.setting_count).unwrap_or(0),
                committed: false,
            })
        }
        ProfileFlavor::NativeSetup => {
            let staging = tempfile::Builder::new()
                .prefix("profile-")
                .tempdir_in(&profiles_dir)?;
            let backup = staging.path().join("legacy-backup");
            let prepared = staging.path().join("data");
            fs::create_dir(&backup)?;
            fs::create_dir(&prepared)?;
            copy_generation(&canonical_source, &prepared, &canonical_source)?;
            copy_database(&canonical_source, &backup)?;
            copy_database(&backup, &prepared)?;
            let store = Store::open(&prepared)?;
            let workspace_count = store.list_workspaces()?.len();
            let settings_count: usize = usize::try_from(store.connection()?.query_row(
                "SELECT count(*) FROM settings",
                [],
                |row| row.get::<_, i64>(0),
            )?)
            .unwrap_or(0);
            drop(store);

            let backup_database = backup.join(DATABASE_NAME);
            let backup_sha256 = profiles::hash_backup(&backup_database)?;
            let receipt_path = staging.path().join("prepared.json");
            let receipt_body = serde_json::json!({
                "sourceDataPath": canonical_source,
                "preparedDataPath": prepared,
                "backupDatabase": backup_database,
                "backupSha256": backup_sha256,
                "summary": {
                    "workspaceCount": workspace_count,
                    "settingCount": settings_count,
                }
            });
            let mut receipt_file = NamedTempFile::new_in(staging.path())?;
            serde_json::to_writer_pretty(receipt_file.as_file_mut(), &receipt_body)
                .map_err(|_| RuntimeError::Unavailable)?;
            receipt_file.as_file_mut().write_all(b"\n")?;
            receipt_file.as_file().sync_all()?;
            receipt_file
                .persist_noclobber(&receipt_path)
                .map_err(|error| error.error)?;

            let candidate = ActiveProfile {
                data_path: prepared,
                source: Some(canonical_source.clone()),
                upgrade_receipt: Some(receipt_path),
            };
            validate_active(&profiles_dir, &candidate)?;
            let staging_dir = staging.keep();
            Ok(StagedPortableImport {
                profiles_dir,
                staging_dir,
                candidate,
                source_path: canonical_source,
                workspace_count,
                settings_count,
                committed: false,
            })
        }
    }
}

#[cfg(any(windows, target_os = "linux"))]
pub fn resolve_app_update_profile(data: &Path) -> Result<PathBuf> {
    let data = dunce::canonicalize(data)?;
    let generation = data.parent().ok_or_else(invalid_pointer)?;
    let root = generation.parent().ok_or_else(invalid_pointer)?;
    let record = read_bounded(&generation.join(UPDATE_PROFILE), POINTER_LIMIT)?;
    let profile: ActiveProfile = serde_json::from_slice(&record).map_err(|_| invalid_pointer())?;
    validate_active(root, &profile)?;
    if profile.data_path != data || read_active(root)?.is_none() {
        return Err(invalid_pointer());
    }
    Ok(data)
}

#[cfg(any(windows, target_os = "linux"))]
pub fn app_update_profile_is_active(data: &Path) -> Result<bool> {
    let root = data
        .parent()
        .and_then(Path::parent)
        .ok_or_else(invalid_pointer)?;
    Ok(read_active(root)?.is_some_and(|active| active.data_path == data))
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn pending_app_update_profile(data: &Path) -> Result<bool> {
    match data.parent() {
        Some(generation) if generation.join(UPDATE_PROFILE).try_exists()? => {
            let data = resolve_app_update_profile(data)?;
            Ok(!app_update_profile_is_active(&data)?)
        }
        _ => Ok(false),
    }
}

fn write_record(root: &Path, name: &str, record: &ActiveProfile, replace: bool) -> Result<()> {
    let mut staged = tempfile::NamedTempFile::new_in(root)?;
    serde_json::to_writer(staged.as_file_mut(), record).map_err(|_| invalid_pointer())?;
    staged.as_file_mut().write_all(b"\n")?;
    staged.as_file().sync_all()?;
    if replace {
        staged
            .persist(root.join(name))
            .map_err(|error| error.error)?;
    } else {
        staged
            .persist_noclobber(root.join(name))
            .map_err(|error| error.error)?;
    }
    Ok(())
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    if !is_regular(&fs::symlink_metadata(path)?) {
        return Err(invalid_pointer());
    }
    let mut output = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut output)?;
    if output.len() as u64 > limit {
        return Err(invalid_pointer());
    }
    Ok(output)
}

fn translate_receipt(
    receipt: &Path,
    previous_generation: &Path,
    candidate: &Path,
) -> Result<PathBuf> {
    let mut value: serde_json::Value =
        serde_json::from_slice(&read_bounded(receipt, PREPARED_RECEIPT_LIMIT)?)
            .map_err(|_| invalid_pointer())?;
    // Only the two generation-local paths move. The original legacy profile
    // and its Tunnel provenance still name the same external locations.
    for name in ["preparedDataPath", "backupDatabase"] {
        let path = value[name]
            .as_str()
            .map(Path::new)
            .ok_or_else(invalid_pointer)?;
        let relative = path
            .strip_prefix(previous_generation)
            .map_err(|_| invalid_pointer())?;
        if relative.as_os_str().is_empty()
            || relative
                .components()
                .any(|part| !matches!(part, std::path::Component::Normal(_)))
        {
            return Err(invalid_pointer());
        }
        value[name] =
            serde_json::to_value(candidate.join(relative)).map_err(|_| invalid_pointer())?;
    }
    let path = candidate.join("prepared.json");
    let mut output = File::create_new(&path)?;
    serde_json::to_writer(&mut output, &value).map_err(|_| invalid_pointer())?;
    output.sync_all()?;
    Ok(path)
}

/// The managed browser's `--user-data-dir`, created inside the profile by
/// `browser::launch`.
const BROWSER_PROFILE: &str = "browser-profile";

/// Entries a copied generation must not inherit.
///
/// The live database is snapshotted separately, and the rest of the list belongs
/// to a process that keeps running while the copy is made.
fn is_not_inherited(source: &Path, profile: &Path, name: &OsStr) -> bool {
    let skipped: &[&str] = if source == profile {
        &[
            DATABASE_NAME,
            "lnwjud.sqlite-shm",
            "lnwjud.sqlite-wal",
            "lnwjud.sqlite-journal",
            PROFILE_HOST_LOCK,
            // Chrome leaves `SingletonLock`/`SingletonCookie`/`SingletonSocket`
            // symlinks and a Unix socket in its cache, and holds exclusive
            // Windows locks on `LOCK`/`Cookies`/`History` while it runs, so
            // copying this directory aborted every Linux AppImage update and
            // every Windows Setup/Portable update and Portable import. It also
            // names the loopback broker of the process that wrote it, which
            // would point new clients at the previous generation.
            BROWSER_PROFILE,
            RUNTIME_MARKER,
        ]
    } else if profile.parent() == Some(source) {
        &["prepared.json", UPDATE_PROFILE]
    } else {
        &[]
    };
    skipped
        .iter()
        .any(|artifact| name.eq_ignore_ascii_case(artifact))
}

fn copy_generation(source: &Path, target: &Path, profile: &Path) -> Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        if is_not_inherited(source, profile, &name) {
            continue;
        }
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)?;
        let destination = target.join(&name);
        if metadata.is_dir() && dunce::canonicalize(&path)? == path {
            fs::create_dir(&destination)?;
            copy_mode(&metadata, &destination)?;
            copy_generation(&path, &destination, profile)?;
        } else if is_regular(&metadata) {
            let mut input = File::open(&path)?;
            let mut output = create_private_file(&destination)?;
            io::copy(&mut input, &mut output)?;
            output.sync_all()?;
            copy_mode(&metadata, &destination)?;
        }
        // Anything else is a link, socket or device that a running process
        // owns. Recursing through it would duplicate data the new generation
        // does not own and recreating it would leave two processes on one path,
        // so the entry is simply absent from the copy.
    }
    Ok(())
}

/// Creates the destination `0o600` so a private profile secret is never briefly
/// world-readable while its bytes are copied.
#[cfg(unix)]
fn create_private_file(destination: &Path) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    Ok(File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(destination)?)
}

#[cfg(not(unix))]
fn create_private_file(destination: &Path) -> Result<File> {
    Ok(File::create_new(destination)?)
}

/// Copies source permission bits onto a copied entry.
///
/// `File::create_new` applies the process umask, so the copy turned the `0o600`
/// file-checkpoint key into a world-readable `0o644` file that
/// `file_checkpoints::open_key` then rejected — breaking every write, edit and
/// checkpoint restore after a Linux AppImage update — and dropped the `0o700`
/// execute bit from managed `tunnel-client`/`cloudflared` builds. Special bits
/// are masked off; a profile never legitimately carries them.
#[cfg(unix)]
fn copy_mode(source: &fs::Metadata, destination: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = source.permissions().mode() & 0o777;
    fs::set_permissions(destination, fs::Permissions::from_mode(mode))?;
    Ok(())
}

#[cfg(not(unix))]
fn copy_mode(_source: &fs::Metadata, _destination: &Path) -> Result<()> {
    Ok(())
}

fn copy_database(source: &Path, destination: &Path) -> Result<()> {
    let path = source.join(DATABASE_NAME);
    if !is_regular(&fs::symlink_metadata(&path)?) {
        return Err(invalid_pointer());
    }
    let source = profiles::open_readonly_sqlite(&path)?;
    let path = destination.join(DATABASE_NAME);
    let mut copy = Connection::open(&path)?;
    migration::snapshot(&source, &mut copy)?;
    migration::verify_backup(&copy)?;
    drop(copy);
    File::options().write(true).open(path)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        desktop_profile::initialize_isolated,
        store::{Store, write_setting},
    };

    fn set_value(data: &Path, value: &str) -> Result<()> {
        let store = Store::open(data)?;
        let connection = store.connection()?;
        write_setting(&connection, "profile-update-test", value)
    }

    /// Chrome keeps its cache, its exclusive `LOCK`/`Cookies` files and the
    /// socket files of the process that wrote it inside the profile. Copying
    /// them aborted every Windows Setup/Portable update with a sharing
    /// violation while the browser was still running, aborted every Linux
    /// AppImage update with "The app update profile contains a linked or
    /// special file", and pointed new clients at the previous generation's
    /// loopback broker.
    #[test]
    fn a_generation_copy_skips_the_browser_cache_and_the_live_broker_marker() -> Result<()> {
        let sandbox = tempfile::tempdir()?;
        let root = dunce::canonicalize(sandbox.path())?;
        let source = root.join("data");
        let browser = source.join(BROWSER_PROFILE);
        fs::create_dir_all(browser.join("Default"))?;
        fs::write(browser.join("LOCK"), b"lock")?;
        fs::write(browser.join("Default").join("Cookies"), b"cookies")?;
        fs::write(source.join(RUNTIME_MARKER), b"{\"port\":1}")?;
        fs::write(source.join("user-notes.json"), b"notes")?;
        let logs = source.join("runtime").join("logs");
        fs::create_dir_all(&logs)?;
        fs::write(logs.join("state.bin"), b"state")?;
        // Windows denies every other opener on these files while Chrome runs.
        #[cfg(windows)]
        let _held = {
            use std::os::windows::fs::OpenOptionsExt;
            File::options()
                .read(true)
                .share_mode(0)
                .open(browser.join("LOCK"))?
        };

        let target = root.join("target");
        fs::create_dir(&target)?;
        copy_generation(&source, &target, &source)?;

        assert!(!target.join(BROWSER_PROFILE).try_exists()?);
        assert!(!target.join(RUNTIME_MARKER).try_exists()?);
        assert_eq!(fs::read(target.join("user-notes.json"))?, b"notes");
        assert_eq!(
            fs::read(target.join("runtime").join("logs").join("state.bin"))?,
            b"state"
        );
        Ok(())
    }

    /// The source generation's promotion records must not travel with the copy:
    /// a copied `prepared.json` re-points the new generation's receipt at the
    /// old paths, and `app-update-profile.json` marks a profile as pending.
    #[test]
    fn a_generation_copy_drops_the_promotion_records_of_the_source_generation() -> Result<()> {
        let sandbox = tempfile::tempdir()?;
        let root = dunce::canonicalize(sandbox.path())?;
        let generation = root.join("generation");
        let data = generation.join("data");
        fs::create_dir_all(&data)?;
        fs::write(generation.join("prepared.json"), b"{}")?;
        fs::write(generation.join(UPDATE_PROFILE), b"{}")?;
        fs::write(generation.join("legacy-backup.sqlite"), b"backup")?;
        fs::write(data.join("user-notes.json"), b"notes")?;

        let target = root.join("target");
        fs::create_dir(&target)?;
        copy_generation(&generation, &target, &data)?;

        assert!(!target.join("prepared.json").try_exists()?);
        assert!(!target.join(UPDATE_PROFILE).try_exists()?);
        assert_eq!(fs::read(target.join("legacy-backup.sqlite"))?, b"backup");
        assert_eq!(
            fs::read(target.join("data").join("user-notes.json"))?,
            b"notes"
        );
        Ok(())
    }

    /// `File::create_new` applies the process umask, so the copy used to turn
    /// the `0o600` file-checkpoint key into a world-readable `0o644` file that
    /// `file_checkpoints::open_key` rejected, and dropped the `0o700` execute
    /// bit from managed `tunnel-client`/`cloudflared` builds.
    #[cfg(unix)]
    #[test]
    fn a_generation_copy_preserves_unix_modes_and_skips_links() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let mode =
            |path: &Path| -> Result<u32> { Ok(fs::metadata(path)?.permissions().mode() & 0o777) };

        let sandbox = tempfile::tempdir()?;
        let root = dunce::canonicalize(sandbox.path())?;
        let source = root.join("data");
        let managed = source.join("runtime").join("bin");
        fs::create_dir_all(&managed)?;
        fs::set_permissions(&managed, fs::Permissions::from_mode(0o700))?;
        let key = source.join("file-checkpoint.key");
        fs::write(&key, b"secret")?;
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600))?;
        let binary = managed.join("tunnel-client");
        fs::write(&binary, b"binary")?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
        let special = source.join("setuid-helper");
        fs::write(&special, b"helper")?;
        fs::set_permissions(&special, fs::Permissions::from_mode(0o4755))?;
        let browser = source.join(BROWSER_PROFILE);
        fs::create_dir(&browser)?;
        std::os::unix::fs::symlink("/nonexistent/Chrome", browser.join("SingletonLock"))?;
        // A dead link outside the browser directory must be skipped, not fatal.
        std::os::unix::fs::symlink("/nonexistent/lnwjud", source.join("stale-link"))?;

        let target = root.join("target");
        fs::create_dir(&target)?;
        copy_generation(&source, &target, &source)?;

        assert_eq!(mode(&target.join("file-checkpoint.key"))?, 0o600);
        assert_eq!(mode(&target.join("runtime").join("bin"))?, 0o700);
        assert_eq!(
            mode(&target.join("runtime").join("bin").join("tunnel-client"))?,
            0o700
        );
        // A profile never legitimately carries setuid/setgid bits.
        assert_eq!(mode(&target.join("setuid-helper"))?, 0o755);
        assert!(!target.join(BROWSER_PROFILE).try_exists()?);
        assert!(fs::symlink_metadata(target.join("stale-link")).is_err());
        Ok(())
    }

    #[test]
    fn a_failed_candidate_leaves_the_original_profile_and_only_promotion_selects_the_copy()
    -> Result<()> {
        let sandbox = tempfile::tempdir()?;
        let root = dunce::canonicalize(sandbox.path())?;
        let original = initialize_isolated(&root, None, None)?;
        fs::write(original.data_path.join("user-setting.json"), b"original")?;
        set_value(&original.data_path, "previous")?;
        let rejected = AppUpdateProfile::prepare(&root)?;
        assert!(lock_profile_host(&original.data_path).is_err());
        fs::write(
            rejected.candidate_path().join("user-setting.json"),
            b"changed",
        )?;
        set_value(rejected.candidate_path(), "rejected")?;
        drop(rejected);
        assert_eq!(read_active(&root)?, Some(original.clone()));
        assert_eq!(
            fs::read(original.data_path.join("user-setting.json"))?,
            b"original"
        );
        assert_eq!(
            Store::open(&original.data_path)?
                .setting("profile-update-test")?
                .as_deref(),
            Some("previous")
        );

        let accepted = AppUpdateProfile::prepare(&root)?;
        let data = accepted.candidate_path().to_owned();
        set_value(&data, "accepted")?;
        accepted.promote()?;
        assert_eq!(read_active(&root)?.unwrap().data_path, data);
        assert_eq!(
            Store::open(&data)?
                .setting("profile-update-test")?
                .as_deref(),
            Some("accepted")
        );
        assert_eq!(
            Store::open(&original.data_path)?
                .setting("profile-update-test")?
                .as_deref(),
            Some("previous")
        );
        Ok(())
    }

    #[test]
    fn cloning_an_imported_profile_keeps_its_legacy_origin_and_copies_its_backup() -> Result<()> {
        let sandbox = tempfile::tempdir()?;
        let sandbox_root = dunce::canonicalize(sandbox.path())?;
        let root = sandbox_root.join("native");
        let original = initialize_isolated(&root, None, None)?;
        let legacy = sandbox_root.join("old-user-data");
        fs::create_dir(&legacy)?;
        let generation = original.data_path.parent().unwrap();
        let backup = generation.join("legacy-backup");
        fs::create_dir(&backup)?;
        fs::write(backup.join(DATABASE_NAME), b"recorded backup")?;
        let receipt = generation.join("prepared.json");
        fs::write(
            &receipt,
            serde_json::json!({
                "preparedDataPath": original.data_path,
                "sourceDataPath": legacy,
                "backupDatabase": backup.join(DATABASE_NAME),
            })
            .to_string(),
        )?;
        write_record(
            &root,
            POINTER,
            &ActiveProfile {
                source: Some(legacy.clone()),
                upgrade_receipt: Some(receipt),
                ..original
            },
            true,
        )?;

        let copied = AppUpdateProfile::prepare(&root)?;
        let data = copied.candidate_path();
        assert_eq!(crate::profiles::prepared_source(data)?, Some(legacy));
        let new_parent = data.parent().unwrap();
        let new_receipt: serde_json::Value =
            serde_json::from_reader(File::open(new_parent.join("prepared.json"))?)
                .map_err(|_| invalid_pointer())?;
        let new_backup = new_parent.join("legacy-backup").join(DATABASE_NAME);
        assert_eq!(new_receipt["backupDatabase"].as_str(), new_backup.to_str());
        assert_eq!(fs::read(new_backup)?, b"recorded backup");
        Ok(())
    }

    /// Every in-app update starts right after the previous Desktop process
    /// stopped, and its STDIO broker keeps `profile-host.lock` for a bounded
    /// drain. The updater used to treat that first refusal as a hard failure,
    /// so Setup, Portable and AppImage all rolled back an update that had
    /// nothing wrong with it.
    #[test]
    fn candidate_preparation_waits_out_the_profile_owner_drain() -> Result<()> {
        let sandbox = tempfile::tempdir()?;
        let root = dunce::canonicalize(sandbox.path())?;
        let active = initialize_isolated(&root, None, None)?;
        let owner = lock_profile_host(&active.data_path)?;
        let data = active.data_path.clone();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            drop(owner);
        });

        let started = Instant::now();
        let held = lock_profile_host_waiting(&data)?;
        assert!(started.elapsed() >= Duration::from_millis(300));
        // The waiter now owns the profile the drain released.
        assert!(lock_profile_host(&data).is_err());
        drop(held);
        release.join().unwrap();
        Ok(())
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    #[ignore = "requires a packaged Desktop executable supplied through LNWJUD_STAGED_PROFILE_TEST_DESKTOP"]
    fn packaged_desktop_reaches_readiness_without_selecting_its_candidate() -> Result<()> {
        use std::{
            io::BufRead,
            net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
            process::Command,
            thread,
            time::{Duration, Instant},
        };

        let program = std::env::var_os("LNWJUD_STAGED_PROFILE_TEST_DESKTOP")
            .map(PathBuf::from)
            .ok_or(RuntimeError::Unavailable)?;
        let sandbox = tempfile::tempdir()?;
        let root = dunce::canonicalize(sandbox.path())?;
        let original = initialize_isolated(&root, None, None)?;
        let workspace = tempfile::tempdir()?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let endpoint = listener.local_addr()?;
        {
            let store = Store::open(&original.data_path)?;
            let project = store.register_workspace(workspace.path())?;
            let db = store.connection()?;
            for (key, value) in [
                (
                    crate::host::ACTIVE_WORKSPACES,
                    serde_json::json!([project.id]).to_string(),
                ),
                ("remote_mcp_transport", "local".to_owned()),
                ("remote_mcp_desired_running", "true".to_owned()),
                ("mcp_http_port", endpoint.port().to_string()),
                ("mcp_http_port_auto_migration_v1", "1".to_owned()),
            ] {
                write_setting(&db, key, &value)?;
            }
        }
        let stage = AppUpdateProfile::prepare(&root)?;
        let candidate = stage.candidate_path().to_owned();
        let ready = root.join("renderer-ready");
        let mut command = Command::new(program);
        #[cfg(target_os = "linux")]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        drop(listener);
        let mut child = command
            .env_remove("LNWJUD_MCP_PORT")
            .arg("--staged-app-profile")
            .arg(&candidate)
            .arg("--ready-file")
            .arg(&ready)
            .spawn()?;
        let result = (|| -> Result<()> {
            let deadline = Instant::now() + Duration::from_secs(60);
            while !ready.is_file() {
                if child.try_wait()?.is_some() {
                    return Err(RuntimeError::Conflict(
                        "The staged Desktop exited before readiness".to_owned(),
                    ));
                }
                if Instant::now() >= deadline {
                    return Err(RuntimeError::Conflict(
                        "The staged renderer did not report readiness".to_owned(),
                    ));
                }
                thread::sleep(Duration::from_millis(100));
            }
            if fs::read(&ready)? != b"ready"
                || read_active(&root)? != Some(original)
                || !pending_app_update_profile(&candidate)?
                || TcpStream::connect_timeout(&endpoint, Duration::from_millis(250)).is_ok()
            {
                return Err(RuntimeError::Conflict(
                    "The staged Desktop selected its profile or exposed MCP before activation"
                        .to_owned(),
                ));
            }
            stage.promote()?;
            if !app_update_profile_is_active(&candidate)?
                || pending_app_update_profile(&candidate)?
                || child.try_wait()?.is_some()
            {
                return Err(RuntimeError::Conflict(
                    "The Desktop did not stay healthy after profile selection".to_owned(),
                ));
            }
            fn challenge(endpoint: SocketAddr) -> io::Result<String> {
                let timeout = Duration::from_millis(500);
                let mut stream = TcpStream::connect_timeout(&endpoint, timeout)?;
                stream.set_read_timeout(Some(timeout))?;
                stream.set_write_timeout(Some(timeout))?;
                write!(
                    stream,
                    "GET /mcp HTTP/1.1\r\nHost: {endpoint}\r\nConnection: close\r\n\r\n"
                )?;
                let mut line = String::new();
                io::BufReader::new(stream).read_line(&mut line)?;
                Ok(line)
            }
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                if child.try_wait()?.is_some() || Instant::now() >= deadline {
                    return Err(RuntimeError::Conflict(
                        "The activated Desktop did not restore the configured local MCP listener"
                            .to_owned(),
                    ));
                }
                match challenge(endpoint) {
                    Ok(status) if status.starts_with("HTTP/1.1 401 ") => break,
                    Ok(status) => {
                        return Err(RuntimeError::Conflict(format!(
                            "The restored MCP listener returned an unexpected status: {status:?}"
                        )));
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::ConnectionRefused
                                | io::ErrorKind::TimedOut
                                | io::ErrorKind::WouldBlock
                        ) => {}
                    Err(error) => return Err(error.into()),
                }
                thread::sleep(Duration::from_millis(100));
            }
            Ok(())
        })();
        if child.try_wait()?.is_none() {
            #[cfg(target_os = "linux")]
            {
                // The test owns this group, including the AppImage's mount wrapper.
                let pid = i32::try_from(child.id()).map_err(io::Error::other)?;
                let result = unsafe { libc::kill(-pid, libc::SIGKILL) };
                if result != 0 {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() != Some(libc::ESRCH) {
                        return Err(error.into());
                    }
                }
            }
            #[cfg(windows)]
            child.kill()?;
            child.wait()?;
        }
        result
    }
    #[test]
    fn setup_to_setup_upgrade_retains_workspaces_and_settings() -> Result<()> {
        let sandbox = tempfile::tempdir()?;
        let root = dunce::canonicalize(sandbox.path())?.join("setup-native");
        let first = initialize_isolated(&root, None, None)?;
        let project = tempfile::tempdir()?;
        {
            let store = Store::open(&first.data_path)?;
            store.register_workspace(project.path())?;
            let conn = store.connection()?;
            write_setting(&conn, "ui_locale", "en")?;
        }
        let staged = AppUpdateProfile::prepare(&root)?;
        let candidate = staged.candidate_path().to_path_buf();
        staged.promote()?;
        let reopened = Store::open(&candidate)?;
        assert_eq!(reopened.list_workspaces()?.len(), 1);
        assert_eq!(reopened.setting("ui_locale")?.as_deref(), Some("en"));
        Ok(())
    }

    #[test]
    fn portable_first_launch_isolates_profile_surfaces_existing_setup_and_imports_safely()
    -> Result<()> {
        let sandbox = tempfile::tempdir()?;
        let base = dunce::canonicalize(sandbox.path())?;
        let portable_root = base.join("lnwjud-portable");
        fs::create_dir_all(portable_root.join("data"))?;
        fs::write(
            portable_root.join("portable-layout.txt"),
            b"lnwjud-portable-v1",
        )?;

        // 1. Existing 5.x Setup profile with workspace and custom setting.
        let legacy_setup = base.join("appdata-lnwjud");
        fs::create_dir_all(&legacy_setup)?;
        let project = tempfile::tempdir()?;
        let project_canonical = dunce::canonicalize(project.path())?;
        {
            let legacy_db = Connection::open(legacy_setup.join(DATABASE_NAME))?;
            legacy_db.execute_batch(include_str!(
                "../../../../packages/storage/src/migrations/001_initial.sql"
            ))?;
            legacy_db.execute_batch(
                "CREATE TABLE schema_migrations (id TEXT PRIMARY KEY NOT NULL);
                 INSERT INTO schema_migrations VALUES ('001_initial');",
            )?;
            legacy_db.execute(
                "INSERT INTO workspaces (id, display_name, root_path, real_root_path, created_at)
                 VALUES ('ws-1', 'SetupProject', ?1, ?1, '2026-01-01T00:00:00Z')",
                [project_canonical.to_string_lossy().as_ref()],
            )?;
            legacy_db.execute(
                "INSERT INTO settings (key, value) VALUES ('ui_locale', 'en')",
                [],
            )?;
        }
        let original_bytes = fs::read(legacy_setup.join(DATABASE_NAME))?;

        // 2. First Portable launch stays isolated (`source: None`, 0 workspaces) and detects legacy Setup.
        let active = initialize_windows_portable(&portable_root)?;
        assert_eq!(active.source, None);
        assert_eq!(active.upgrade_receipt, None);
        assert_eq!(Store::open(&active.data_path)?.list_workspaces()?.len(), 0);

        let status = portable_migration_status_with(
            &portable_root,
            None,
            std::slice::from_ref(&legacy_setup),
        )?;
        assert!(status.is_portable);
        assert!(!status.prompt_dismissed);
        assert!(!status.already_imported);
        assert_eq!(status.current_workspace_count, 0);
        assert_eq!(status.candidates.len(), 1);
        assert_eq!(status.candidates[0].data_path, legacy_setup);
        assert_eq!(status.candidates[0].workspace_count, 1);
        assert_eq!(status.candidates[0].settings_count, 1);
        assert_eq!(fs::read(legacy_setup.join(DATABASE_NAME))?, original_bytes);
        assert!(!legacy_setup.join("lnwjud.sqlite-shm").exists());

        // 3. Declining import persists dismissal while keeping original untouched.
        assert!(dismiss_portable_migration_prompt(&portable_root)?);
        let dismissed = portable_migration_status_with(
            &portable_root,
            None,
            std::slice::from_ref(&legacy_setup),
        )?;
        assert!(dismissed.prompt_dismissed);
        assert!(!dismissed.already_imported);
        assert_eq!(fs::read(legacy_setup.join(DATABASE_NAME))?, original_bytes);

        // 4. Failed import (corrupt profile) keeps both original and active Portable profile intact.
        let corrupt = base.join("corrupt-profile");
        fs::create_dir_all(&corrupt)?;
        fs::write(corrupt.join(DATABASE_NAME), b"not-a-sqlite-database")?;
        assert!(stage_portable_profile_import_with(&portable_root, &corrupt, None).is_err());
        assert_eq!(
            read_active(&portable_root.join("profiles"))?,
            Some(active.clone())
        );

        // 5. Explicit import stages verified copy + backup and swaps atomically without modifying source.
        let staged = stage_portable_profile_import_with(&portable_root, &legacy_setup, None)?;
        let imported = staged.commit()?;
        assert!(imported.imported);
        assert_eq!(imported.workspace_count, 1);
        let after_import = portable_migration_status_with(
            &portable_root,
            None,
            std::slice::from_ref(&legacy_setup),
        )?;
        assert!(after_import.already_imported);
        assert_eq!(after_import.current_workspace_count, 1);
        assert_eq!(fs::read(legacy_setup.join(DATABASE_NAME))?, original_bytes);
        let current_active = read_active(&portable_root.join("profiles"))?.unwrap();
        assert_eq!(current_active.source, Some(legacy_setup.clone()));
        assert!(current_active.upgrade_receipt.is_some());

        // 6. Subsequent Portable-to-Portable upgrade retains imported workspaces & origin.
        let portable_upgrade = AppUpdateProfile::prepare(&portable_root.join("profiles"))?;
        let upgraded_path = portable_upgrade.candidate_path().to_path_buf();
        portable_upgrade.promote()?;
        assert_eq!(Store::open(&upgraded_path)?.list_workspaces()?.len(), 1);
        assert_eq!(
            crate::profiles::prepared_source(&upgraded_path)?,
            Some(legacy_setup)
        );
        Ok(())
    }

    #[test]
    fn portable_imports_native_6x_setup_profile_safely() -> Result<()> {
        let sandbox = tempfile::tempdir()?;
        let base = dunce::canonicalize(sandbox.path())?;
        let portable_root = base.join("lnwjud-portable");
        fs::create_dir_all(portable_root.join("data"))?;
        fs::write(
            portable_root.join("portable-layout.txt"),
            b"lnwjud-portable-v1",
        )?;
        initialize_windows_portable(&portable_root)?;

        let native_setup_root = base.join("lnwjud-native");
        let setup_active = initialize_isolated(&native_setup_root, None, None)?;
        let project = tempfile::tempdir()?;
        {
            let store = Store::open(&setup_active.data_path)?;
            store.register_workspace(project.path())?;
            let conn = store.connection()?;
            write_setting(&conn, "custom_theme", "gold")?;
        }

        let status = portable_migration_status_with(&portable_root, Some(&native_setup_root), &[])?;
        assert_eq!(status.candidates.len(), 1);
        assert_eq!(status.candidates[0].flavor, ProfileFlavor::NativeSetup);
        assert_eq!(status.candidates[0].workspace_count, 1);

        let staged =
            stage_portable_profile_import_with(&portable_root, &setup_active.data_path, None)?;
        let result = staged.commit()?;
        assert_eq!(result.workspace_count, 1);
        let imported_active = read_active(&portable_root.join("profiles"))?.unwrap();
        assert_eq!(
            Store::open(&imported_active.data_path)?
                .setting("custom_theme")?
                .as_deref(),
            Some("gold")
        );
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn portable_migration_selects_one_shared_generation_and_keeps_the_original_data() -> Result<()>
    {
        let sandbox = tempfile::tempdir()?;
        let root = dunce::canonicalize(sandbox.path())?.join("lnwjud-portable");
        let original = root.join("data");
        fs::create_dir_all(&original)?;
        fs::write(root.join("portable-layout.txt"), b"lnwjud-portable-v1")?;
        set_value(&original, "original")?;
        fs::write(original.join("portable-note.txt"), b"retain this file")?;

        let first = initialize_windows_portable(&root)?;
        assert!(first.data_path.starts_with(root.join("profiles")));
        assert_eq!(
            fs::read(first.data_path.join("portable-note.txt"))?,
            b"retain this file"
        );
        assert_eq!(
            Store::open(&first.data_path)?
                .setting("profile-update-test")?
                .as_deref(),
            Some("original")
        );
        set_value(&first.data_path, "active")?;
        assert_eq!(initialize_windows_portable(&root)?, first);
        assert_eq!(
            Store::open(&original)?
                .setting("profile-update-test")?
                .as_deref(),
            Some("original")
        );
        Ok(())
    }

    #[test]
    fn portable_missing_profile_pointer_retains_the_latest_data_generation() -> Result<()> {
        let sandbox = tempfile::tempdir()?;
        let root = dunce::canonicalize(sandbox.path())?.join("lnwjud-portable");
        fs::create_dir_all(&root)?;
        fs::write(root.join("portable-layout.txt"), b"lnwjud-portable-v1")?;
        let original = root.join("data");
        set_value(&original, "before-first-migration")?;
        let first = initialize_windows_portable(&root)?;
        set_value(&first.data_path, "latest-settings")?;
        fs::remove_file(root.join("profiles").join(POINTER))?;

        let recovered = initialize_windows_portable(&root)?;
        assert_eq!(recovered, first);
        assert_eq!(
            Store::open(&recovered.data_path)?
                .setting("profile-update-test")?
                .as_deref(),
            Some("latest-settings")
        );
        assert_eq!(
            Store::open(&original)?
                .setting("profile-update-test")?
                .as_deref(),
            Some("before-first-migration")
        );
        assert_eq!(initialize_windows_portable(&root)?, first);
        Ok(())
    }

    /// A USB stick that is mounted under a new drive letter keeps the same
    /// verified generation; only the absolute prefix moved. Reading the plain
    /// pointer is what used to abort every Portable launch after the change.
    #[test]
    fn portable_root_repairs_a_generation_that_moved_to_another_drive() -> Result<()> {
        let sandbox = tempfile::tempdir()?;
        let base = dunce::canonicalize(sandbox.path())?;
        let original = base.join("usb").join("lnwjud-portable");
        fs::create_dir_all(&original)?;
        fs::write(original.join("portable-layout.txt"), b"lnwjud-portable-v1")?;
        let first = initialize_windows_portable(&original)?;
        set_value(&first.data_path, "kept")?;
        let generation = first
            .data_path
            .parent()
            .and_then(Path::file_name)
            .ok_or_else(invalid_pointer)?
            .to_os_string();

        let moved = base.join("other-stick").join("lnwjud-portable");
        fs::create_dir_all(moved.parent().ok_or_else(invalid_pointer)?)?;
        fs::rename(&original, &moved)?;
        let profiles = moved.join("profiles");
        assert!(read_active(&profiles).is_err());

        let repaired = initialize_windows_portable(&moved)?;
        assert_eq!(repaired.data_path, profiles.join(&generation).join("data"));
        assert_eq!(repaired.source, first.source);
        assert_eq!(repaired.upgrade_receipt, first.upgrade_receipt);
        assert_eq!(
            Store::open(&repaired.data_path)?
                .setting("profile-update-test")?
                .as_deref(),
            Some("kept")
        );
        // The repaired pointer is persisted, so the next launch reads it back
        // without touching the generation again.
        assert_eq!(read_active(&profiles)?, Some(repaired.clone()));
        assert_eq!(initialize_windows_portable(&moved)?, repaired);
        Ok(())
    }

    /// Only a genuine `profile-<id>/data` tail may be re-rooted, and the
    /// generation has to exist under the current Portable root.
    #[test]
    fn portable_root_refuses_to_adopt_an_unrelated_profile_path() -> Result<()> {
        let sandbox = tempfile::tempdir()?;
        let base = dunce::canonicalize(sandbox.path())?;
        let root = base.join("lnwjud-portable");
        let profiles = root.join("profiles");
        fs::create_dir_all(&profiles)?;
        fs::write(root.join("portable-layout.txt"), b"lnwjud-portable-v1")?;

        let elsewhere = base.join("elsewhere").join("data");
        fs::create_dir_all(&elsewhere)?;
        for data_path in [
            elsewhere,
            base.join("elsewhere").join("profile-deadbeef").join("data"),
        ] {
            fs::create_dir_all(&data_path)?;
            let stray = ActiveProfile {
                data_path,
                source: None,
                upgrade_receipt: None,
            };
            fs::write(
                profiles.join(POINTER),
                serde_json::to_vec(&stray).map_err(|_| invalid_pointer())?,
            )?;
            assert!(read_portable_active(&profiles).is_err());
            assert!(initialize_windows_portable(&root).is_err());
        }
        Ok(())
    }
}
