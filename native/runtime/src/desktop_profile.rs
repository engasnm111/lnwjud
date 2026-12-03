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
        default_legacy_tunnel_dir, discover_legacy_profiles, is_regular, stage_legacy_profile,
    },
    store::{DATABASE_NAME, Store},
};

#[cfg(any(windows, target_os = "linux", test))]
mod update;
#[cfg(windows)]
pub use update::initialize_windows_portable;
#[cfg(any(windows, target_os = "linux"))]
pub(crate) use update::pending_app_update_profile;
#[cfg(any(windows, target_os = "linux"))]
pub use update::{AppUpdateProfile, app_update_profile_is_active, resolve_app_update_profile};

const POINTER: &str = "active-profile.json";
const POINTER_LIMIT: u64 = 32 * 1024;
pub(crate) const PROFILE_HOST_LOCK: &str = "profile-host.lock";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ActiveProfile {
    pub data_path: PathBuf,
    pub source: Option<PathBuf>,
    pub upgrade_receipt: Option<PathBuf>,
}

pub fn default_root() -> Result<PathBuf> {
    directories::BaseDirs::new()
        .map(|dirs| dirs.data_dir().join("lnwjud-native"))
        .ok_or(RuntimeError::Unavailable)
}

pub fn start_minimized(data_path: &Path) -> bool {
    Store::open(data_path)
        .ok()
        .and_then(|store| store.setting("start_minimized").ok().flatten())
        .as_deref()
        == Some("true")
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
    let mut temporary = tempfile::NamedTempFile::new_in(&root)?;
    serde_json::to_writer(temporary.as_file_mut(), &active)
        .map_err(|_| RuntimeError::Unavailable)?;
    temporary.as_file_mut().write_all(b"\n")?;
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(root.join(POINTER))
        .map_err(|error| error.error)?;
    Ok(active)
}

fn lock_profile_preparation(root: &Path) -> Result<File> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(root.join("prepare-profile.lock"))?;
    lock.try_lock().map_err(|_| {
        RuntimeError::Conflict("Another process is preparing this profile".to_owned())
    })?;
    Ok(lock)
}

pub(crate) fn lock_profile_host(data: &Path) -> Result<File> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(data.join(PROFILE_HOST_LOCK))?;
    lock.try_lock().map_err(|_| {
        RuntimeError::Conflict("A native runtime already owns this profile".to_owned())
    })?;
    Ok(lock)
}

fn choose_source(root: &Path, explicit: Option<&Path>) -> Result<Option<PathBuf>> {
    let inspected = explicit
        .map(Path::to_path_buf)
        .into_iter()
        .collect::<Vec<_>>();
    let candidates = discover_legacy_profiles(&inspected)?;
    let mut profiles = candidates
        .into_iter()
        .filter(|profile| !profile.data_path.starts_with(root));
    let first = profiles.next();
    if profiles.next().is_some() {
        return Err(RuntimeError::Conflict(
            "More than one legacy profile was found. Choose the profile to import.".to_owned(),
        ));
    }
    match first {
        Some(profile) if profile.recognized => Ok(Some(profile.data_path)),
        Some(_) => Err(RuntimeError::Conflict(
            "The legacy profile format could not be confirmed. Its source is still available."
                .to_owned(),
        )),
        None if explicit.is_some() => Err(RuntimeError::NotFound(
            "The selected legacy profile was not found".to_owned(),
        )),
        None => Ok(None),
    }
}

fn read_active(root: &Path) -> Result<Option<ActiveProfile>> {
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
    validate_active(root, &active)?;
    Ok(Some(active))
}

fn validate_active(root: &Path, active: &ActiveProfile) -> Result<()> {
    let relative = active
        .data_path
        .strip_prefix(root)
        .map_err(|_| invalid_pointer())?;
    let mut names = relative.components();
    let valid_generation = matches!(names.next(), Some(Component::Normal(name))
        if name.to_str().is_some_and(|name| name.starts_with("profile-") && name.len() > 8));
    if !valid_generation
        || names.next() != Some(Component::Normal(std::ffi::OsStr::new("data")))
        || names.next().is_some()
        || dunce::canonicalize(&active.data_path)? != active.data_path
        || !is_regular(&fs::symlink_metadata(active.data_path.join(DATABASE_NAME))?)
    {
        return Err(invalid_pointer());
    }
    let parent = active.data_path.parent().ok_or_else(invalid_pointer)?;
    match (&active.source, &active.upgrade_receipt) {
        (None, None) => (),
        (Some(source), Some(receipt))
            if source.is_absolute()
                && !source.starts_with(root)
                && *receipt == parent.join("prepared.json")
                && is_regular(&fs::symlink_metadata(receipt)?) => {}
        _ => return Err(invalid_pointer()),
    }
    Ok(())
}

fn invalid_pointer() -> RuntimeError {
    RuntimeError::Conflict("The active native profile record could not be verified".to_owned())
}
