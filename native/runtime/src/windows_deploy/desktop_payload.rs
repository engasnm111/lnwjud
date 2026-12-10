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

/// Verify the native slot selected by Windows registration before an updater
/// handoff or restart. The slot name binds the two digest prefixes; the full
/// runtime and renderer hashes come from the manifest-bound build receipt.
/// This is installed-byte consistency, not a substitute for authenticating
/// the official downloaded Setup or trusting the installation directory.
pub(crate) struct UpdateSlotIdentity {
    pub(crate) runtime_sha256: String,
    pub(crate) desktop_sha256: String,
}

pub(crate) fn verify_update_slot(root: &Path, version: &str) -> Result<UpdateSlotIdentity> {
    let _directories = pin_directories(root)?;
    let slot = root
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(invalid_payload)?;
    let prefix = format!("{version}-");
    let (runtime_prefix, manifest_prefix) = slot
        .strip_prefix(&prefix)
        .and_then(|value| value.split_once('-'))
        .ok_or_else(invalid_payload)?;
    let hex_prefix = |value: &str| {
        value.len() == 12
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    };
    if !hex_prefix(runtime_prefix) || !hex_prefix(manifest_prefix) {
        return Err(invalid_payload());
    }
    let bytes =
        read_small_file(&root.join(MANIFEST), MANIFEST_LIMIT)?.ok_or_else(invalid_payload)?;
    let manifest_digest = hex::encode(Sha256::digest(&bytes));
    if !manifest_digest.starts_with(manifest_prefix) {
        return Err(invalid_payload());
    }
    let manifest = parse_manifest(&bytes)?;
    if manifest.schema_version != 2 {
        return Err(invalid_payload());
    }
    let _desktop = pin_directories(&root.join("desktop"))?;
    let receipt_entry = manifest
        .files
        .iter()
        .find(|entry| entry.path.eq_ignore_ascii_case(BUILD_INFO))
        .ok_or_else(invalid_payload)?;
    let receipt =
        read_small_file(&root.join(BUILD_INFO), 16 * 1024)?.ok_or_else(invalid_payload)?;
    if receipt.len() as u64 != receipt_entry.bytes
        || !hex::encode(Sha256::digest(&receipt)).eq_ignore_ascii_case(&receipt_entry.sha256)
    {
        return Err(invalid_payload());
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Build {
        schema_version: u32,
        product: String,
        host: String,
        version: String,
        renderer: String,
        runtime_sha256: String,
        desktop_sha256: String,
    }
    let build: Build = serde_json::from_slice(&receipt).map_err(|_| invalid_payload())?;
    let entry = manifest
        .files
        .iter()
        .find(|entry| entry.path.eq_ignore_ascii_case(ENTRY_POINT))
        .ok_or_else(invalid_payload)?;
    if build.schema_version != 1
        || build.product != "lnwjud-desktop"
        || build.host != "tauri"
        || build.renderer != "original-react"
        || build.version != version
        || build.runtime_sha256.len() != 64
        || !build
            .runtime_sha256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
        || !build.runtime_sha256.starts_with(runtime_prefix)
        || !build.desktop_sha256.eq_ignore_ascii_case(&entry.sha256)
    {
        return Err(invalid_payload());
    }
    verify(
        &root.join("lnwjud-runtime.exe"),
        &build.runtime_sha256,
        io::sink(),
    )?;
    for entry in &manifest.files {
        verify_entry(root, entry, io::sink())?;
    }
    Ok(UpdateSlotIdentity {
        runtime_sha256: build.runtime_sha256,
        desktop_sha256: build.desktop_sha256,
    })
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
    remove_manifested_entries(&release, &manifest, &bytes, expected)
}

/// Remove the payload a release slot's own manifest lists. No caller-supplied
/// digest is available for a superseded slot, so the manifest is read from the
/// slot itself; `parse_manifest` confines every entry to `desktop\`, and
/// `remove_verified` deletes a file only after its bytes match the entry's size
/// and SHA-256. Anything the manifest does not list - including a user file
/// beside the payload - survives.
pub(super) fn remove_manifested_payload(release: &Path) -> Result<()> {
    let Some(bytes) = read_small_file(&release.join(MANIFEST), MANIFEST_LIMIT)? else {
        return Ok(());
    };
    let content = parse_manifest(&bytes)?;
    let digest = hex::encode(Sha256::digest(&bytes));
    remove_manifested_entries(release, &content, &bytes, &digest)
}

fn remove_manifested_entries(
    release: &Path,
    manifest: &Manifest,
    bytes: &[u8],
    expected: &str,
) -> Result<()> {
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
    use crate::windows_deploy::{
        PROCESS_TABLE_TEST_LOCK, STDIO_LAUNCHER, activate_stdio, stdio_launcher,
    };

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
    fn updater_rejects_corrupted_or_mismatched_installed_slots() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let runtime = b"runtime";
        let desktop = b"desktop";
        let runtime_sha = hex::encode(Sha256::digest(runtime));
        let desktop_sha = hex::encode(Sha256::digest(desktop));
        let build = serde_json::to_vec(&json!({
            "schemaVersion": 1, "product": "lnwjud-desktop", "host": "tauri",
            "version": "6.0.0", "renderer": "original-react",
            "desktopSha256": desktop_sha, "runtimeSha256": runtime_sha
        }))
        .unwrap();
        let bytes = manifest_bytes(2, &[(ENTRY_POINT, desktop), (BUILD_INFO, &build)]);
        let manifest_sha = hex::encode(Sha256::digest(&bytes));
        let slot = fixture.path().join(format!(
            "6.0.0-{}-{}",
            &runtime_sha[..12],
            &manifest_sha[..12]
        ));
        fs::create_dir_all(slot.join("desktop"))?;
        fs::write(slot.join("lnwjud-runtime.exe"), runtime)?;
        fs::write(slot.join(ENTRY_POINT), desktop)?;
        fs::write(slot.join(BUILD_INFO), &build)?;
        fs::write(slot.join(MANIFEST), &bytes)?;
        verify_update_slot(&slot, "6.0.0")?;
        assert!(verify_update_slot(&slot, "6.0.1").is_err());
        for (file, original, modified) in [
            (
                "lnwjud-runtime.exe",
                runtime.as_slice(),
                b"runtimE".as_slice(),
            ),
            (ENTRY_POINT, desktop.as_slice(), b"desktoP".as_slice()),
            (BUILD_INFO, build.as_slice(), b"{}"),
            (MANIFEST, bytes.as_slice(), b"{}"),
        ] {
            fs::write(slot.join(file), modified)?;
            assert!(
                verify_update_slot(&slot, "6.0.0").is_err(),
                "accepted changed {file}"
            );
            fs::write(slot.join(file), original)?;
            verify_update_slot(&slot, "6.0.0")?;
        }
        let renamed = fixture.path().join("6.0.0-000000000000-000000000000");
        fs::rename(&slot, &renamed)?;
        assert!(verify_update_slot(&renamed, "6.0.0").is_err());
        Ok(())
    }

    #[test]
    fn verified_native_release_launches_rust_stdio_and_retries_owned_cleanup() -> Result<()> {
        let _process_table = PROCESS_TABLE_TEST_LOCK.lock().unwrap();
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

    #[test]
    fn pruning_a_superseded_slot_deletes_only_what_its_manifest_lists() -> Result<()> {
        let _process_table = PROCESS_TABLE_TEST_LOCK.lock().unwrap();
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("install");
        let release = "6.0.0-a1b2c3d4e5f6-0fedcba98765";
        let slot = root.join("native/releases").join(release);
        fs::create_dir_all(slot.join("desktop/assets"))?;
        let files = [
            (ENTRY_POINT, b"desktop".as_slice()),
            (BUILD_INFO, b"{}".as_slice()),
            ("desktop/assets/app.js", b"app".as_slice()),
        ];
        for (path, bytes) in files {
            fs::write(slot.join(path), bytes)?;
        }
        fs::write(slot.join(MANIFEST), manifest_bytes(2, &files))?;
        fs::write(slot.join("lnwjud-runtime.exe"), b"runtime")?;
        let note = slot.join("desktop/assets/user-note.txt");
        fs::write(&note, b"Keep")?;

        // A locked payload file must leave the manifest behind, otherwise the
        // next attempt has no inventory to verify against.
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(slot.join(ENTRY_POINT))?;
        assert!(crate::windows_deploy::prune_release(&root, release).is_err());
        assert!(slot.join(MANIFEST).is_file());
        assert!(note.is_file());
        drop(lock);

        crate::windows_deploy::prune_release(&root, release)?;
        for (path, _) in files {
            assert!(!slot.join(path).exists(), "kept {path}");
        }
        assert!(!slot.join(MANIFEST).exists());
        assert_eq!(fs::read(&note)?, b"Keep");
        assert!(note.parent().expect("payload folder").is_dir());
        assert!(slot.is_dir());
        Ok(())
    }
}
