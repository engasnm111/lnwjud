//! Read the existing Windows NSIS installation record and runtime layout.

use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
};

use serde::Serialize;
use winreg::{
    RegKey,
    enums::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
    },
};

use crate::{
    Result,
    profiles::is_regular,
    windows_processes::{contained_image, find_runtime_images},
};

const PRODUCT_ID: &str = "c598442a-a91e-53a9-b4b0-5546c99d3bbf";
const UNINSTALL_ROOT: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum InstallScope {
    CurrentUser,
    AllUsers,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum InstallLayout {
    Flat,
    Slots,
    Unrecognized,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowsInstallation {
    pub version: Option<String>,
    pub install_scope: InstallScope,
    pub install_path: PathBuf,
    pub layout: InstallLayout,
    pub running: Vec<InstallationProcess>,
    pub process_identity_unverified: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallationProcess {
    pub pid: u32,
    pub executable: String,
}

pub fn discover_windows_installations() -> Result<Vec<WindowsInstallation>> {
    let location_key = format!(r"SOFTWARE\{PRODUCT_ID}");
    let uninstall_key = format!(r"{UNINSTALL_ROOT}\{PRODUCT_ID}");
    let mut visited = HashSet::new();
    let mut installations = Vec::new();
    for (hive, scope) in [
        (HKEY_CURRENT_USER, InstallScope::CurrentUser),
        (HKEY_LOCAL_MACHINE, InstallScope::AllUsers),
    ] {
        let root = RegKey::predef(hive);
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            let Some(registration) = registry_key(&root, &uninstall_key, view)? else {
                continue;
            };
            let location = registry_key(&root, &location_key, view)?;
            let install_path = location
                .as_ref()
                .and_then(|key| key.get_value::<String, _>("InstallLocation").ok())
                .and_then(|value| absolute_path(&value))
                .or_else(|| {
                    registration
                        .get_value::<String, _>("InstallLocation")
                        .ok()
                        .and_then(|value| absolute_path(&value))
                })
                .or_else(|| {
                    registration
                        .get_value::<String, _>("UninstallString")
                        .ok()
                        .and_then(|command| uninstall_parent(&command))
                });

            let Some(install_path) = install_path else {
                continue;
            };
            let install_path = dunce::canonicalize(&install_path).unwrap_or(install_path);
            if !visited.insert((scope, install_path.clone())) {
                continue;
            }
            installations.push(WindowsInstallation {
                version: registration.get_value("DisplayVersion").ok(),
                install_scope: scope,
                layout: classify_layout(&install_path),
                install_path,
                running: Vec::new(),
                process_identity_unverified: false,
            });
        }
    }
    if !installations.is_empty() {
        let processes = find_runtime_images()?;
        for installation in &mut installations {
            for process in &processes {
                if let Some(path) = &process.image {
                    if contained_image(path, &installation.install_path) {
                        installation.running.push(InstallationProcess {
                            pid: process.pid,
                            executable: process.name.clone(),
                        });
                    }
                } else if process.name.starts_with("lnwjud") {
                    installation.process_identity_unverified = true;
                }
            }
        }
    }
    Ok(installations)
}

fn registry_key(root: &RegKey, subkey: &str, view: u32) -> Result<Option<RegKey>> {
    match root.open_subkey_with_flags(subkey, KEY_QUERY_VALUE | view) {
        Ok(key) => Ok(Some(key)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn absolute_path(value: &str) -> Option<PathBuf> {
    let path = PathBuf::from(value.trim());
    path.is_absolute().then_some(path)
}

fn uninstall_parent(command: &str) -> Option<PathBuf> {
    // NSIS writes a quoted executable path even when there are no spaces.
    let (executable, _) = command.trim_start().strip_prefix('"')?.split_once('"')?;
    let path = absolute_path(executable)?;
    let filename = path.file_name()?.to_str()?;
    let recognized = ["uninstall.exe", "uninstall lnwjud.exe"]
        .iter()
        .any(|expected| expected.eq_ignore_ascii_case(filename));
    if !recognized {
        return None;
    }
    path.parent().map(Path::to_path_buf)
}

fn classify_layout(path: &Path) -> InstallLayout {
    if !ordinary_file(&path.join("lnwjud.exe")) {
        return InstallLayout::Unrecognized;
    }
    if ["A", "B"]
        .iter()
        .any(|slot| ordinary_file(&path.join("slots").join(slot).join("lnwjud.exe")))
    {
        InstallLayout::Slots
    } else if path.join("slots").exists() {
        InstallLayout::Unrecognized
    } else {
        InstallLayout::Flat
    }
}

fn ordinary_file(path: &Path) -> bool {
    fs::symlink_metadata(path).as_ref().is_ok_and(is_regular)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uninstall_command_identifies_custom_directory_without_using_the_arguments() {
        assert_eq!(
            uninstall_parent(r#""D:\Custom Folder\lnwjud\Uninstall lnwjud.exe" /currentuser /S"#),
            Some(PathBuf::from(r"D:\Custom Folder\lnwjud")),
        );
        assert!(uninstall_parent(r#""relative\uninstall.exe" /allusers"#).is_none());
        assert!(uninstall_parent(r#""C:\System Files\unexpected.exe" /allusers"#).is_none());
    }

    #[test]
    fn accepts_flat_and_slot_installations_and_detects_incomplete_layouts() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path();
        assert_eq!(classify_layout(path), InstallLayout::Unrecognized);
        fs::write(path.join("lnwjud.exe"), b"fixture")?;
        assert_eq!(classify_layout(path), InstallLayout::Flat);
        let slot = path.join("slots").join("A");
        fs::create_dir_all(&slot)?;
        assert_eq!(classify_layout(path), InstallLayout::Unrecognized);
        fs::write(slot.join("lnwjud.exe"), b"fixture")?;
        assert_eq!(classify_layout(path), InstallLayout::Slots);
        Ok(())
    }
}
