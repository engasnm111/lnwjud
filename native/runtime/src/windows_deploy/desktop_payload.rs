use std::{
    collections::{BTreeSet, HashSet},
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::{Result, profiles::is_regular, windows_process_authority::pin_directories};

use super::{
    invalid_payload, legacy_cache::remove_verified, read_small_file, require_idle, safe_release,
    verify,
};

pub(super) const MANIFEST: &str = "desktop-manifest.json";
const ENTRY_POINT: &str = "desktop/lnwjud.exe";
const LEGACY_ARCHIVE: &str = "desktop/resources/app.asar";
const BUILD_INFO: &str = "desktop/lnwjud-build.json";
const MANIFEST_LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    files: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: String,
    bytes: u64,
    sha256: String,
}

fn manifest(root: &Path, expected: &str) -> Result<(Manifest, Vec<u8>)> {
    let bytes =
        read_small_file(&root.join(MANIFEST), MANIFEST_LIMIT)?.ok_or_else(invalid_payload)?;
    if !hex::encode(Sha256::digest(&bytes)).eq_ignore_ascii_case(expected) {
        return Err(invalid_payload());
    }
    let content = parse_manifest(&bytes)?;
    Ok((content, bytes))
}

fn parse_manifest(bytes: &[u8]) -> Result<Manifest> {
    let content: Manifest = serde_json::from_slice(bytes).map_err(|_| invalid_payload())?;
    if content.files.len() > 10_000 {
        return Err(invalid_payload());
    }
    let mut total = 0_u64;
    let mut paths = HashSet::new();
    for entry in &content.files {
        let Some(tail) = entry.path.strip_prefix("desktop/") else {
            return Err(invalid_payload());
        };
        let path = entry.path.to_ascii_lowercase();
        if matches!(path.as_str(), ENTRY_POINT | BUILD_INFO) && entry.bytes == 0 {
            return Err(invalid_payload());
        }
        if !tail.split('/').all(safe_name)
            || !paths.insert(path)
            || entry.sha256.len() != 64
            || !entry.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(invalid_payload());
        }
        total = total.checked_add(entry.bytes).ok_or_else(invalid_payload)?;
    }
    let complete_layout = match content.schema_version {
        1 => paths.contains(LEGACY_ARCHIVE),
        2 => paths.contains(BUILD_INFO) && !paths.iter().any(|path| is_electron_file(path)),
        _ => false,
    };
    if total > 2 * 1024 * 1024 * 1024 || !paths.contains(ENTRY_POINT) || !complete_layout {
        return Err(invalid_payload());
    }
    Ok(content)
}

fn is_electron_file(path: &str) -> bool {
    path.split('/').any(|name| {
        name.ends_with(".asar")
            || name.ends_with(".asar.unpacked")
            || matches!(
                name,
                "electron.exe" | "electron.dll" | "chrome_elf.dll" | "node.dll"
            )
    })
}

pub(super) fn uses_legacy_desktop_stdio(root: &Path) -> Result<bool> {
    let Some(bytes) = read_small_file(&root.join(MANIFEST), MANIFEST_LIMIT)? else {
        return Ok(false);
    };
    let content = parse_manifest(&bytes)?;
    let _directories = pin_directories(&root.join("desktop"))?;
    if !is_regular(&fs::symlink_metadata(root.join(ENTRY_POINT))?) {
        return Err(invalid_payload());
    }
    Ok(content.schema_version == 1)
}

fn safe_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    !name.is_empty()
        && name.trim() == name
        && !name.ends_with('.')
        && !matches!(
            stem.as_str(),
            "con" | "prn" | "aux" | "nul" | "conin$" | "conout$"
        )
        && !(stem.len() == 4
            && matches!(&stem.as_bytes()[..3], b"com" | b"lpt")
            && stem.as_bytes()[3].is_ascii_digit())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-_ ()+@".contains(&byte))
}

pub(super) fn copy_verified(source: &Path, destination: &Path, expected: &str) -> Result<()> {
    let (manifest, bytes) = manifest(source, expected)?;
    for entry in &manifest.files {
        let target = destination.join(&entry.path);
        fs::create_dir_all(target.parent().ok_or_else(invalid_payload)?)?;
        let output = File::create_new(&target)?;
        verify_entry(source, entry, &output)?;
    }
    fs::write(destination.join(MANIFEST), bytes)?;
    Ok(())
}

pub(super) fn verify_installed(root: &Path, expected: &str) -> Result<()> {
    let (manifest, _) = manifest(root, expected)?;
    for entry in &manifest.files {
        verify_entry(root, entry, io::sink())?;
    }
    Ok(())
}

fn verify_entry(root: &Path, entry: &Entry, output: impl io::Write) -> Result<()> {
    let path = root.join(&entry.path);
    let _parents = pin_directories(path.parent().ok_or_else(invalid_payload)?)?;
    let metadata = fs::symlink_metadata(&path)?;
    if !is_regular(&metadata) || metadata.len() != entry.bytes {
        return Err(invalid_payload());
    }
    if entry.bytes == 0 {
        if !hex::encode(Sha256::digest([])).eq_ignore_ascii_case(&entry.sha256) {
            return Err(invalid_payload());
        }
        return Ok(());
    }
    verify(&path, &entry.sha256, output)
}

pub fn remove_desktop_payload(root: &Path, release: &str, expected: &str) -> Result<()> {
    if !safe_release(release) {
        return Err(invalid_payload());
    }
    let root = dunce::canonicalize(root)?;
    require_idle(&root)?;
    let release = root.join("native").join("releases").join(release);
    let _release = pin_directories(&release)?;
    let (manifest, bytes) = manifest(&release, expected)?;
    let mut directories = BTreeSet::<PathBuf>::new();
    for entry in &manifest.files {
        let path = release.join(&entry.path);
        let Some(directory) = path.parent() else {
            continue;
        };
        let metadata = match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
            Ok(metadata) => metadata,
        };
        if !is_regular(&metadata) || metadata.len() != entry.bytes {
            continue;
        }
        let _parents = pin_directories(directory)?;
        if remove_verified(&path, entry.bytes, &entry.sha256)? {
            directories.extend(
                directory
                    .ancestors()
                    .take_while(|parent| *parent != release)
                    .map(Path::to_owned),
            );
        }
    }
    for directory in directories.iter().rev() {
        let _ = fs::remove_dir(directory);
    }
    if !remove_verified(&release.join(MANIFEST), bytes.len() as u64, expected)? {
        return Err(invalid_payload());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::windows::fs::OpenOptionsExt;

    use serde_json::json;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

    use super::*;
    use crate::windows_deploy::{STDIO_LAUNCHER, activate_stdio, stdio_launcher};

    fn manifest_bytes(schema: u32, files: &[(&str, &[u8])]) -> Vec<u8> {
        let entries: Vec<_> = files
            .iter()
            .map(|(path, bytes)| {
                json!({"path": path, "bytes": bytes.len(), "sha256": hex::encode(Sha256::digest(bytes))})
            })
            .collect();
        serde_json::to_vec(&json!({"schemaVersion": schema, "files": entries})).unwrap()
    }

    #[test]
    fn native_layout_requires_the_build_receipt_and_excludes_electron() {
        assert!(parse_manifest(&manifest_bytes(2, &[(ENTRY_POINT, b"desktop")])).is_err());
        let native = [(ENTRY_POINT, b"desktop".as_slice()), (BUILD_INFO, b"{}")];
        assert!(parse_manifest(&manifest_bytes(2, &native)).is_ok());
        assert!(parse_manifest(&manifest_bytes(1, &native)).is_err());
        for electron_file in [LEGACY_ARCHIVE, "desktop/Chrome_Elf.dll"] {
            let mut mixed = native.to_vec();
            mixed.push((electron_file, b"electron"));
            assert!(parse_manifest(&manifest_bytes(2, &mixed)).is_err());
        }
        let legacy = [
            (ENTRY_POINT, b"desktop".as_slice()),
            (LEGACY_ARCHIVE, b"archive"),
        ];
        assert!(parse_manifest(&manifest_bytes(1, &legacy)).is_ok());
    }

    #[test]
    fn verified_native_release_launches_rust_stdio_and_retries_owned_cleanup() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let release = "6.0.0-native";
        let root = fixture.path().join("install");
        let installed = root.join("native/releases").join(release);
        let source = fixture.path().join("payload");
        fs::create_dir_all(source.join("desktop"))?;
        fs::create_dir_all(&installed)?;
        let files = [(ENTRY_POINT, b"desktop".as_slice()), (BUILD_INFO, b"{}")];
        for (path, bytes) in files {
            fs::write(source.join(path), bytes)?;
        }
        let bytes = manifest_bytes(2, &files);
        let digest = hex::encode(Sha256::digest(&bytes));
        fs::write(source.join(MANIFEST), bytes)?;
        copy_verified(&source, &installed, &digest)?;
        verify_installed(&installed, &digest)?;

        fs::write(installed.join("lnwjud-runtime.exe"), b"runtime")?;
        activate_stdio(&root, release)?;
        assert_eq!(
            fs::read(root.join(STDIO_LAUNCHER))?,
            stdio_launcher(release, false).as_bytes()
        );

        let note = installed.join("desktop/user-note.txt");
        fs::write(&note, b"Keep")?;
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(installed.join(ENTRY_POINT))?;
        assert!(remove_desktop_payload(&root, release, &digest).is_err());
        assert!(installed.join(MANIFEST).is_file());
        drop(lock);
        remove_desktop_payload(&root, release, &digest)?;
        assert!(!installed.join(ENTRY_POINT).exists());
        assert!(!installed.join(MANIFEST).exists());
        assert_eq!(fs::read(note)?, b"Keep");
        Ok(())
    }
}
