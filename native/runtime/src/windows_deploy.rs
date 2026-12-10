//! Install an immutable native release beside the legacy Windows application.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

mod legacy_cache;
pub use legacy_cache::clean_legacy_update_cache;
mod desktop_payload;
pub use desktop_payload::remove_desktop_payload;
pub(crate) use desktop_payload::{UpdateSlotIdentity, verify_update_slot};
mod service;
pub use crate::windows_process_authority::bundled_service_pin;
use crate::windows_process_authority::pin_directories;
pub use service::{configure_service, verify_service_payload};

use crate::{
    Result, RuntimeError,
    profiles::is_regular,
    windows_processes::{contained_image, observed_images},
};

const EXECUTABLES: [&str; 2] = ["lnwjud-runtime.exe", "lnwjud-native.exe"];
const STAGE_LIMIT: u64 = 256 * 1024 * 1024;
const STDIO_LAUNCHER: &str = "lnwjud-mcp-stdio.cmd";
const STDIO_RECEIPT: &str = "stdio-launcher.json";
const LAUNCHER_LIMIT: u64 = 16 * 1024;
const RECEIPT_LIMIT: u64 = 96 * 1024;

// The idle guard observes every matching Windows process and refuses unknown
// image paths. Keep its fixtures exclusive with the busy-image fixture through
// child teardown and temporary-directory cleanup.
#[cfg(test)]
static PROCESS_TABLE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StdioReceipt {
    original: Option<Vec<u8>>,
    releases: Vec<String>,
}

pub fn install(
    source: &Path,
    install_root: &Path,
    release: &str,
    runtime_sha: &str,
    desktop_sha: &str,
) -> Result<PathBuf> {
    if !source.is_absolute()
        || !install_root.is_absolute()
        || !safe_release(release)
        || ![runtime_sha, desktop_sha]
            .iter()
            .all(|sha| sha.len() == 64 && sha.bytes().all(|c| c.is_ascii_hexdigit()))
    {
        return Err(RuntimeError::Input(
            "Invalid Windows setup paths or release manifest".to_owned(),
        ));
    }
    fs::create_dir_all(install_root)?;
    let root = dunce::canonicalize(install_root)?;
    if root.parent().is_none() || root == dunce::canonicalize(source)? {
        return Err(RuntimeError::Denied(
            "Choose a dedicated application installation folder".to_owned(),
        ));
    }
    let native = checked_subdirectory(&root, "native")?;
    let releases = checked_subdirectory(&native, "releases")?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(native.join("setup.lock"))?;
    lock.try_lock()
        .map_err(|_| RuntimeError::Conflict("Another lnwjud Setup is in progress".to_owned()))?;
    let release_root = releases.join(release);
    let full_desktop = source.join(desktop_payload::MANIFEST).try_exists()?;
    // The verified release is read-only, so an install that finds it already
    // there has nothing to write. Portable re-runs the extractor before every
    // launch, and demanding idleness first turned a click on
    // `lnwjud-Portable-*.exe` beside a tray-minimized Desktop or a live STDIO
    // adapter into a fatal error instead of activating the running window.
    if release_root.exists() {
        if dunce::canonicalize(&release_root)? != release_root {
            return Err(invalid_payload());
        }
        verify(&release_root.join(EXECUTABLES[0]), runtime_sha, io::sink())?;
        if full_desktop {
            desktop_payload::verify_installed(&release_root, desktop_sha)?;
        } else {
            verify(&release_root.join(EXECUTABLES[1]), desktop_sha, io::sink())?;
        }
        return Ok(release_root);
    }
    // Staging a new release writes only into its own temporary directory; the
    // running application keeps its current slot until the rename below.
    require_idle(&root)?;

    let staging = tempfile::Builder::new()
        .prefix("setup-")
        .tempdir_in(&releases)?;
    let runtime = File::create_new(staging.path().join(EXECUTABLES[0]))?;
    verify(&source.join(EXECUTABLES[0]), runtime_sha, &runtime)?;
    runtime.sync_all()?;
    drop(runtime);
    if full_desktop {
        desktop_payload::copy_verified(source, staging.path(), desktop_sha)?;
    } else {
        let desktop = File::create_new(staging.path().join(EXECUTABLES[1]))?;
        verify(&source.join(EXECUTABLES[1]), desktop_sha, &desktop)?;
        desktop.sync_all()?;
    }
    require_idle(&root)?;
    fs::rename(staging.path(), &release_root)?;
    Ok(release_root)
}

/// Remove the payload of a release slot that is no longer active. A superseded
/// slot keeps its own payload manifest, so every file is re-verified against
/// that manifest instead of a digest the installer would have to supply. A slot
/// without a manifest is left untouched for the sweep to handle.
pub fn prune_release(root: &Path, release: &str) -> Result<()> {
    if !safe_release(release) {
        return Err(invalid_payload());
    }
    let root = dunce::canonicalize(root)?;
    require_idle(&root)?;
    let release = root.join("native").join("releases").join(release);
    let _release = pin_directories(&release)?;
    desktop_payload::remove_manifested_payload(&release)
}

pub fn stop_running(root: &Path) -> Result<u32> {
    let root = dunce::canonicalize(root)?;
    let processes = observed_images(|name| {
        matches!(
            name,
            "lnwjud.exe" | "lnwjud-mcp-stdio.exe" | "lnwjud-native.exe" | "lnwjud-runtime.exe"
        )
    })?;
    let mut stopped = 0;
    for process in processes {
        if process.pid == std::process::id() {
            continue;
        }
        let owned = process
            .image
            .as_ref()
            .is_some_and(|path| contained_image(path, &root));
        if !owned {
            continue;
        }
        let status = std::process::Command::new("taskkill.exe")
            .args(["/PID", &process.pid.to_string(), "/T", "/F"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        if status.is_ok_and(|status| status.success()) {
            stopped += 1;
        }
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if require_idle(&root).is_ok() {
            return Ok(stopped);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    require_idle(&root).map(|()| stopped)
}

pub fn require_idle(root: &Path) -> Result<()> {
    let root = dunce::canonicalize(root)?;
    let mut blockers = Vec::new();
    for process in observed_images(|name| {
        matches!(
            name,
            "lnwjud.exe" | "lnwjud-mcp-stdio.exe" | "lnwjud-native.exe" | "lnwjud-runtime.exe"
        )
    })? {
        if process.pid != std::process::id()
            && process
                .image
                .as_ref()
                .is_none_or(|path| contained_image(path, &root))
        {
            blockers.push(format!("{} ({})", process.name, process.pid));
        }
    }
    if !blockers.is_empty() {
        return Err(RuntimeError::Conflict(format!(
            "Close the existing lnwjud application and its STDIO adapters before continuing: {}",
            blockers.join(", ")
        )));
    }
    Ok(())
}

pub fn activate_stdio(root: &Path, release: &str) -> Result<()> {
    if !safe_release(release) {
        return Err(invalid_payload());
    }
    let root = dunce::canonicalize(root)?;
    let native = checked_subdirectory(&root, "native")?;
    let releases = checked_subdirectory(&native, "releases")?;
    let payload = releases.join(release);
    if dunce::canonicalize(&payload)? != payload
        || !is_regular(&fs::symlink_metadata(payload.join(EXECUTABLES[0]))?)
    {
        return Err(invalid_payload());
    }
    let legacy_desktop = desktop_payload::uses_legacy_desktop_stdio(&payload)?;
    let portable = portable_layout(&root)?;
    if portable && legacy_desktop {
        return Err(invalid_payload());
    }
    let rollback = checked_subdirectory(&native, "rollback")?;
    let receipt_path = rollback.join(STDIO_RECEIPT);
    let launcher = root.join(STDIO_LAUNCHER);
    let current = read_small_file(&launcher, LAUNCHER_LIMIT)?;
    let existing = read_stdio_receipt(&receipt_path)?;
    let next = if portable {
        portable_stdio_launcher(release)
    } else {
        stdio_launcher(release, legacy_desktop)
    };
    // Portable runs this activation before every launch. When Setup already
    // recorded this release and the launcher still names it, there is nothing
    // left to write, so a running Desktop or STDIO adapter must not turn a
    // relaunch into the "close the existing app" fatal error.
    if current.as_deref() == Some(next.as_bytes())
        && existing
            .as_ref()
            .is_some_and(|receipt| receipt.releases.iter().any(|known| known == release))
    {
        return Ok(());
    }
    require_idle(&root)?;
    let mut receipt = match existing {
        Some(receipt) => {
            check_stdio_state(&receipt, current.as_deref(), portable)?;
            receipt
        }
        None => StdioReceipt {
            original: current.clone(),
            releases: Vec::new(),
        },
    };
    if !receipt.releases.iter().any(|known| known == release) {
        if receipt.releases.len() >= 128 {
            return Err(invalid_payload());
        }
        receipt.releases.push(release.to_owned());
        let bytes = serde_json::to_vec(&receipt).map_err(|_| invalid_payload())?;
        replace_small_file(&rollback, &receipt_path, &bytes)?;
    }
    if current.as_deref() != Some(next.as_bytes()) {
        replace_small_file(&root, &launcher, next.as_bytes())?;
    }
    Ok(())
}

pub fn restore_stdio(root: &Path) -> Result<()> {
    let root = dunce::canonicalize(root)?;
    require_idle(&root)?;
    let native = checked_subdirectory(&root, "native")?;
    let rollback = checked_subdirectory(&native, "rollback")?;
    let Some(receipt) = read_stdio_receipt(&rollback.join(STDIO_RECEIPT))? else {
        return Ok(());
    };
    let launcher = root.join(STDIO_LAUNCHER);
    let current = read_small_file(&launcher, LAUNCHER_LIMIT)?;
    check_stdio_state(&receipt, current.as_deref(), portable_layout(&root)?)?;
    if current == receipt.original {
        return Ok(());
    }
    if let Some(original) = receipt.original {
        replace_small_file(&root, &launcher, &original)?;
    } else {
        fs::remove_file(launcher)?;
    }
    Ok(())
}

fn check_stdio_state(receipt: &StdioReceipt, current: Option<&[u8]>, portable: bool) -> Result<()> {
    if current == receipt.original.as_deref()
        || receipt.releases.iter().any(|release| {
            if portable {
                current == Some(portable_stdio_launcher(release).as_bytes())
                    || current == Some(legacy_portable_stdio_launcher(release).as_bytes())
            } else {
                [false, true]
                    .into_iter()
                    .any(|desktop| current == Some(stdio_launcher(release, desktop).as_bytes()))
            }
        })
    {
        return Ok(());
    }
    Err(RuntimeError::Conflict(
        "The existing MCP launcher changed after Setup recorded it".to_owned(),
    ))
}

fn read_stdio_receipt(path: &Path) -> Result<Option<StdioReceipt>> {
    let Some(bytes) = read_small_file(path, RECEIPT_LIMIT)? else {
        return Ok(None);
    };
    let receipt: StdioReceipt = serde_json::from_slice(&bytes).map_err(|_| invalid_payload())?;
    if receipt
        .original
        .as_ref()
        .is_some_and(|bytes| bytes.len() as u64 > LAUNCHER_LIMIT)
        || !(1..=128).contains(&receipt.releases.len())
        || !receipt.releases.iter().all(|release| safe_release(release))
    {
        return Err(invalid_payload());
    }
    Ok(Some(receipt))
}

fn stdio_launcher(release: &str, legacy_desktop: bool) -> String {
    let program = if legacy_desktop {
        r"desktop\lnwjud.exe"
    } else {
        EXECUTABLES[0]
    };
    format!(
        "@echo off\r\nsetlocal DisableDelayedExpansion\r\n\"%~dp0native\\releases\\{release}\\{program}\" --mcp-stdio %*\r\nexit /b %ERRORLEVEL%\r\n"
    )
}

pub(crate) fn portable_layout(root: &Path) -> Result<bool> {
    match read_small_file(&root.join("portable-layout.txt"), 64)? {
        None => Ok(false),
        Some(marker) if marker == b"lnwjud-portable-v1" => Ok(true),
        Some(_) => Err(invalid_payload()),
    }
}

pub(crate) fn portable_stdio_launcher(release: &str) -> String {
    // An explicit --data-path can still be supplied by an existing client.
    // Otherwise both Desktop and STDIO follow the same portable generation.
    stdio_launcher(release, false)
        .replace(
            "setlocal DisableDelayedExpansion\r\n",
            "setlocal DisableDelayedExpansion\r\nset \"LNWJUD_DATA_PATH=\"\r\n",
        )
        .replace(
            "--mcp-stdio %*",
            "--mcp-stdio --portable-root \"%~dp0.\" %*",
        )
}

fn legacy_portable_stdio_launcher(release: &str) -> String {
    stdio_launcher(release, false).replace(
        "setlocal DisableDelayedExpansion\r\n",
        "setlocal DisableDelayedExpansion\r\nset \"LNWJUD_DATA_PATH=%~dp0data\"\r\n",
    )
}

fn read_small_file(path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !is_regular(&metadata) || metadata.len() > limit {
        return Err(invalid_payload());
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != metadata.len() {
        return Err(invalid_payload());
    }
    Ok(Some(bytes))
}

fn replace_small_file(parent: &Path, path: &Path, bytes: &[u8]) -> Result<()> {
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn checked_subdirectory(root: &Path, name: &str) -> Result<PathBuf> {
    let child = root.join(name);
    match fs::create_dir(&child) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error.into()),
    }
    if !child.is_dir() || dunce::canonicalize(&child)? != child {
        return Err(invalid_payload());
    }
    Ok(child)
}

fn safe_release(value: &str) -> bool {
    (1..=80).contains(&value.len())
        && !value.ends_with('.')
        && value.as_bytes()[0].is_ascii_digit()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-".contains(&c))
}

fn verify(source: &Path, expected: &str, mut output: impl Write) -> Result<()> {
    let metadata = fs::symlink_metadata(source)?;
    if !is_regular(&metadata) || !(1..=STAGE_LIMIT).contains(&metadata.len()) {
        return Err(invalid_payload());
    }
    let mut input = File::open(source)?.take(STAGE_LIMIT + 1);
    let mut buffer = vec![0; 128 * 1024];
    let mut digest = Sha256::new();
    let mut total = 0;
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        digest.update(&buffer[..count]);
        output.write_all(&buffer[..count])?;
    }
    if total != metadata.len() || !hex::encode(digest.finalize()).eq_ignore_ascii_case(expected) {
        return Err(invalid_payload());
    }
    Ok(())
}

fn invalid_payload() -> RuntimeError {
    RuntimeError::Conflict("The Windows Setup payload could not be verified".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deployment_retries_without_overwriting_the_legacy_or_verified_release() -> Result<()> {
        let _process_table = PROCESS_TABLE_TEST_LOCK.lock().unwrap();
        let fixture = tempfile::tempdir()?;
        let source = fixture.path().join("payload");
        let root = fixture.path().join("legacy install");
        fs::create_dir(&source)?;
        fs::create_dir(&root)?;
        fs::write(root.join("lnwjud.exe"), b"legacy launch image")?;
        fs::write(source.join(EXECUTABLES[0]), b"runtime payload")?;
        fs::write(source.join(EXECUTABLES[1]), b"desktop payload")?;
        let runtime_sha = hex::encode(Sha256::digest(b"runtime payload"));
        let desktop_sha = hex::encode(Sha256::digest(b"desktop payload"));
        let launcher = root.join(STDIO_LAUNCHER);
        let release = "6.0.0-start";
        assert!(install(&source, &root, release, &runtime_sha, &runtime_sha).is_err());
        assert!(!root.join("native").join("releases").join(release).exists());
        let installed = install(&source, &root, release, &runtime_sha, &desktop_sha)?;
        assert_eq!(
            fs::read(installed.join(EXECUTABLES[1]))?,
            b"desktop payload"
        );
        assert_eq!(
            install(&source, &root, release, &runtime_sha, &desktop_sha)?,
            installed
        );
        assert_eq!(fs::read(root.join("lnwjud.exe"))?, b"legacy launch image");
        assert!(install(&source, &root, "../../other", &runtime_sha, &desktop_sha).is_err());
        fs::write(&launcher, b"@echo old launcher\r\n")?;
        activate_stdio(&root, release)?;
        activate_stdio(&root, release)?;
        assert_eq!(
            fs::read(&launcher)?,
            stdio_launcher(release, false).as_bytes()
        );
        fs::write(&launcher, b"user customization")?;
        assert!(restore_stdio(&root).is_err());
        assert!(activate_stdio(&root, release).is_err());
        assert_eq!(fs::read(&launcher)?, b"user customization");
        fs::write(&launcher, stdio_launcher(release, false))?;
        restore_stdio(&root)?;
        restore_stdio(&root)?;
        assert_eq!(fs::read(&launcher)?, b"@echo old launcher\r\n");
        fs::remove_file(root.join("native/rollback").join(STDIO_RECEIPT))?;
        fs::remove_file(&launcher)?;
        activate_stdio(&root, release)?;
        restore_stdio(&root)?;
        assert!(!launcher.exists());
        // A portable layout has a separate profile even when STDIO clients
        // supply no data-path. Retrying activation must preserve that contract.
        fs::remove_file(root.join("native/rollback").join(STDIO_RECEIPT))?;
        fs::write(root.join("portable-layout.txt"), b"lnwjud-portable-v1")?;
        activate_stdio(&root, release)?;
        fs::write(&launcher, legacy_portable_stdio_launcher(release))?;
        activate_stdio(&root, release)?;
        activate_stdio(&root, release)?;
        assert_eq!(
            fs::read(&launcher)?,
            portable_stdio_launcher(release).as_bytes()
        );
        restore_stdio(&root)?;
        assert!(!launcher.exists());
        Ok(())
    }

    /// An image named like the runtime under `root` makes `require_idle`
    /// refuse exactly the way a running tray app or STDIO adapter does.
    struct BusyImage {
        child: std::process::Child,
    }

    impl Drop for BusyImage {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn spawn_busy_image(root: &Path) -> Result<BusyImage> {
        let system = std::env::var_os("SystemRoot").ok_or(RuntimeError::Unavailable)?;
        let busy = root.join("busy");
        fs::create_dir_all(&busy)?;
        let image = busy.join(EXECUTABLES[0]);
        fs::copy(
            PathBuf::from(system).join("System32").join("ping.exe"),
            &image,
        )?;
        let busy = BusyImage {
            child: std::process::Command::new(&image)
                .args(["-n", "120", "127.0.0.1"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()?,
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if require_idle(root).is_err() {
                return Ok(busy);
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        Err(RuntimeError::Conflict(
            "The busy image never appeared in the process snapshot".to_owned(),
        ))
    }

    fn wait_until_idle(root: &Path) -> Result<()> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if require_idle(root).is_ok() {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        require_idle(root)
    }

    #[test]
    fn a_recorded_release_reactivates_without_stopping_the_running_portable_app() -> Result<()> {
        let _process_table = PROCESS_TABLE_TEST_LOCK.lock().unwrap();
        let fixture = tempfile::tempdir()?;
        let source = fixture.path().join("payload");
        let root = fixture.path().join("portable");
        fs::create_dir(&source)?;
        fs::create_dir(&root)?;
        fs::write(source.join(EXECUTABLES[0]), b"runtime payload")?;
        fs::write(source.join(EXECUTABLES[1]), b"desktop payload")?;
        let runtime_sha = hex::encode(Sha256::digest(b"runtime payload"));
        let desktop_sha = hex::encode(Sha256::digest(b"desktop payload"));
        let release = "6.0.4";
        let newer = "6.0.4-next";
        fs::write(root.join("portable-layout.txt"), b"lnwjud-portable-v1")?;
        let installed = install(&source, &root, release, &runtime_sha, &desktop_sha)?;
        activate_stdio(&root, release)?;
        assert_eq!(
            fs::read(root.join(STDIO_LAUNCHER))?,
            portable_stdio_launcher(release).as_bytes()
        );

        let busy = spawn_busy_image(&root)?;
        // Extractors re-run the payload installation before every launch, so
        // the recorded release must not need a stopped app to activate again.
        assert_eq!(
            install(&source, &root, release, &runtime_sha, &desktop_sha)?,
            installed
        );
        activate_stdio(&root, release)?;
        assert_eq!(
            fs::read(root.join(STDIO_LAUNCHER))?,
            portable_stdio_launcher(release).as_bytes()
        );
        // A release that is not installed yet still needs the app to close
        // before it may be staged and renamed into place.
        assert!(install(&source, &root, newer, &runtime_sha, &desktop_sha).is_err());
        assert!(!installed.with_file_name(newer).exists());

        drop(busy);
        wait_until_idle(&root)?;
        assert_eq!(
            install(&source, &root, newer, &runtime_sha, &desktop_sha)?,
            installed.with_file_name(newer)
        );
        Ok(())
    }
}
