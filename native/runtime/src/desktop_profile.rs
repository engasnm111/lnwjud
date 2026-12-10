//! Activate a new profile only after an upgrade copy has been prepared.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    Result, RuntimeError,
    profiles::{
        LegacyProfileSummary, default_legacy_tunnel_dir, discover_legacy_profile_summaries,
        discover_legacy_profiles, is_regular, stage_legacy_profile,
    },
    store::{DATABASE_NAME, Store},
};

#[cfg(any(windows, target_os = "linux", test))]
mod update;
#[cfg(any(windows, target_os = "linux"))]
pub(crate) use update::pending_app_update_profile;
#[cfg(any(windows, target_os = "linux"))]
pub use update::{AppUpdateProfile, app_update_profile_is_active, resolve_app_update_profile};
#[cfg(windows)]
pub use update::{
    StagedPortableImport, dismiss_portable_migration_prompt, initialize_windows_portable,
    portable_migration_status, stage_portable_profile_import,
};

const POINTER: &str = "active-profile.json";
const POINTER_LIMIT: u64 = 32 * 1024;
pub(crate) const PROFILE_HOST_LOCK: &str = "profile-host.lock";

/// Marker left by a factory-reset request so the next start wipes the profile
/// instead of restoring the previous session.
pub(crate) const FACTORY_RESET_MARKER: &str = ".factory-reset-pending";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ActiveProfile {
    pub data_path: PathBuf,
    pub source: Option<PathBuf>,
    pub upgrade_receipt: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableMigrationStatus {
    pub is_portable: bool,
    pub prompt_dismissed: bool,
    pub already_imported: bool,
    pub current_workspace_count: usize,
    pub current_settings_count: usize,
    pub candidates: Vec<LegacyProfileSummary>,
}

impl PortableMigrationStatus {
    pub fn non_portable() -> Self {
        Self {
            is_portable: false,
            prompt_dismissed: true,
            already_imported: false,
            current_workspace_count: 0,
            current_settings_count: 0,
            candidates: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableProfileImportResult {
    pub imported: bool,
    pub source_path: PathBuf,
    pub workspace_count: usize,
    pub settings_count: usize,
}

#[derive(Debug)]
pub enum StartupProfileResolution {
    Ready(ActiveProfile),
    MultipleLegacy(Vec<LegacyProfileSummary>),
}

pub fn default_root() -> Result<PathBuf> {
    directories::BaseDirs::new()
        .map(|dirs| dirs.data_dir().join("lnwjud-native"))
        .ok_or(RuntimeError::Unavailable)
}

pub fn start_minimized(data_path: &Path) -> bool {
    // A pending factory reset erases this profile on start, so the preference
    // stored in it cannot describe the profile that will actually run.
    if data_path.join(FACTORY_RESET_MARKER).exists() {
        return false;
    }
    let database = data_path.join(DATABASE_NAME);
    if !fs::symlink_metadata(&database)
        .as_ref()
        .is_ok_and(is_regular)
    {
        return false;
    }
    let Ok(connection) = rusqlite::Connection::open_with_flags(
        &database,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return false;
    };
    let _ = connection.busy_timeout(std::time::Duration::from_millis(250));
    let _ = connection.pragma_update(None, "trusted_schema", "OFF");
    crate::store::setting_from(&connection, "start_minimized")
        .ok()
        .flatten()
        .as_deref()
        .and_then(crate::store::parse_flag)
        .unwrap_or(false)
}

pub fn stdio_data_path(
    data: Option<PathBuf>,
    native_root: Option<PathBuf>,
    legacy_source: Option<&Path>,
    legacy_tunnel: Option<&Path>,
) -> Result<PathBuf> {
    let discovered_source = match data.as_ref() {
        Some(path) if legacy_source.is_none() => {
            discover_legacy_profiles(&[std::path::absolute(path)?])?
                .into_iter()
                .find(|candidate| candidate.recognized)
                .map(|candidate| candidate.data_path)
        }
        _ => None,
    };
    let source = legacy_source.or(discovered_source.as_deref());
    if source.is_none()
        && let Some(data) = data
    {
        if native_root.is_some() || legacy_tunnel.is_some() {
            return Err(RuntimeError::Input(
                "Choose one native data path or a profile to initialize".to_owned(),
            ));
        }
        return Ok(data);
    }
    let root = match native_root {
        Some(root) => root,
        None => default_root()?,
    };
    let inferred_tunnel = discovered_source
        .as_ref()
        .and_then(|_| default_legacy_tunnel_dir())
        .filter(|path| path.is_dir());
    Ok(initialize(&root, source, legacy_tunnel.or(inferred_tunnel.as_deref()))?.data_path)
}

pub fn initialize(
    root: &Path,
    legacy_profile: Option<&Path>,
    legacy_tunnel: Option<&Path>,
) -> Result<ActiveProfile> {
    initialize_profile(root, legacy_profile, legacy_tunnel, true)
}

pub fn initialize_fresh(root: &Path) -> Result<ActiveProfile> {
    initialize_profile(root, None, None, false)
}

pub fn resolve_or_list_legacy_profiles(
    root: &Path,
    legacy_profile: Option<&Path>,
    legacy_tunnel: Option<&Path>,
) -> Result<StartupProfileResolution> {
    match initialize(root, legacy_profile, legacy_tunnel) {
        Ok(active) => Ok(StartupProfileResolution::Ready(active)),
        Err(RuntimeError::MultipleLegacyProfiles(candidates)) => {
            Ok(StartupProfileResolution::MultipleLegacy(candidates))
        }
        Err(error) => Err(error),
    }
}

pub fn initialize_isolated(
    root: &Path,
    legacy_profile: Option<&Path>,
    legacy_tunnel: Option<&Path>,
) -> Result<ActiveProfile> {
    initialize_profile(root, legacy_profile, legacy_tunnel, false)
}

fn initialize_profile(
    root: &Path,
    legacy_profile: Option<&Path>,
    legacy_tunnel: Option<&Path>,
    discover_default: bool,
) -> Result<ActiveProfile> {
    if !root.is_absolute() {
        return Err(RuntimeError::Input(
            "The native profile folder must be absolute".to_owned(),
        ));
    }
    fs::create_dir_all(root)?;
    let root = dunce::canonicalize(root)?;
    let _lock = lock_profile_preparation(&root)?;
    if let Some(active) = read_active(&root)? {
        if let Some(source) = legacy_profile
            && Some(dunce::canonicalize(source)?) != active.source
        {
            return Err(RuntimeError::Conflict(
                "This native profile already uses a different source".to_owned(),
            ));
        }
        return Ok(active);
    }

    if let Some(active) = recover_missing_pointer(&root, legacy_profile)? {
        return Ok(active);
    }

    let source = if discover_default || legacy_profile.is_some() {
        choose_source(&root, legacy_profile)?
    } else {
        None
    };
    let active = match source {
        Some(source) => {
            let inferred = if legacy_profile.is_none() {
                default_legacy_tunnel_dir().filter(|path| path.is_dir())
            } else {
                None
            };
            let prepared =
                stage_legacy_profile(&source, &root, legacy_tunnel.or(inferred.as_deref()))?;
            let receipt = prepared
                .prepared_data_path
                .parent()
                .ok_or(RuntimeError::Unavailable)?
                .join("prepared.json");
            ActiveProfile {
                data_path: prepared.prepared_data_path,
                source: Some(prepared.source_data_path),
                upgrade_receipt: Some(receipt),
            }
        }
        None => {
            let staging = tempfile::Builder::new()
                .prefix("profile-")
                .tempdir_in(&root)?;
            let data_path = staging.path().join("data");
            Store::open(&data_path)?;
            let _ = staging.keep();
            ActiveProfile {
                data_path,
                source: None,
                upgrade_receipt: None,
            }
        }
    };
    validate_active(&root, &active)?;
    write_pointer(&root, &active, false)?;
    Ok(active)
}

/// A missing pointer is not proof of a new installation. Reuse only one
/// completed, verified generation; ambiguity must never create an empty profile
/// that makes existing settings appear lost. The preparation lock is held by
/// the caller throughout discovery and publication.
fn recover_missing_pointer(
    root: &Path,
    legacy_profile: Option<&Path>,
) -> Result<Option<ActiveProfile>> {
    let mut generation = None;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !is_generation_name(&entry.file_name()) {
            continue;
        }
        if generation.replace(entry.path()).is_some() {
            return Err(profile_recovery_error(
                "more than one profile generation exists",
            ));
        }
    }
    let Some(generation) = generation else {
        if profile_entry_exists(&root.join(DATABASE_NAME))?
            || profile_entry_exists(&root.join("data"))?
        {
            return Err(profile_recovery_error("unselected application data exists"));
        }
        return Ok(None);
    };
    if !fs::symlink_metadata(&generation)?.is_dir()
        || dunce::canonicalize(&generation)? != generation
    {
        return Err(profile_recovery_error(
            "the profile directory could not be verified",
        ));
    }
    // Without the commit pointer, a retained update preview cannot be
    // distinguished from a promoted update. Never choose it automatically.
    if profile_entry_exists(&generation.join("app-update-profile.json"))? {
        return Err(profile_recovery_error(
            "an app-update candidate needs explicit recovery",
        ));
    }
    let data_path = generation.join("data");
    let receipt = generation.join("prepared.json");
    let has_receipt = profile_entry_exists(&receipt)?;
    if !has_receipt && profile_entry_exists(&generation.join("legacy-backup"))? {
        // Legacy staging writes the receipt only after copying the database,
        // recovery files and secrets. A valid database alone is not a commit.
        return Err(profile_recovery_error("the legacy migration is incomplete"));
    }
    let source = if has_receipt {
        Some(
            crate::profiles::prepared_source(&data_path)?
                .ok_or_else(|| profile_recovery_error("the migration receipt is incomplete"))?,
        )
    } else {
        None
    };
    let active = ActiveProfile {
        data_path,
        upgrade_receipt: source.as_ref().map(|_| receipt),
        source,
    };
    if let Some(source) = legacy_profile
        && Some(dunce::canonicalize(source)?) != active.source
    {
        return Err(RuntimeError::Conflict(
            "This native profile already uses a different source".to_owned(),
        ));
    }
    validate_active(root, &active)?;
    // Do not race a running host or open a missing database with SQLite CREATE.
    let _owner = lock_profile_host(&active.data_path)?;
    let summary = crate::profiles::inspect_profile_summary(
        &active.data_path,
        crate::profiles::ProfileFlavor::NativeSetup,
        true,
    )?;
    if !summary.is_some_and(|summary| {
        summary.recognized && summary.flavor == crate::profiles::ProfileFlavor::NativeSetup
    }) {
        return Err(profile_recovery_error(
            "the native database is not recognized",
        ));
    }
    let database = crate::profiles::open_readonly_sqlite(&active.data_path.join(DATABASE_NAME))?;
    let integrity: String = database.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    if integrity != "ok" {
        return Err(profile_recovery_error("the native database needs repair"));
    }
    drop(database);
    write_pointer(root, &active, false)?;
    Ok(Some(active))
}

fn profile_entry_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn profile_recovery_error(reason: &str) -> RuntimeError {
    RuntimeError::Conflict(format!(
        "active-profile.json is missing and {reason}. Existing data was preserved; restore the profile record from backup before retrying."
    ))
}

fn active_profile_io(root: &Path, path: &Path, operation: &str, error: io::Error) -> RuntimeError {
    let relative = path.strip_prefix(root).unwrap_or(path);
    RuntimeError::Io(io::Error::new(
        error.kind(),
        format!("{operation} at {}: {error}", relative.display()),
    ))
}

fn write_pointer(root: &Path, active: &ActiveProfile, replace: bool) -> Result<()> {
    let mut temporary = tempfile::NamedTempFile::new_in(root)?;
    serde_json::to_writer(temporary.as_file_mut(), active)
        .map_err(|_| RuntimeError::Unavailable)?;
    temporary.as_file_mut().write_all(b"\n")?;
    temporary.as_file().sync_all()?;
    if replace {
        temporary
            .persist(root.join(POINTER))
            .map_err(|error| error.error)?;
    } else {
        temporary
            .persist_noclobber(root.join(POINTER))
            .map_err(|error| error.error)?;
    }
    Ok(())
}

fn remove_regular_file(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if is_regular(&metadata) => fs::remove_file(path)?,
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

/// Drop the legacy-migration provenance of a factory-reset profile.
///
/// A migrated 5.x profile remembers where it came from: the pointer carries
/// `source`/`upgradeReceipt`, and `<generation>/prepared.json` holds the receipt
/// itself. `remote_mcp::initialize_legacy()` resolves that receipt directly and
/// `backup::list()` follows it too, so wiping `<generation>/data` alone brought
/// the 5.x Remote MCP transport, the ngrok authtoken and the legacy backup list
/// straight back on the next start.
///
/// The pointer has to lose both fields in the same step as the receipt:
/// `validate_active` requires a named receipt to exist, so deleting the file
/// alone would leave the pointer permanently unverifiable.
pub(crate) fn clear_migration_source(data: &Path) -> Result<()> {
    // Unmanaged data directories have nothing to clear, and reading the
    // pointer also proves this generation is the one it selects.
    let Some(root) = managed_root_of(data)? else {
        return Ok(());
    };
    let active = read_active(&root)?.ok_or_else(invalid_pointer)?;
    if active.source.is_some() || active.upgrade_receipt.is_some() {
        let cleared = ActiveProfile {
            data_path: active.data_path.clone(),
            source: None,
            upgrade_receipt: None,
        };
        validate_active(&root, &cleared)?;
        write_pointer(&root, &cleared, true)?;
    }
    // Removed even when an earlier attempt already cleared the pointer and then
    // failed here: `prepared_source` reads this file, not the pointer.
    let generation = active.data_path.parent().ok_or_else(invalid_pointer)?;
    remove_regular_file(&generation.join("prepared.json"))
}

fn lock_profile_preparation(root: &Path) -> Result<File> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(root.join("prepare-profile.lock"))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(fs::TryLockError::WouldBlock) => {
                return Err(RuntimeError::Conflict(
                    "Another process is preparing this profile".to_owned(),
                ));
            }
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

pub(crate) fn lock_profile_host(data: &Path) -> Result<File> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(data.join(PROFILE_HOST_LOCK))?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(fs::TryLockError::WouldBlock) => Err(RuntimeError::ProfileLocked),
        Err(fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

fn choose_source(root: &Path, explicit: Option<&Path>) -> Result<Option<PathBuf>> {
    let inspected = explicit
        .map(Path::to_path_buf)
        .into_iter()
        .collect::<Vec<_>>();
    choose_source_from(root, explicit.is_some(), &inspected)
}

fn choose_source_from(
    root: &Path,
    explicit: bool,
    search_paths: &[PathBuf],
) -> Result<Option<PathBuf>> {
    let candidates = discover_legacy_profile_summaries(search_paths)?;
    let profiles = candidates
        .into_iter()
        .filter(|profile| !profile.data_path.starts_with(root))
        .collect::<Vec<_>>();
    let recognized = profiles
        .iter()
        .filter(|profile| profile.recognized)
        .cloned()
        .collect::<Vec<_>>();
    if recognized.len() > 1 {
        return Err(RuntimeError::MultipleLegacyProfiles(recognized));
    }
    if let Some(selected) = recognized.into_iter().next() {
        return Ok(Some(selected.data_path));
    }
    if !profiles.is_empty() {
        return Err(RuntimeError::Conflict(
            "The legacy profile format could not be confirmed. Its source is still available."
                .to_owned(),
        ));
    }
    if explicit {
        return Err(RuntimeError::NotFound(
            "The selected legacy profile was not found".to_owned(),
        ));
    }
    Ok(None)
}

pub(crate) fn read_active(root: &Path) -> Result<Option<ActiveProfile>> {
    let Some(active) = read_pointer_record(root)? else {
        return Ok(None);
    };
    validate_active(root, &active)?;
    Ok(Some(active))
}

/// Read a Portable pointer and repair the one thing that legitimately moves:
/// the drive letter and folder path of the extracted Portable root.
///
/// A USB stick mounted as `E:` on one launch and `F:` on the next leaves the
/// recorded absolute `dataPath` pointing at a drive that no longer exists, so
/// every Portable start failed with an unverifiable pointer even though the
/// generation itself was still there under `profiles/`.
#[cfg(any(windows, test))]
pub(crate) fn read_portable_active(profiles: &Path) -> Result<Option<ActiveProfile>> {
    let Some(active) = read_pointer_record(profiles)? else {
        return Ok(None);
    };
    if validate_active(profiles, &active).is_ok() {
        return Ok(Some(active));
    }
    let rebased = rebase_portable_active(profiles, &active)?;
    validate_active(profiles, &rebased)?;
    write_pointer(profiles, &rebased, true)?;
    Ok(Some(rebased))
}

/// Re-root a Portable generation under the current `profiles` directory.
///
/// Only the two trailing components are trusted (`profile-<id>/data`); every
/// earlier component is replaced, so an arbitrary or tampered absolute path
/// cannot be adopted by naming a generation that happens to exist.
#[cfg(any(windows, test))]
fn rebase_portable_active(profiles: &Path, active: &ActiveProfile) -> Result<ActiveProfile> {
    let generation = active
        .data_path
        .parent()
        .filter(|_| active.data_path.file_name() == Some(std::ffi::OsStr::new("data")))
        .and_then(Path::file_name)
        .filter(|name| is_generation_name(name))
        .ok_or_else(invalid_pointer)?;
    let data_path = profiles.join(generation).join("data");
    if dunce::canonicalize(&data_path).ok().as_deref() != Some(data_path.as_path()) {
        return Err(invalid_pointer());
    }
    let upgrade_receipt = active
        .upgrade_receipt
        .as_ref()
        .map(|_| profiles.join(generation).join("prepared.json"));
    Ok(ActiveProfile {
        data_path,
        source: active.source.clone(),
        upgrade_receipt,
    })
}

fn read_pointer_record(root: &Path) -> Result<Option<ActiveProfile>> {
    let pointer = root.join(POINTER);
    let metadata = match fs::symlink_metadata(&pointer) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !is_regular(&metadata) || metadata.len() > POINTER_LIMIT {
        return Err(invalid_pointer());
    }
    let mut contents = Vec::new();
    File::open(pointer)?
        .take(POINTER_LIMIT + 1)
        .read_to_end(&mut contents)?;
    if contents.len() as u64 > POINTER_LIMIT {
        return Err(invalid_pointer());
    }
    let active = serde_json::from_slice(&contents).map_err(|_| invalid_pointer())?;
    Ok(Some(active))
}

fn is_generation_name(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .is_some_and(|name| name.starts_with("profile-") && name.len() > 8)
}

fn validate_active(root: &Path, active: &ActiveProfile) -> Result<()> {
    let relative = active
        .data_path
        .strip_prefix(root)
        .map_err(|_| invalid_pointer())?;
    let mut names = relative.components();
    let valid_generation = matches!(names.next(), Some(Component::Normal(name))
        if is_generation_name(name));
    if !valid_generation
        || names.next() != Some(Component::Normal(std::ffi::OsStr::new("data")))
        || names.next().is_some()
    {
        return Err(invalid_pointer());
    }
    let resolved = dunce::canonicalize(&active.data_path).map_err(|error| {
        active_profile_io(
            root,
            &active.data_path,
            "resolve active profile directory",
            error,
        )
    })?;
    if resolved != active.data_path {
        return Err(invalid_pointer());
    }
    let database = active.data_path.join(DATABASE_NAME);
    let metadata = fs::symlink_metadata(&database).map_err(|error| {
        active_profile_io(root, &database, "inspect active profile database", error)
    })?;
    if !is_regular(&metadata) {
        return Err(invalid_pointer());
    }
    let parent = active.data_path.parent().ok_or_else(invalid_pointer)?;
    match (&active.source, &active.upgrade_receipt) {
        (None, None) => (),
        (Some(source), Some(receipt))
            if source.is_absolute()
                && !source.starts_with(root)
                && *receipt == parent.join("prepared.json") =>
        {
            let metadata = fs::symlink_metadata(receipt).map_err(|error| {
                active_profile_io(root, receipt, "inspect profile migration receipt", error)
            })?;
            if !is_regular(&metadata) {
                return Err(invalid_pointer());
            }
        }
        _ => return Err(invalid_pointer()),
    }
    Ok(())
}

/// The root-managed profile root that `data` is the verified active generation
/// of, if any.
///
/// A root launch (`--data-root`, the default root, Portable) keeps one instance
/// lock for the whole root, so an update or import that moves the active
/// generation still activates the window that is already open. A launch that
/// names the same generation through `--data-path` — the path the Desktop
/// exposes as `profilePath` and in `stdioCommand` — has to lock that same root,
/// or it opens a second primary on the same database.
pub fn managed_root_of(data: &Path) -> Result<Option<PathBuf>> {
    let Some(generation) = data.parent() else {
        return Ok(None);
    };
    let managed = generation
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("profile-"))
        .is_some_and(|suffix| !suffix.is_empty());
    if !managed || data.file_name() != Some(std::ffi::OsStr::new("data")) {
        return Ok(None);
    }
    let Some(root) = generation.parent() else {
        return Ok(None);
    };
    let Ok(Some(active)) = read_active(root) else {
        return Ok(None);
    };
    let verified = dunce::canonicalize(data)
        .ok()
        .is_some_and(|data| data == active.data_path);
    Ok(verified.then(|| root.to_path_buf()))
}

fn invalid_pointer() -> RuntimeError {
    RuntimeError::Conflict("The active native profile record could not be verified".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn write_legacy_db(dir: &Path, setting_val: &str) -> Result<()> {
        fs::create_dir_all(dir)?;
        let db = Connection::open(dir.join(DATABASE_NAME))?;
        db.execute_batch(include_str!(
            "../../../packages/storage/src/migrations/001_initial.sql"
        ))?;
        db.execute_batch(
            "CREATE TABLE schema_migrations (id TEXT PRIMARY KEY NOT NULL);
             INSERT INTO schema_migrations VALUES ('001_initial');",
        )?;
        db.execute(
            "INSERT INTO settings (key, value) VALUES ('ui_locale', ?1)",
            [setting_val],
        )?;
        Ok(())
    }

    #[test]
    fn multiple_legacy_profiles_return_candidates_for_explicit_selection_or_fresh_start()
    -> Result<()> {
        let sandbox = tempfile::tempdir()?;
        let base = dunce::canonicalize(sandbox.path())?;
        let first = base.join("config-lnwjud");
        let second = base.join("share-lnwjud");
        let native_root = base.join("native");
        write_legacy_db(&first, "th")?;
        write_legacy_db(&second, "en")?;

        let err = choose_source_from(&native_root, false, &[first.clone(), second.clone()])
            .expect_err("expected ambiguity error");
        let RuntimeError::MultipleLegacyProfiles(candidates) = err else {
            panic!("expected MultipleLegacyProfiles error, got {err:?}");
        };
        assert_eq!(candidates.len(), 2);
        assert!(
            candidates
                .iter()
                .all(|c| c.recognized && c.settings_count == 1)
        );

        let chosen = initialize_isolated(&native_root, Some(&second), None)?;
        assert_eq!(chosen.source, Some(second));
        assert_eq!(
            Store::open(&chosen.data_path)?
                .setting("ui_locale")?
                .as_deref(),
            Some("en")
        );

        let fresh_root = base.join("native-fresh");
        let fresh = initialize_fresh(&fresh_root)?;
        assert_eq!(fresh.source, None);
        assert_eq!(Store::open(&fresh.data_path)?.list_workspaces()?.len(), 0);
        Ok(())
    }

    #[test]
    fn missing_profile_pointer_recovers_the_only_completed_generation() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("native");
        let active = initialize_isolated(&root, None, None)?;
        let project = fixture.path().join("project");
        fs::create_dir(&project)?;
        let workspace = {
            let store = Store::open(&active.data_path)?;
            {
                let connection = store.connection()?;
                crate::store::write_setting(&connection, "ui_locale", "en")?;
            }
            store.register_workspace(&project)?
        };
        let original = fs::read(active.data_path.join(DATABASE_NAME))?;
        fs::remove_file(root.join(POINTER))?;
        let owner = lock_profile_host(&active.data_path)?;
        assert!(matches!(
            initialize_isolated(&root, None, None),
            Err(RuntimeError::ProfileLocked)
        ));
        assert!(!root.join(POINTER).exists());
        drop(owner);

        let recovered = initialize_isolated(&root, None, None)?;
        assert_eq!(recovered, active);
        assert_eq!(fs::read(active.data_path.join(DATABASE_NAME))?, original);
        let store = Store::open(&recovered.data_path)?;
        assert_eq!(store.setting("ui_locale")?.as_deref(), Some("en"));
        assert_eq!(store.list_workspaces()?, vec![workspace]);
        drop(store);
        assert_eq!(initialize_isolated(&root, None, None)?, active);
        Ok(())
    }

    #[test]
    fn missing_profile_pointer_preserves_completed_legacy_migration() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("native");
        let legacy = fixture.path().join("legacy");
        write_legacy_db(&legacy, "en")?;
        let active = initialize_isolated(&root, Some(&legacy), None)?;
        let receipt = fs::read(active.upgrade_receipt.as_ref().unwrap())?;
        fs::remove_dir_all(&legacy)?;
        fs::remove_file(root.join(POINTER))?;

        let recovered = initialize_isolated(&root, None, None)?;
        assert_eq!(recovered, active);
        assert_eq!(
            fs::read(recovered.upgrade_receipt.as_ref().unwrap())?,
            receipt
        );
        assert_eq!(
            Store::open(&recovered.data_path)?
                .setting("ui_locale")?
                .as_deref(),
            Some("en")
        );
        Ok(())
    }

    #[test]
    fn missing_profile_pointer_rejects_a_migration_without_its_commit_receipt() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("native");
        let legacy = fixture.path().join("legacy");
        write_legacy_db(&legacy, "en")?;
        let active = initialize_isolated(&root, Some(&legacy), None)?;
        let database = active.data_path.join(DATABASE_NAME);
        let original = fs::read(&database)?;
        fs::remove_file(active.upgrade_receipt.as_ref().unwrap())?;
        fs::remove_file(root.join(POINTER))?;
        let entries = fs::read_dir(&root)?.count();

        let error = initialize_isolated(&root, None, None).unwrap_err();
        assert_eq!(error.code(), "CONFLICT");
        assert!(error.to_string().contains("legacy migration is incomplete"));
        assert!(!root.join(POINTER).exists());
        assert_eq!(fs::read_dir(&root)?.count(), entries);
        assert_eq!(fs::read(database)?, original);
        Ok(())
    }

    #[test]
    fn missing_profile_pointer_does_not_choose_ambiguous_or_unfinished_generations() -> Result<()> {
        for unfinished_update in [false, true] {
            let fixture = tempfile::tempdir()?;
            let root = fixture.path().join("native");
            let active = initialize_isolated(&root, None, None)?;
            if unfinished_update {
                fs::write(
                    active
                        .data_path
                        .parent()
                        .unwrap()
                        .join("app-update-profile.json"),
                    serde_json::to_vec(&active).unwrap(),
                )?;
            } else {
                fs::create_dir(root.join("profile-another-generation"))?;
            }
            fs::remove_file(root.join(POINTER))?;
            let before = fs::read(active.data_path.join(DATABASE_NAME))?;
            let entries = fs::read_dir(&root)?.count();

            let error = initialize_isolated(&root, None, None).expect_err(
                "ambiguous or unfinished data must not be replaced by an empty profile",
            );
            assert_eq!(error.code(), "CONFLICT");
            assert!(!root.join(POINTER).exists());
            assert_eq!(fs::read_dir(&root)?.count(), entries);
            assert_eq!(fs::read(active.data_path.join(DATABASE_NAME))?, before);
        }
        Ok(())
    }

    #[test]
    fn missing_profile_pointer_preserves_damaged_or_missing_database() -> Result<()> {
        for missing in [true, false] {
            let fixture = tempfile::tempdir()?;
            let root = fixture.path().join("native");
            let active = initialize_isolated(&root, None, None)?;
            let database = active.data_path.join(DATABASE_NAME);
            if missing {
                fs::remove_file(&database)?;
            } else {
                fs::write(&database, b"damaged-but-preserve-these-bytes")?;
            }
            fs::remove_file(root.join(POINTER))?;
            let entries = fs::read_dir(&root)?.count();

            assert!(initialize_isolated(&root, None, None).is_err());
            assert!(!root.join(POINTER).exists());
            assert_eq!(fs::read_dir(&root)?.count(), entries);
            if missing {
                assert!(!database.exists());
            } else {
                assert_eq!(fs::read(&database)?, b"damaged-but-preserve-these-bytes");
            }
        }
        Ok(())
    }

    #[test]
    fn active_profile_missing_database_reports_the_component_without_resetting_data() -> Result<()>
    {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("native");
        let active = initialize_isolated(&root, None, None)?;
        let pointer = fs::read(root.join(POINTER))?;
        fs::remove_file(active.data_path.join(DATABASE_NAME))?;

        let error = initialize_isolated(&root, None, None).unwrap_err();
        assert_eq!(error.code(), "NOT_FOUND");
        assert!(
            error.to_string().contains("active profile database"),
            "{error}"
        );
        assert!(error.to_string().contains(DATABASE_NAME), "{error}");
        assert_eq!(fs::read(root.join(POINTER))?, pointer);
        assert!(!active.data_path.join(DATABASE_NAME).exists());
        Ok(())
    }

    #[test]
    fn start_minimized_reads_without_creating_database_and_prep_lock_retries() -> Result<()> {
        let sandbox = tempfile::tempdir()?;
        let empty = sandbox.path().join("empty");
        fs::create_dir_all(&empty)?;
        assert!(!start_minimized(&empty));
        assert!(!empty.join(DATABASE_NAME).exists());

        let store = Store::open(&empty)?;
        {
            let connection = store.connection()?;
            crate::store::write_setting(&connection, "start_minimized", "true")?;
        }
        assert!(start_minimized(&empty));

        // Every spelling `settings::read()` accepts has to count here too: the
        // preference and this check must never disagree about being enabled.
        for flag in ["1", "yes", "on", "TRUE", " True "] {
            {
                let connection = store.connection()?;
                crate::store::write_setting(&connection, "start_minimized", flag)?;
            }
            assert!(start_minimized(&empty), "start_minimized ignored {flag:?}");
        }
        {
            let connection = store.connection()?;
            crate::store::write_setting(&connection, "start_minimized", "no")?;
        }
        assert!(!start_minimized(&empty));

        // The profile that would run is not the one holding the preference: a
        // pending reset wipes it, so the next start must show the window.
        {
            let connection = store.connection()?;
            crate::store::write_setting(&connection, "start_minimized", "true")?;
        }
        fs::write(empty.join(FACTORY_RESET_MARKER), b"{\"version\":1}\n")?;
        assert!(!start_minimized(&empty));
        fs::remove_file(empty.join(FACTORY_RESET_MARKER))?;
        assert!(start_minimized(&empty));

        let prep_root = sandbox.path().join("prep");
        fs::create_dir_all(&prep_root)?;
        let held = lock_profile_preparation(&prep_root)?;
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            drop(held);
        });
        let reacquired = lock_profile_preparation(&prep_root)?;
        drop(reacquired);
        releaser.join().unwrap();
        Ok(())
    }
}
