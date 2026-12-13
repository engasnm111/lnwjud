#[cfg(any(windows, target_os = "linux"))]
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
};

use clap::Parser;
use lnwjud_runtime::desktop_profile;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tauri::{Context, Wry, utils::assets::AssetKey};
use tempfile::NamedTempFile;

/// Lock namespace inside a standalone `--data-path` directory.
///
/// The data directory itself cannot be the lock identity: `--data-root` on the
/// same directory manages a generation underneath it, and both launches would
/// then share one single-instance lock while opening different databases.
const INSTANCE_LOCK_NAMESPACE: &str = "instance-lock";

#[derive(Parser)]
#[command(version, about = "lnwjud desktop")]
pub struct Args {
    #[command(flatten)]
    pub profile: Profile,
    /// Report the executable's embedded renderer identity and exit.
    #[arg(long, exclusive = true, value_name = "ABSOLUTE_FILE")]
    pub desktop_build_info: Option<PathBuf>,
    /// Internal worker entry point for a verified, staged Windows update.
    #[cfg(windows)]
    #[arg(long, hide = true, exclusive = true)]
    pub apply_staged_app_update: bool,
    #[cfg(windows)]
    #[arg(long, hide = true, exclusive = true)]
    pub apply_staged_portable_update: bool,
    #[cfg(target_os = "linux")]
    #[arg(long, hide = true, exclusive = true)]
    pub apply_staged_appimage_update: bool,
    #[cfg(windows)]
    #[arg(long, hide = true, requires = "portable_root")]
    pub portable_executable: Option<PathBuf>,
    /// Internal entry point launched through the interactive Windows shell.
    #[cfg(windows)]
    #[arg(long, hide = true)]
    pub legacy_update_launch: bool,
    /// Create a file after the original React renderer initializes.
    #[arg(long, env = "LNWJUD_DESKTOP_READY", value_name = "ABSOLUTE_FILE")]
    pub ready_file: Option<PathBuf>,
}

#[derive(clap::Args, Clone)]
pub struct Profile {
    /// Use an existing native data directory directly.
    #[arg(
        long,
        conflicts_with_all = ["data_root", "legacy_profile", "legacy_tunnel"],
        value_name = "ABSOLUTE_DIR"
    )]
    pub data_path: Option<PathBuf>,
    /// Prepare or open an isolated native profile root.
    #[arg(long, value_name = "ABSOLUTE_DIR")]
    pub data_root: Option<PathBuf>,
    /// Import this existing lnwjud profile into the native profile root.
    #[arg(long, value_name = "ABSOLUTE_DIR")]
    legacy_profile: Option<PathBuf>,
    /// Include this legacy tunnel directory in a profile import.
    #[arg(long, requires = "legacy_profile", value_name = "ABSOLUTE_DIR")]
    legacy_tunnel: Option<PathBuf>,
    #[cfg(any(windows, target_os = "linux"))]
    #[arg(long, hide = true, conflicts_with_all = ["data_path", "data_root", "legacy_profile", "legacy_tunnel"])]
    pub staged_app_profile: Option<PathBuf>,
    #[cfg(windows)]
    #[arg(long, hide = true, conflicts_with_all = ["data_path", "data_root", "legacy_profile", "legacy_tunnel"])]
    pub portable_root: Option<PathBuf>,
}

impl Args {
    pub fn validate_paths(&self) -> io::Result<()> {
        for (option, path) in [
            ("--data-path", &self.profile.data_path),
            ("--data-root", &self.profile.data_root),
            ("--legacy-profile", &self.profile.legacy_profile),
            ("--legacy-tunnel", &self.profile.legacy_tunnel),
            ("--desktop-build-info", &self.desktop_build_info),
            ("--ready-file", &self.ready_file),
        ] {
            if path.as_ref().is_some_and(|path| !path.is_absolute()) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{option} requires an absolute path"),
                ));
            }
        }
        #[cfg(windows)]
        if [&self.portable_executable, &self.profile.portable_root]
            .into_iter()
            .flatten()
            .any(|path| !path.is_absolute())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Portable profile paths must be absolute",
            ));
        }
        #[cfg(any(windows, target_os = "linux"))]
        if self
            .profile
            .staged_app_profile
            .as_ref()
            .is_some_and(|path| !path.is_absolute())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "The staged profile path must be absolute",
            ));
        }
        Ok(())
    }
}

/// `--staged-app-profile` is a launch-time hint that names the profile copy an
/// in-app update started with. It describes the live profile only until that
/// copy is promoted; after promotion the process still carries the argument on
/// every clone of its [`Profile`], so resolution has to fall back to the active
/// profile pointer instead of reopening the superseded generation.
///
/// Without this latch a promoted process that later rebinds its runtime — a
/// Portable import, backup restore or factory reset — reopened the replaced
/// generation, and the update preview it reports then never ends.
#[cfg(any(windows, target_os = "linux"))]
static STAGED_APP_PROFILE_ACTIVATED: AtomicBool = AtomicBool::new(false);

/// Records that this process's staged app-update profile has been promoted.
#[cfg(any(windows, target_os = "linux"))]
pub fn mark_staged_app_profile_activated() {
    STAGED_APP_PROFILE_ACTIVATED.store(true, Ordering::Release);
}

/// True once the staged app-update profile of this process has been promoted.
#[cfg(any(windows, target_os = "linux"))]
pub fn staged_app_profile_activated() -> bool {
    STAGED_APP_PROFILE_ACTIVATED.load(Ordering::Acquire)
}

impl Profile {
    /// Resolves the staged app-update copy while it is still awaiting
    /// promotion.
    ///
    /// `activated` is the process-level promotion latch. Taking it as a
    /// parameter keeps the fall-through testable without flipping global state.
    #[cfg(any(windows, target_os = "linux"))]
    fn pending_staged_app_profile(
        &self,
        activated: bool,
    ) -> lnwjud_runtime::Result<Option<PathBuf>> {
        let Some(data) = self.staged_app_profile.as_ref().filter(|_| !activated) else {
            return Ok(None);
        };
        let data = desktop_profile::resolve_app_update_profile(data)?;
        #[cfg(windows)]
        if let Some(root) = &self.portable_root {
            let previous = desktop_profile::initialize_windows_portable(root)?.data_path;
            if previous.parent().and_then(Path::parent) != data.parent().and_then(Path::parent) {
                return Err(lnwjud_runtime::RuntimeError::Denied(
                    "The staged profile does not belong to this portable installation".to_owned(),
                ));
            }
        }
        Ok(Some(data))
    }

    pub fn resolve(&self) -> lnwjud_runtime::Result<PathBuf> {
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(data) = self.pending_staged_app_profile(staged_app_profile_activated())? {
            return Ok(data);
        }
        #[cfg(windows)]
        if let Some(root) = &self.portable_root {
            return Ok(desktop_profile::initialize_windows_portable(root)?.data_path);
        }
        if let Some(data) = &self.data_path {
            return Ok(data.clone());
        }
        let source = self.legacy_profile.as_deref();
        let tunnel = self.legacy_tunnel.as_deref();
        let profile = if let Some(root) = &self.data_root {
            desktop_profile::initialize_isolated(root, source, tunnel)?
        } else {
            desktop_profile::initialize(&desktop_profile::default_root()?, source, tunnel)?
        };
        Ok(profile.data_path)
    }

    pub fn isolated_root(&self) -> Option<&Path> {
        #[cfg(windows)]
        if let Some(root) = &self.portable_root {
            return Some(root);
        }
        self.data_root.as_deref().or(self.data_path.as_deref())
    }

    pub fn instance_lock_dir(&self) -> lnwjud_runtime::Result<PathBuf> {
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(resolved) = self.pending_staged_app_profile(staged_app_profile_activated())? {
            #[cfg(windows)]
            if let Some(root) = &self.portable_root {
                desktop_profile::initialize_windows_portable(root)?;
                return Ok(std::fs::canonicalize(root.join("profiles"))?);
            }
            let lock_root = resolved.parent().and_then(Path::parent).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "staged app profile has no lock root",
                )
            })?;
            return Ok(std::fs::canonicalize(lock_root)?);
        }
        #[cfg(windows)]
        if let Some(root) = &self.portable_root {
            desktop_profile::initialize_windows_portable(root)?;
            return Ok(std::fs::canonicalize(root.join("profiles"))?);
        }
        if let Some(data) = &self.data_path {
            // `--data-path` names the active generation the Desktop itself
            // publishes. Locking that generation instead of its root let a
            // relaunch become a second primary on the database the running
            // window already owns, so resolve it to the managing root first.
            if let Some(root) = desktop_profile::managed_root_of(data)? {
                std::fs::create_dir_all(&root)?;
                return Ok(std::fs::canonicalize(root)?);
            }
            // A standalone data directory is its own profile. A `--data-root`
            // pointed at the same directory manages a generation underneath it,
            // so the shared directory cannot be the lock identity for both.
            let namespace = data.join(INSTANCE_LOCK_NAMESPACE);
            std::fs::create_dir_all(&namespace)?;
            return Ok(std::fs::canonicalize(namespace)?);
        }
        if let Some(root) = &self.data_root {
            std::fs::create_dir_all(root)?;
            return Ok(std::fs::canonicalize(root)?);
        }
        let root = desktop_profile::default_root()?;
        std::fs::create_dir_all(&root)?;
        Ok(std::fs::canonicalize(root)?)
    }

    pub fn can_prompt_legacy_choice(&self) -> bool {
        let non_default_target = {
            #[cfg(windows)]
            {
                if self.portable_root.is_some() {
                    return false;
                }
            }
            #[cfg(any(windows, target_os = "linux"))]
            {
                if self.staged_app_profile.is_some() {
                    return false;
                }
            }
            false
        };
        !non_default_target
            && self.data_path.is_none()
            && self.data_root.is_none()
            && self.legacy_profile.is_none()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BuildInfo {
    schema_version: u8,
    product: &'static str,
    host: &'static str,
    version: &'static str,
    renderer: &'static str,
    renderer_entry: &'static str,
    renderer_sha256: String,
    release_ready: bool,
    #[cfg(windows)]
    #[serde(skip_serializing_if = "Option::is_none")]
    windows_containment: Option<serde_json::Value>,
}

pub fn write_build_info(context: &Context<Wry>, path: &Path) -> io::Result<()> {
    let mut keys: Vec<_> = context.assets().iter().map(|(key, _)| key).collect();
    keys.sort_unstable();
    if !keys.iter().any(|key| key == "/index.html") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The desktop executable has no embedded renderer entry",
        ));
    }
    let mut digest = Sha256::new();
    for key in keys {
        let asset = context
            .assets()
            .get(&AssetKey::from(key.as_ref()))
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "Unreadable embedded asset")
            })?;
        digest.update((key.len() as u64).to_be_bytes());
        digest.update(key.as_bytes());
        digest.update(Sha256::digest(&asset));
    }
    let receipt = BuildInfo {
        schema_version: 1,
        product: "lnwjud-desktop",
        host: "tauri",
        version: env!("CARGO_PKG_VERSION"),
        renderer: "original-react",
        renderer_entry: "apps/desktop/src/renderer/main.tsx",
        renderer_sha256: digest
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
        release_ready: cfg!(not(debug_assertions))
            && option_env!("LNWJUD_DESKTOP_RELEASE_READY") == Some("1"),
        #[cfg(windows)]
        windows_containment: lnwjud_runtime::windows_deploy::bundled_service_pin()
            .map(serde_json::to_value)
            .transpose()?,
    };
    write_new(path, &serde_json::to_vec(&receipt)?)
}

pub fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Missing output directory"))?;
    let mut output = NamedTempFile::new_in(parent)?;
    output.write_all(bytes)?;
    output.as_file().sync_all()?;
    output
        .persist_noclobber(path)
        .map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_lock_dir_isolates_explicit_profile_targets() {
        let sandbox = tempfile::tempdir().unwrap();
        let data_root = sandbox.path().join("root");
        let args = Args::parse_from([
            "lnwjud".as_ref(),
            "--data-root".as_ref(),
            data_root.as_os_str(),
        ]);
        assert_eq!(
            args.profile.instance_lock_dir().unwrap(),
            std::fs::canonicalize(&data_root).unwrap()
        );

        let data_path = sandbox.path().join("direct");
        let args = Args::parse_from([
            "lnwjud".as_ref(),
            "--data-path".as_ref(),
            data_path.as_os_str(),
        ]);
        assert_eq!(
            args.profile.instance_lock_dir().unwrap(),
            std::fs::canonicalize(data_path.join(INSTANCE_LOCK_NAMESPACE)).unwrap()
        );
    }

    fn lock_dir_for(argument: &str, path: &Path) -> PathBuf {
        let args = Args::parse_from(["lnwjud".as_ref(), argument.as_ref(), path.as_os_str()]);
        args.profile.instance_lock_dir().unwrap()
    }

    /// The Desktop publishes the active generation as `profilePath` and in
    /// `stdioCommand`. Relaunching with `--data-path` at that path used to lock
    /// the generation itself, so it became a second primary on the database the
    /// running window already owned instead of activating it.
    #[test]
    fn an_active_data_path_shares_the_instance_lock_of_its_profile_root() {
        let sandbox = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(sandbox.path()).unwrap();
        let active = desktop_profile::initialize_isolated(&root, None, None).unwrap();

        let root_lock = lock_dir_for("--data-root", &root);
        let data_lock = lock_dir_for("--data-path", &active.data_path);
        assert_eq!(root_lock, root);
        assert_eq!(data_lock, root_lock);
    }

    /// `--data-root X` manages `X/profile-<generation>/data`, which is a
    /// different database from `--data-path X`. Sharing the directory as the
    /// lock identity activated the window showing the other profile.
    #[test]
    fn a_standalone_data_path_does_not_share_a_lock_with_a_data_root_beside_it() {
        let sandbox = tempfile::tempdir().unwrap();
        let shared = std::fs::canonicalize(sandbox.path()).unwrap();

        let root_lock = lock_dir_for("--data-root", &shared);
        let data_lock = lock_dir_for("--data-path", &shared);
        assert_eq!(
            data_lock,
            std::fs::canonicalize(shared.join(INSTANCE_LOCK_NAMESPACE)).unwrap()
        );
        assert_ne!(data_lock, root_lock);
    }

    /// A generation that the root no longer points at is not the profile the
    /// root launches, so it keeps its own lock instead of activating a window
    /// that shows a different database.
    #[test]
    fn a_superseded_generation_keeps_its_own_instance_lock() {
        let sandbox = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(sandbox.path()).unwrap();
        let original = desktop_profile::initialize_isolated(&root, None, None).unwrap();
        let replacement = superseded_generation(&root, &original.data_path);

        assert_eq!(
            lock_dir_for("--data-path", &original.data_path),
            std::fs::canonicalize(original.data_path.join(INSTANCE_LOCK_NAMESPACE)).unwrap()
        );
        assert_eq!(lock_dir_for("--data-path", &replacement), root);
    }

    /// Creates a second generation and repoints the root at it, as an in-app
    /// update does when it promotes its staged copy.
    ///
    /// The paths are built from the generation the loader itself wrote rather
    /// than from a fresh `canonicalize`, so the pointer records exactly the
    /// spelling `validate_active` recomputes.
    fn superseded_generation(_root: &Path, previous: &Path) -> PathBuf {
        let managed_root = previous.parent().unwrap().parent().unwrap();
        let data = managed_root.join("profile-replacement").join("data");
        std::fs::create_dir_all(&data).unwrap();
        lnwjud_runtime::store::Store::open(&data).unwrap();
        std::fs::write(
            managed_root.join("active-profile.json"),
            serde_json::json!({ "dataPath": data }).to_string(),
        )
        .unwrap();
        assert!(previous.exists(), "the superseded generation still exists");
        data
    }

    #[cfg(windows)]
    #[test]
    fn instance_lock_dir_uses_portable_profiles_directory() {
        let sandbox = tempfile::tempdir().unwrap();
        let portable_root = sandbox.path().join("lnwjud-portable");
        std::fs::create_dir_all(&portable_root).unwrap();
        std::fs::write(
            portable_root.join("portable-layout.txt"),
            b"lnwjud-portable-v1",
        )
        .unwrap();
        let args = Args::parse_from([
            "lnwjud".as_ref(),
            "--portable-root".as_ref(),
            portable_root.as_os_str(),
        ]);
        assert_eq!(
            args.profile.instance_lock_dir().unwrap(),
            std::fs::canonicalize(portable_root.join("profiles")).unwrap()
        );
    }

    /// `--staged-app-profile` outlives the update it launched. Resolving it
    /// after promotion reopened the replaced generation and every operation
    /// that rebinds the runtime kept reporting an unfinished update preview.
    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn a_promoted_staged_app_profile_falls_through_to_the_active_profile() {
        use lnwjud_runtime::desktop_profile::{AppUpdateProfile, initialize_isolated};

        let sandbox = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(sandbox.path()).unwrap();
        let original = initialize_isolated(&root, None, None).unwrap();
        let profile = |staged_app_profile: Option<PathBuf>| {
            #[cfg(windows)]
            let portable_root = None;
            Profile {
                data_path: None,
                data_root: Some(root.clone()),
                legacy_profile: None,
                legacy_tunnel: None,
                staged_app_profile,
                #[cfg(windows)]
                portable_root,
            }
        };

        let staged = AppUpdateProfile::prepare(&root).unwrap();
        let candidate = staged.candidate_path().to_owned();
        let pending = profile(Some(candidate.clone()));
        assert_eq!(
            pending.pending_staged_app_profile(false).unwrap(),
            Some(candidate.clone())
        );
        // A path without the update marker is never treated as staged.
        assert!(
            profile(Some(original.data_path.clone()))
                .pending_staged_app_profile(false)
                .is_err()
        );

        staged.promote().unwrap();
        assert_eq!(profile(None).resolve().unwrap(), candidate);
        assert_eq!(pending.pending_staged_app_profile(true).unwrap(), None);

        // A second preparation replaces the promoted generation the way a
        // Portable import does; the launch argument is stale from then on.
        AppUpdateProfile::prepare(&root).unwrap().promote().unwrap();
        let replacement = profile(None).resolve().unwrap();
        assert_ne!(replacement, candidate);
        assert_eq!(
            profile(Some(candidate.clone()))
                .pending_staged_app_profile(true)
                .unwrap(),
            None
        );

        // The latch is process-wide, so this test is the only one that flips
        // it: `resolve` must follow the active pointer from now on instead of
        // reopening the replaced generation.
        mark_staged_app_profile_activated();
        assert_eq!(profile(Some(candidate)).resolve().unwrap(), replacement);
    }
}
