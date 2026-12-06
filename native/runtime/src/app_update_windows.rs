//! Windows one-click updater. The installed desktop downloads a verified
//! package before closing; a separate non-elevated worker waits for shutdown,
//! invokes the standard NSIS installer silently, and restarts the active slot.
#[cfg(test)]
use super::{Asset, REPOSITORY, redirect_allowed};
use super::{
    Package, Release, download, fetch_latest, fetch_tagged, newer_release, published_asset,
    same_package,
};
use crate::desktop_profile::AppUpdateProfile;
use crate::{Result, RuntimeError};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    Security::{
        CheckTokenMembership, CreateWellKnownSid, GetTokenInformation, SECURITY_MAX_SID_SIZE,
        TOKEN_ELEVATION, TOKEN_ELEVATION_TYPE, TOKEN_QUERY, TokenElevation, TokenElevationType,
        TokenElevationTypeFull, WinBuiltinAdministratorsSid,
    },
    System::Threading::{
        CREATE_NO_WINDOW, GetCurrentProcess, GetExitCodeProcess, OpenProcess, OpenProcessToken,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW,
        WaitForSingleObject,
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
const ROLLBACK: &str = "rollback-setup.exe";
const PROVENANCE: &str = "NATIVE-PROVENANCE-win32-x64.json";
const MAX_PROVENANCE: u64 = 64 * 1024;
const MANIFEST: &str = "update.json";
const READY: &str = "worker-ready";
const GO: &str = "shutdown-complete";
const REGISTRY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\c598442a-a91e-53a9-b4b0-5546c99d3bbf";

#[path = "app_update_windows/portable.rs"]
mod portable;
pub use portable::{apply_staged_portable, stage_portable, supports_portable};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    package: Package,
    rollback: Package,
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
    setup_for(release, version)
}

fn setup_for(release: &Release, version: &str) -> Result<Package> {
    published_asset(
        release,
        version,
        &format!("lnwjud-Setup-{version}.exe"),
        MAX_SETUP,
    )
}

async fn rollback_package(previous: &Path, provenance_path: &Path) -> Result<Package> {
    let version = env!("CARGO_PKG_VERSION");
    let release = fetch_tagged(version).await?;
    let setup = setup_for(&release, version)?;
    let slot = previous
        .parent()
        .and_then(Path::parent)
        .ok_or(RuntimeError::Unavailable)?;
    let installed = crate::windows_deploy::verify_update_slot(slot, version)?;
    let proven = release_provenance(&release, version, provenance_path).await?;
    verify_rollback_provenance(&proven, &setup, &installed)?;
    Ok(setup)
}

async fn release_provenance(
    release: &Release,
    version: &str,
    path: &Path,
) -> Result<serde_json::Value> {
    let provenance = published_asset(release, version, PROVENANCE, MAX_PROVENANCE)?;
    download(&provenance, path, |_| {}).await?;
    let receipt = verified_package(path, &provenance)?;
    serde_json::from_reader(receipt).map_err(|error| {
        RuntimeError::Denied(format!(
            "The published release provenance is invalid: {error}"
        ))
    })
}

fn verify_rollback_provenance(
    proven: &serde_json::Value,
    setup: &Package,
    installed: &crate::windows_deploy::UpdateSlotIdentity,
) -> Result<()> {
    let artifacts = proven["artifacts"]
        .as_array()
        .ok_or_else(|| denied("The previous release provenance is invalid"))?;
    let mut matching = artifacts
        .iter()
        .filter(|asset| asset["name"].as_str() == Some(setup.name.as_str()));
    let exact = matching.next().is_some_and(|asset| {
        asset["sizeBytes"].as_u64() == Some(setup.size)
            && asset["sha256"].as_str() == Some(setup.digest.as_str())
    });
    if proven["kind"] != "lnwjud-native-production"
        || proven["target"] != "win32-x64"
        || proven["mode"] != "release"
        || proven["releaseParity"] != true
        || proven["sourceDirty"] != false
        || proven["version"].as_str() != Some(setup.version.as_str())
        || proven["desktopBuild"]["runtimeSha256"].as_str()
            != Some(installed.runtime_sha256.as_str())
        || proven["desktopBuild"]["desktopSha256"].as_str()
            != Some(installed.desktop_sha256.as_str())
        || !exact
        || matching.next().is_some()
    {
        return Err(denied(
            "The published rollback Setup does not match the installed Desktop",
        ));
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
    if require_unelevated_desktop().is_err() {
        return false;
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| {
            let root = installation_root(&exe).ok()?;
            let active = active_slot(&root, env!("CARGO_PKG_VERSION")).ok()?;
            (dunce::canonicalize(exe).ok()? == active).then_some(())
        })
        .is_some()
}

fn desktop_is_administrative(
    elevated: bool,
    administrators_enabled: bool,
    split_full_elevation: bool,
) -> bool {
    elevated && administrators_enabled && split_full_elevation
}

fn token_has_administrator_privileges() -> Result<bool> {
    let mut sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut size = sid.len() as u32;
    if unsafe {
        CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            std::ptr::null_mut(),
            sid.as_mut_ptr().cast(),
            &mut size,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    let mut member: windows_sys::core::BOOL = 0;
    // A NULL token handle makes the API use the calling thread's primary
    // token. Passing a primary token handle directly is rejected with
    // ERROR_NO_IMPERSONATION_TOKEN on Windows.
    if unsafe { CheckTokenMembership(std::ptr::null_mut(), sid.as_mut_ptr().cast(), &mut member) }
        == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(member != 0)
}

pub fn require_unelevated_desktop() -> Result<()> {
    let mut raw = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut returned = 0;
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    if returned as usize != std::mem::size_of::<TOKEN_ELEVATION>() {
        return Err(denied("Update restart requires a non-elevated Desktop"));
    }
    let mut elevation_type: TOKEN_ELEVATION_TYPE = 0;
    let mut type_returned = 0;
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevationType,
            (&mut elevation_type as *mut TOKEN_ELEVATION_TYPE).cast(),
            std::mem::size_of::<TOKEN_ELEVATION_TYPE>() as u32,
            &mut type_returned,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    if type_returned as usize != std::mem::size_of::<TOKEN_ELEVATION_TYPE>() {
        return Err(denied("Update restart requires a non-elevated Desktop"));
    }
    // Only explicit split-token full elevation (TokenElevationTypeFull) is
    // rejected; UAC-disabled / non-split hosts (TokenElevationTypeDefault) and
    // limited tokens cannot be de-elevated by Explorer.
    if desktop_is_administrative(
        elevation.TokenIsElevated != 0,
        token_has_administrator_privileges()?,
        elevation_type == TokenElevationTypeFull,
    ) {
        return Err(denied("Update restart requires a non-elevated Desktop"));
    }
    Ok(())
}

pub struct StagedUpdate {
    directory: tempfile::TempDir,
    worker_argument: &'static str,
}

pub async fn stage(version: &str, on_progress: impl Fn(u8)) -> Result<StagedUpdate> {
    require_unelevated_desktop()?;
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
    let rollback = rollback_package(&previous, &directory.path().join("predecessor.json")).await?;
    let total = rollback.size + package.size;
    download(&rollback, &directory.path().join(ROLLBACK), |percent| {
        on_progress((u64::from(percent) * rollback.size / total) as u8);
    })
    .await?;
    download(&package, &directory.path().join(PACKAGE), |percent| {
        on_progress(((100 * rollback.size + u64::from(percent) * package.size) / total) as u8);
    })
    .await?;
    fs::copy(&previous, directory.path().join("lnwjud-update-worker.exe"))?;
    let manifest = Manifest {
        package,
        rollback,
        root,
        previous,
        parent: std::process::id(),
    };
    let mut file = File::create_new(directory.path().join(MANIFEST))?;
    serde_json::to_writer(&mut file, &manifest).map_err(|_| RuntimeError::Unavailable)?;
    file.flush()?;
    file.sync_all()?;
    Ok(StagedUpdate {
        directory,
        worker_argument: "--apply-staged-app-update",
    })
}

impl StagedUpdate {
    // Return the handoff marker only after the worker has obtained a handle
    // to this exact parent process. It cannot install before a clean shutdown.
    pub async fn launch(self) -> Result<PathBuf> {
        let mut worker = Command::new(self.directory.path().join("lnwjud-update-worker.exe"))
            .arg(self.worker_argument)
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
    file.rewind()?;
    Ok(file)
}

fn installation_scope_for_root(root: &Path) -> Option<crate::windows_installations::InstallScope> {
    let target = dunce::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    for (hive, scope) in [
        (
            HKEY_CURRENT_USER,
            crate::windows_installations::InstallScope::CurrentUser,
        ),
        (
            HKEY_LOCAL_MACHINE,
            crate::windows_installations::InstallScope::AllUsers,
        ),
    ] {
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            let Ok(key) =
                RegKey::predef(hive).open_subkey_with_flags(REGISTRY, KEY_QUERY_VALUE | view)
            else {
                continue;
            };
            let Ok(location) = key.get_value::<String, _>("InstallLocation") else {
                continue;
            };
            if dunce::canonicalize(location).ok().as_deref() == Some(target.as_path()) {
                return Some(scope);
            }
        }
    }
    None
}

fn setup_shell_verb(scope: Option<crate::windows_installations::InstallScope>) -> &'static str {
    match scope {
        Some(crate::windows_installations::InstallScope::CurrentUser) => "open",
        Some(crate::windows_installations::InstallScope::AllUsers) | None => "runas",
    }
}

fn silent_setup(path: &Path, root: &Path) -> Result<()> {
    let file = wide(path.as_os_str());
    let mut parameters = std::ffi::OsString::from("/S /oneclick-update /D=");
    parameters.push(root);
    let args = wide(&parameters);
    let dir = wide(root.as_os_str());
    let verb = wide(std::ffi::OsStr::new(setup_shell_verb(
        installation_scope_for_root(root),
    )));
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

async fn wait_for_installation_idle(root: &Path) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match crate::windows_deploy::require_idle(root) {
            Ok(()) => return Ok(()),
            Err(error) if Instant::now() >= deadline => return Err(error),
            Err(_) => tokio::time::sleep(Duration::from_millis(250)).await,
        }
    }
}

// The worker retains the original desktop user's token. Only the validated
// installer may ask Windows for elevation.
async fn restart_desktop(
    path: &Path,
    root: &Path,
    evidence: &Path,
    staged_profile: Option<&Path>,
) -> Result<Child> {
    restart_desktop_with_origin(path, root, evidence, staged_profile, None).await
}

async fn restart_desktop_with_origin(
    path: &Path,
    root: &Path,
    evidence: &Path,
    staged_profile: Option<&Path>,
    portable_executable: Option<&Path>,
) -> Result<Child> {
    let health = tempfile::Builder::new()
        .prefix("restart-health-")
        .tempdir_in(evidence)?;
    let receipt = health.path().join("renderer-ready");
    let mut command = Command::new(path);
    command.arg("--ready-file").arg(&receipt).current_dir(root);
    if let Some(profile) = staged_profile {
        command.arg("--staged-app-profile").arg(profile);
    }
    if let Some(executable) = portable_executable {
        command
            .arg("--portable-root")
            .arg(root)
            .arg("--portable-executable")
            .arg(executable);
    }
    let mut child = command.spawn()?;
    if let Err(error) = wait_for_renderer(&mut child, &receipt, Duration::from_secs(90)).await {
        if staged_profile.is_some() {
            stop_update_preview(&mut child)?;
        }
        let _ = health.keep();
        return Err(error);
    }
    Ok(child)
}

fn stop_update_preview(child: &mut Child) -> Result<()> {
    // Only this child was started with an isolated profile and a hidden window.
    // Wait for its process handle before trying to replace the active package.
    if child.try_wait()?.is_none() {
        child.kill()?;
        child.wait()?;
    }
    Ok(())
}

async fn restore_previous(
    manifest: &Manifest,
    evidence: &Path,
    installed_candidate: Option<&Path>,
    rollback_locked: Option<&File>,
) -> Result<()> {
    let previous_version = env!("CARGO_PKG_VERSION");
    let current_previous = verified_active_slot(&manifest.root, previous_version).ok();
    if current_previous.as_deref() != Some(manifest.previous.as_path()) {
        let candidate = installed_candidate.ok_or_else(|| {
            denied("The updater cannot identify the active installation for rollback")
        })?;
        let _rollback_locked = rollback_locked
            .ok_or_else(|| denied("The saved rollback package could not be verified"))?;
        if verified_active_slot(&manifest.root, &manifest.package.version)? != candidate {
            return Err(denied(
                "The registered Desktop changed after the update started",
            ));
        }
        wait_for_installation_idle(&manifest.root).await?;
        silent_setup(&evidence.join(ROLLBACK), &manifest.root)?;
        if verified_active_slot(&manifest.root, previous_version)? != manifest.previous {
            return Err(denied(
                "The restored Setup did not select the exact previous application",
            ));
        }
    }
    restart_desktop(&manifest.previous, &manifest.root, evidence, None).await?;
    Ok(())
}

pub async fn apply_staged() -> Result<()> {
    require_unelevated_desktop()?;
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
    let mut installed_candidate = None;
    let mut rollback_locked = None;
    let result: Result<()> = async {
        if exit != 0 || !renderer_ready(&dir.join(GO))? {
            return Err(denied("lnwjud did not shut down cleanly; update cancelled"));
        }
        // Verify the official metadata again in the independent worker.
        let latest = package_for(&fetch_latest().await?, &manifest.package.version)?;
        if !same_package(&latest, &manifest.package) {
            return Err(denied("The official update asset changed"));
        }
        let package = dir.join(PACKAGE);
        let _locked = verified_package(&package, &latest)?;
        let rollback =
            rollback_package(&manifest.previous, &dir.join("worker-predecessor.json")).await?;
        if !same_package(&rollback, &manifest.rollback) {
            return Err(denied("The official rollback artifact changed"));
        }
        rollback_locked = Some(verified_package(&dir.join(ROLLBACK), &rollback)?);
        wait_for_installation_idle(&manifest.root).await?;
        let profile = tokio::task::spawn_blocking(|| {
            AppUpdateProfile::prepare(&crate::desktop_profile::default_root()?)
        })
        .await
        .map_err(|_| RuntimeError::Unavailable)??;
        silent_setup(&package, &manifest.root)?;
        let candidate = verified_active_slot(&manifest.root, &latest.version)?;
        installed_candidate = Some(candidate.clone());
        let mut child = restart_desktop(
            &candidate,
            &manifest.root,
            dir,
            Some(profile.candidate_path()),
        )
        .await?;
        if let Err(error) = profile.promote() {
            stop_update_preview(&mut child)?;
            return Err(error);
        }
        Ok(())
    }
    .await;
    if let Err(error) = result {
        return match restore_previous(
            &manifest,
            dir,
            installed_candidate.as_deref(),
            rollback_locked.as_ref(),
        )
        .await
        {
            Ok(()) => Err(RuntimeError::Conflict(format!(
                "The update failed and the previous Desktop was restored: {error}"
            ))),
            Err(rollback) => Err(RuntimeError::Conflict(format!(
                "Update failed: {error}. Rollback was not verified: {rollback}. Evidence: {}",
                dir.display(),
            ))),
        };
    }
    drop(rollback_locked);
    for name in [
        PACKAGE,
        ROLLBACK,
        MANIFEST,
        READY,
        GO,
        "predecessor.json",
        "worker-predecessor.json",
    ] {
        let _ = fs::remove_file(dir.join(name));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restricted_administrator_tokens_are_not_administrative() {
        assert!(desktop_is_administrative(true, true, true));
        assert!(!desktop_is_administrative(true, true, false));
        assert!(!desktop_is_administrative(true, false, true));
        assert!(!desktop_is_administrative(false, true, true));
        assert!(!desktop_is_administrative(false, false, false));
    }

    #[test]
    fn setup_shell_verb_matches_installation_scope() {
        use crate::windows_installations::InstallScope;
        assert_eq!(setup_shell_verb(Some(InstallScope::CurrentUser)), "open");
        assert_eq!(setup_shell_verb(Some(InstallScope::AllUsers)), "runas");
        assert_eq!(setup_shell_verb(None), "runas");
    }

    #[test]
    fn current_process_can_query_administrator_privileges() {
        assert!(token_has_administrator_privileges().is_ok());
    }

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
#[test]
fn rollback_provenance_binds_the_exact_predecessor_binaries_and_installer() -> Result<()> {
    let setup = Package {
        name: "lnwjud-Setup-6.0.0.exe".to_owned(),
        version: "6.0.0".to_owned(),
        digest: "a".repeat(64),
        size: 100,
    };
    let installed = crate::windows_deploy::UpdateSlotIdentity {
        runtime_sha256: "b".repeat(64),
        desktop_sha256: "c".repeat(64),
    };
    let mut receipt = serde_json::json!({
        "kind": "lnwjud-native-production", "target": "win32-x64", "mode": "release",
        "releaseParity": true, "sourceDirty": false, "version": setup.version,
        "desktopBuild": { "runtimeSha256": installed.runtime_sha256, "desktopSha256": installed.desktop_sha256 },
        "artifacts": [{ "name": setup.name, "sha256": setup.digest, "sizeBytes": setup.size }],
    });
    verify_rollback_provenance(&receipt, &setup, &installed)?;
    receipt["desktopBuild"]["desktopSha256"] = serde_json::Value::String("d".repeat(64));
    assert!(verify_rollback_provenance(&receipt, &setup, &installed).is_err());
    receipt["desktopBuild"]["desktopSha256"] =
        serde_json::Value::String(installed.desktop_sha256.clone());
    receipt["artifacts"][0]["sha256"] = serde_json::Value::String("e".repeat(64));
    assert!(verify_rollback_provenance(&receipt, &setup, &installed).is_err());
    Ok(())
}
