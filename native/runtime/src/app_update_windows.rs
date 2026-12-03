//! Windows one-click updater. The installed desktop downloads a verified
//! package before closing; a separate non-elevated worker waits for shutdown,
//! invokes the standard NSIS installer silently, and restarts the active slot.
use super::{REPOSITORY, Release, fetch_latest, newer_release};
use crate::{Result, RuntimeError};
use reqwest::{Client, redirect::Policy};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
use tokio::io::AsyncWriteExt;
use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{
        CREATE_NO_WINDOW, GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, WaitForSingleObject,
    },
    UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
};
use winreg::{
    RegKey,
    enums::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
    },
};

const MAX_SETUP: u64 = 512 * 1024 * 1024;
const PACKAGE: &str = "setup.exe";
const MANIFEST: &str = "update.json";
const READY: &str = "worker-ready";
const GO: &str = "shutdown-complete";
const REGISTRY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\c598442a-a91e-53a9-b4b0-5546c99d3bbf";

#[derive(Deserialize)]
pub(super) struct Asset {
    name: String,
    browser_download_url: String,
    size: u64,
    digest: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Package {
    version: String,
    size: u64,
    digest: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    package: Package,
    root: PathBuf,
    previous: PathBuf,
    parent: u32,
}

fn denied(message: &str) -> RuntimeError {
    RuntimeError::Denied(message.to_owned())
}
fn package_for(release: &Release, version: &str) -> Result<Package> {
    if newer_release(release, env!("CARGO_PKG_VERSION")) != Some(version) {
        return Err(denied(
            "The selected update is no longer the latest stable release",
        ));
    }
    let name = format!("lnwjud-Setup-{version}.exe");
    let url = format!("{REPOSITORY}/releases/download/v{version}/{name}");
    let mut assets = release.assets.iter().filter(|asset| asset.name == name);
    let asset = assets.next().ok_or_else(|| {
        RuntimeError::NotFound("No Windows setup is published for this release".to_owned())
    })?;
    if assets.next().is_some()
        || asset.browser_download_url != url
        || asset.size == 0
        || asset.size > MAX_SETUP
    {
        return Err(denied("Invalid Windows update asset"));
    }
    let digest = asset
        .digest
        .as_deref()
        .and_then(|s| s.strip_prefix("sha256:"))
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| denied("The release has no verified GitHub asset SHA-256"))?;
    Ok(Package {
        version: version.to_owned(),
        size: asset.size,
        digest: digest.to_ascii_lowercase(),
    })
}

fn same_package(a: &Package, b: &Package) -> bool {
    a.version == b.version && a.size == b.size && a.digest == b.digest
}

fn redirect_allowed(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(
            url.host_str(),
            Some(
                "github.com"
                    | "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com"
            )
        )
}

async fn download(package: &Package, path: &Path) -> Result<()> {
    let client = Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(900))
        .user_agent(concat!("lnwjud/", env!("CARGO_PKG_VERSION")))
        .redirect(Policy::custom(|attempt| {
            if attempt.previous().len() < 5 && redirect_allowed(attempt.url()) {
                attempt.follow()
            } else {
                attempt.error("Untrusted update download redirect")
            }
        }))
        .build()?;
    let url = format!(
        "{REPOSITORY}/releases/download/v{0}/lnwjud-Setup-{0}.exe",
        package.version
    );
    let mut response = client.get(url).send().await?.error_for_status()?;
    if response
        .content_length()
        .is_some_and(|size| size != package.size)
    {
        return Err(denied(
            "Update download length differs from release metadata",
        ));
    }
    let mut output = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .await?;
    let mut size = 0u64;
    let mut hash = Sha256::new();
    while let Some(chunk) = response.chunk().await? {
        size = size.saturating_add(chunk.len() as u64);
        if size > package.size {
            return Err(denied("Update download exceeds verified length"));
        }
        hash.update(&chunk);
        output.write_all(&chunk).await?;
    }
    output.sync_all().await?;
    if size != package.size || hex::encode(hash.finalize()) != package.digest {
        return Err(denied("Update SHA-256 or length verification failed"));
    }
    Ok(())
}

fn installation_root(executable: &Path) -> Result<PathBuf> {
    let exe = dunce::canonicalize(executable)?;
    if exe.file_name().and_then(|s| s.to_str()) != Some("lnwjud.exe") {
        return Err(denied(
            "Automatic update requires an installed native desktop",
        ));
    }
    let desktop = exe.parent().ok_or(RuntimeError::Unavailable)?;
    let slot = desktop.parent().ok_or(RuntimeError::Unavailable)?;
    let releases = slot.parent().ok_or(RuntimeError::Unavailable)?;
    let native = releases.parent().ok_or(RuntimeError::Unavailable)?;
    if desktop.file_name().and_then(|s| s.to_str()) != Some("desktop")
        || releases.file_name().and_then(|s| s.to_str()) != Some("releases")
        || native.file_name().and_then(|s| s.to_str()) != Some("native")
    {
        return Err(denied(
            "Automatic update requires a registered native release slot",
        ));
    }
    Ok(native.parent().ok_or(RuntimeError::Unavailable)?.to_owned())
}

fn active_slot(root: &Path, version: &str) -> Result<PathBuf> {
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            let Ok(key) =
                RegKey::predef(hive).open_subkey_with_flags(REGISTRY, KEY_QUERY_VALUE | view)
            else {
                continue;
            };
            let Ok(location) = key.get_value::<String, _>("InstallLocation") else {
                continue;
            };
            if dunce::canonicalize(location).ok().as_deref() != Some(root) {
                continue;
            }
            let registered: String = key.get_value("DisplayVersion")?;
            if registered != version {
                return Err(denied("The registered installation version did not match"));
            }
            let image: String = key.get_value("DisplayIcon")?;
            let image = dunce::canonicalize(image)?;
            if installation_root(&image)? != root {
                return Err(denied(
                    "The registered executable is outside the installation",
                ));
            }
            let slot = image
                .parent()
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .and_then(|n| n.to_str())
                .ok_or(RuntimeError::Unavailable)?;
            if !slot.starts_with(&format!("{version}-")) {
                return Err(denied(
                    "The registered release slot does not match the requested version",
                ));
            }
            return Ok(image);
        }
    }
    Err(denied(
        "The active lnwjud installation could not be verified",
    ))
}

fn verified_active_slot(root: &Path, version: &str) -> Result<PathBuf> {
    let image = active_slot(root, version)?;
    let slot = image
        .parent()
        .and_then(Path::parent)
        .ok_or(RuntimeError::Unavailable)?;
    crate::windows_deploy::verify_update_slot(slot, version)?;
    Ok(image)
}

fn parent_image(parent: &OwnedHandle) -> Result<PathBuf> {
    let mut path = vec![0u16; 32_768];
    let mut length = path.len() as u32;
    if unsafe {
        QueryFullProcessImageNameW(parent.as_raw_handle(), 0, path.as_mut_ptr(), &mut length)
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(dunce::canonicalize(PathBuf::from(
        std::ffi::OsString::from_wide(&path[..length as usize]),
    ))?)
}

pub fn supported() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|exe| {
            let root = installation_root(&exe).ok()?;
            let active = active_slot(&root, env!("CARGO_PKG_VERSION")).ok()?;
            (dunce::canonicalize(exe).ok()? == active).then_some(())
        })
        .is_some()
}

pub struct StagedUpdate {
    directory: tempfile::TempDir,
}

pub async fn stage(version: &str) -> Result<StagedUpdate> {
    let previous = dunce::canonicalize(std::env::current_exe()?)?;
    let root = installation_root(&previous)?;
    if verified_active_slot(&root, env!("CARGO_PKG_VERSION"))? != previous {
        return Err(denied(
            "Start the currently registered version before updating",
        ));
    }
    let package = package_for(&fetch_latest().await?, version)?;
    let directory = tempfile::Builder::new()
        .prefix("lnwjud-update-")
        .tempdir()?;
    download(&package, &directory.path().join(PACKAGE)).await?;
    fs::copy(&previous, directory.path().join("lnwjud-update-worker.exe"))?;
    let manifest = Manifest {
        package,
        root,
        previous,
        parent: std::process::id(),
    };
    let mut file = File::create_new(directory.path().join(MANIFEST))?;
    serde_json::to_writer(&mut file, &manifest).map_err(|_| RuntimeError::Unavailable)?;
    file.flush()?;
    file.sync_all()?;
    Ok(StagedUpdate { directory })
}

impl StagedUpdate {
    // Return the handoff marker only after the worker has obtained a handle
    // to this exact parent process. It cannot install before a clean shutdown.
    pub async fn launch(self) -> Result<PathBuf> {
        let mut worker = Command::new(self.directory.path().join("lnwjud-update-worker.exe"))
            .arg("--apply-staged-app-update")
            .creation_flags(CREATE_NO_WINDOW)
            .current_dir(self.directory.path())
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.directory.path().join(READY).is_file() {
            if worker.try_wait()?.is_some() || Instant::now() >= deadline {
                let _ = worker.kill();
                let _ = worker.wait();
                return Err(RuntimeError::Conflict(
                    "The update worker could not start".to_owned(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok(self.directory.keep().join(GO))
    }
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

fn verified_package(path: &Path, package: &Package) -> Result<File> {
    // Deny write/delete sharing until the installer has exited.
    let mut file = OpenOptions::new().read(true).share_mode(1).open(path)?;
    if !crate::profiles::is_regular(&fs::symlink_metadata(path)?)
        || file.metadata()?.len() != package.size
    {
        return Err(denied("Staged update size or file identity is invalid"));
    }
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    if hex::encode(hash.finalize()) != package.digest {
        return Err(denied("Staged update SHA-256 mismatch"));
    }
    Ok(file)
}

fn silent_setup(path: &Path, root: &Path) -> Result<()> {
    let file = wide(path.as_os_str());
    let mut parameters = std::ffi::OsString::from("/S /oneclick-update /D=");
    parameters.push(root);
    let args = wide(&parameters);
    let dir = wide(root.as_os_str());
    let verb = wide(std::ffi::OsStr::new("runas"));
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = args.as_ptr();
    info.lpDirectory = dir.as_ptr();
    info.nShow = 0;
    if unsafe { ShellExecuteExW(&mut info) } == 0 || info.hProcess.is_null() {
        return Err(io::Error::last_os_error().into());
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(info.hProcess) };
    if unsafe { WaitForSingleObject(handle.as_raw_handle(), u32::MAX) } != WAIT_OBJECT_0 {
        return Err(io::Error::last_os_error().into());
    }
    let mut code = 0;
    if unsafe { GetExitCodeProcess(handle.as_raw_handle(), &mut code) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    if code != 0 {
        return Err(RuntimeError::Conflict(format!(
            "Silent lnwjud Setup failed (exit {code}); see native/setup-last.log"
        )));
    }
    Ok(())
}

// The renderer writes this receipt only after a successful runtime snapshot.
// A process spawn alone is not a successful update or recovery.
fn renderer_ready(path: &Path) -> Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if !crate::profiles::is_regular(&metadata) || metadata.len() != 5 {
        return Err(denied("Invalid desktop readiness receipt"));
    }
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .custom_flags(0x00200000) // FILE_FLAG_OPEN_REPARSE_POINT
        .open(path)?;
    let metadata = file.metadata()?;
    if !crate::profiles::is_regular(&metadata) || metadata.len() != 5 {
        return Err(denied("Invalid desktop readiness receipt"));
    }
    let mut bytes = [0; 5];
    file.read_exact(&mut bytes)?;
    if &bytes != b"ready" {
        return Err(denied("Invalid desktop readiness receipt"));
    }
    Ok(true)
}

async fn wait_for_renderer(
    child: &mut std::process::Child,
    receipt: &Path,
    timeout: Duration,
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if child.try_wait()?.is_some() {
            return Err(RuntimeError::Conflict(
                "The restarted Desktop exited before readiness was verified".to_owned(),
            ));
        }
        if renderer_ready(receipt)? {
            if child.try_wait()?.is_none() {
                return Ok(());
            }
            return Err(RuntimeError::Conflict(
                "The restarted Desktop exited during readiness verification".to_owned(),
            ));
        }
        if Instant::now() >= deadline {
            return Err(RuntimeError::Conflict(
                "The restarted Desktop did not report readiness before the deadline".to_owned(),
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn read_manifest(path: &Path) -> Result<Manifest> {
    let file = File::open(path)?;
    if file.metadata()?.len() > 64 * 1024 {
        return Err(denied("Invalid update handoff"));
    }
    serde_json::from_reader(file).map_err(|_| denied("Invalid update handoff"))
}

pub async fn apply_staged() -> Result<()> {
    let worker = dunce::canonicalize(std::env::current_exe()?)?;
    if worker.file_name().and_then(|n| n.to_str()) != Some("lnwjud-update-worker.exe") {
        return Err(denied("Invalid update worker location"));
    }
    let dir = worker.parent().ok_or(RuntimeError::Unavailable)?;
    let manifest = read_manifest(&dir.join(MANIFEST))?;
    if installation_root(&manifest.previous)? != manifest.root
        || verified_active_slot(&manifest.root, env!("CARGO_PKG_VERSION"))? != manifest.previous
    {
        return Err(denied("The previous installation could not be verified"));
    }
    let raw = unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            manifest.parent,
        )
    };
    if raw.is_null() {
        return Err(io::Error::last_os_error().into());
    }
    let parent = unsafe { OwnedHandle::from_raw_handle(raw) };
    if parent_image(&parent)? != manifest.previous {
        return Err(denied(
            "The update worker parent is not the verified previous Desktop",
        ));
    }
    File::create_new(dir.join(READY))?.sync_all()?;
    let wait = unsafe { WaitForSingleObject(parent.as_raw_handle(), 90_000) };
    if wait == WAIT_TIMEOUT {
        return Err(RuntimeError::Conflict(
            "lnwjud did not close; update cancelled".to_owned(),
        ));
    }
    if wait != WAIT_OBJECT_0 {
        return Err(io::Error::last_os_error().into());
    }
    let mut exit = 1;
    if unsafe { GetExitCodeProcess(parent.as_raw_handle(), &mut exit) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let result: Result<PathBuf> = async {
        if exit != 0 || !dir.join(GO).is_file() {
            return Err(denied("lnwjud did not shut down cleanly; update cancelled"));
        }
        // Verify the official metadata again in the independent worker.
        let latest = package_for(&fetch_latest().await?, &manifest.package.version)?;
        if !same_package(&latest, &manifest.package) {
            return Err(denied("The official update asset changed"));
        }
        let package = dir.join(PACKAGE);
        let _locked = verified_package(&package, &latest)?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            match crate::windows_deploy::require_idle(&manifest.root) {
                Ok(()) => break,
                Err(error) if Instant::now() >= deadline => return Err(error),
                Err(_) => tokio::time::sleep(Duration::from_millis(250)).await,
            }
        }
        silent_setup(&package, &manifest.root)?;
        verified_active_slot(&manifest.root, &latest.version)
    }
    .await;
    // Never restart an elevated process. This worker still has the original
    // desktop user's token; only NSIS may have requested OS elevation.
    let restart = match &result {
        Ok(path) => path.clone(),
        Err(_) => verified_active_slot(&manifest.root, env!("CARGO_PKG_VERSION"))
            .map_err(|_| RuntimeError::Conflict(
                "Update failed and the previous active release could not be verified; see native/setup-last.log".to_owned()
            ))?,
    };
    // Use a new receipt path for each restart so a stale receipt cannot be
    // mistaken for health of this exact child. Keep evidence on failure.
    let health_dir = tempfile::Builder::new()
        .prefix("restart-health-")
        .tempdir_in(dir)?
        .keep();
    let receipt = health_dir.join("renderer-ready");
    let mut child = Command::new(restart)
        .arg("--ready-file")
        .arg(&receipt)
        .current_dir(&manifest.root)
        .spawn()?;
    if let Err(error) = wait_for_renderer(&mut child, &receipt, Duration::from_secs(90)).await {
        // Do not kill a potentially live Desktop or switch registry/service
        // versions without a verified rollback transaction.
        return Err(RuntimeError::Conflict(format!(
            "Desktop restart health is unverified: {error}; update evidence retained at {}",
            dir.display()
        )));
    }
    let _ = fs::remove_file(&receipt);
    let _ = fs::remove_dir(&health_dir);
    for name in [PACKAGE, MANIFEST, READY, GO] {
        let _ = fs::remove_file(dir.join(name));
    }
    result.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn renderer_receipt_must_be_a_regular_file_with_exact_contents() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let receipt = dir.path().join("renderer-ready");
        assert!(!renderer_ready(&receipt)?);
        fs::write(&receipt, b"wrong")?;
        assert!(renderer_ready(&receipt).is_err());
        fs::write(&receipt, b"ready!")?;
        assert!(renderer_ready(&receipt).is_err());
        fs::write(&receipt, b"ready")?;
        assert!(renderer_ready(&receipt)?);
        assert!(renderer_ready(dir.path()).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn exited_desktop_cannot_pass_health_check_even_with_receipt() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let receipt = dir.path().join("renderer-ready");
        fs::write(&receipt, b"ready")?;
        let mut child = Command::new("cmd.exe")
            .args(["/D", "/C", "exit", "0"])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        child.wait()?;
        assert!(
            wait_for_renderer(&mut child, &receipt, Duration::from_secs(1))
                .await
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn only_exact_stable_setup_with_github_sha256_is_allowed() -> Result<()> {
        let mut release = Release {
            tag_name: "v999.0.0".into(),
            draft: false,
            prerelease: false,
            assets: vec![Asset {
                name: "lnwjud-Setup-999.0.0.exe".into(),
                browser_download_url: format!(
                    "{REPOSITORY}/releases/download/v999.0.0/lnwjud-Setup-999.0.0.exe"
                ),
                size: 3,
                digest: Some(format!("sha256:{}", hex::encode(Sha256::digest(b"abc")))),
            }],
        };
        let package = package_for(&release, "999.0.0")?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(PACKAGE);
        fs::write(&path, b"abc")?;
        drop(verified_package(&path, &package)?);
        fs::write(&path, b"abd")?;
        assert!(verified_package(&path, &package).is_err());
        release.assets[0].digest = None;
        assert!(package_for(&release, "999.0.0").is_err());
        release.assets[0].digest = Some(format!("sha256:{}", "a".repeat(64)));
        release.assets[0].browser_download_url = "https://example.invalid/setup.exe".into();
        assert!(package_for(&release, "999.0.0").is_err());
        assert!(!redirect_allowed(
            &reqwest::Url::parse("https://github.com.example.invalid/a").unwrap()
        ));
        assert!(!redirect_allowed(
            &reqwest::Url::parse("http://github.com/a").unwrap()
        ));
        assert!(redirect_allowed(
            &reqwest::Url::parse("https://release-assets.githubusercontent.com/a").unwrap()
        ));
        Ok(())
    }
}
