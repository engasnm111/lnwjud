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

impl Profile {
    pub fn resolve(&self) -> lnwjud_runtime::Result<PathBuf> {
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(data) = &self.staged_app_profile {
            let data = desktop_profile::resolve_app_update_profile(data)?;
            #[cfg(windows)]
            if let Some(root) = &self.portable_root {
                let previous = desktop_profile::initialize_windows_portable(root)?.data_path;
                if previous.parent().and_then(Path::parent) != data.parent().and_then(Path::parent)
                {
                    return Err(lnwjud_runtime::RuntimeError::Denied(
                        "The staged profile does not belong to this portable installation"
                            .to_owned(),
                    ));
                }
            }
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
        if let Some(data) = &self.staged_app_profile {
            let resolved = desktop_profile::resolve_app_update_profile(data)?;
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
            std::fs::create_dir_all(data)?;
            return Ok(std::fs::canonicalize(data)?);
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
            std::fs::canonicalize(&data_path).unwrap()
        );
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
}
