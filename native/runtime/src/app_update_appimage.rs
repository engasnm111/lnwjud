//! Operator-approved replacement of a user-owned Linux AppImage.
use super::{
    Package, Release, download, fetch_latest, fetch_tagged, invalid_asset, newer_release,
    published_asset, same_package,
};
use crate::{Result, RuntimeError, desktop_profile::AppUpdateProfile};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::CStr,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const MAX_APPIMAGE: u64 = 512 * 1024 * 1024;
const WORKER: &str = "lnwjud-appimage-update";
const MANIFEST: &str = "update.json";
const NEXT: &str = "candidate.AppImage";
const PREVIOUS: &str = "previous.AppImage";
const READY: &str = "worker-ready";
const GO: &str = "shutdown-complete";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    launcher: PathBuf,
    parent_image: PathBuf,
    parent_pid: u32,
    previous: Package,
    next: Package,
}

fn package(release: &Release, version: &str) -> Result<Package> {
    let architecture = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        _ => return Err(invalid_asset("Unsupported AppImage architecture")),
    };
    published_asset(
        release,
        version,
        &format!("lnwjud-{version}-{architecture}.AppImage"),
        MAX_APPIMAGE,
    )
}

fn uid() -> u32 {
    // This updater never installs with privileges beyond its owning user.
    unsafe { libc::geteuid() }
}

fn mode_allowed_for_owner(mode: u32, is_dir: bool, private_user_group: bool) -> bool {
    if mode & 0o6002 != 0 {
        return false;
    }
    if !is_dir && mode & 0o100 == 0 {
        return false;
    }
    if mode & 0o020 != 0 && !private_user_group {
        return false;
    }
    true
}

fn group_write_is_private_user_group(owner_uid: u32, file_gid: u32) -> bool {
    if owner_uid == 0 {
        return false;
    }
    let mut pwd = unsafe { std::mem::zeroed::<libc::passwd>() };
    let mut pw_ptr = std::ptr::null_mut();
    let mut pw_buf = vec![0u8; 4096];
    let pw_rc = unsafe {
        libc::getpwuid_r(
            owner_uid,
            &mut pwd,
            pw_buf.as_mut_ptr().cast(),
            pw_buf.len(),
            &mut pw_ptr,
        )
    };
    if pw_rc != 0 || pw_ptr.is_null() || pwd.pw_gid != file_gid || pwd.pw_name.is_null() {
        return false;
    }
    let owner_name = unsafe { CStr::from_ptr(pwd.pw_name) };
    let mut grp = unsafe { std::mem::zeroed::<libc::group>() };
    let mut gr_ptr = std::ptr::null_mut();
    let mut gr_buf = vec![0u8; 4096];
    let gr_rc = unsafe {
        libc::getgrgid_r(
            file_gid,
            &mut grp,
            gr_buf.as_mut_ptr().cast(),
            gr_buf.len(),
            &mut gr_ptr,
        )
    };
    if gr_rc != 0 || gr_ptr.is_null() {
        return false;
    }
    if grp.gr_mem.is_null() {
        return true;
    }
    let mut cursor = grp.gr_mem;
    while !unsafe { *cursor }.is_null() {
        let member = unsafe { CStr::from_ptr(*cursor) };
        if member != owner_name {
            return false;
        }
        cursor = unsafe { cursor.add(1) };
    }
    true
}

fn open_image(path: &Path) -> Result<File> {
    let image = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = image.metadata()?;
    let current_uid = uid();
    let private_upg = (metadata.mode() & 0o020 == 0)
        || group_write_is_private_user_group(current_uid, metadata.gid());
    if !metadata.is_file()
        || metadata.uid() != current_uid
        || !mode_allowed_for_owner(metadata.mode(), false, private_upg)
    {
        return Err(invalid_asset(
            "The AppImage must be an executable regular file owned by the desktop user",
        ));
    }
    Ok(image)
}

fn origin() -> Result<(PathBuf, PathBuf)> {
    let mount = std::env::var_os("APPDIR")
        .map(PathBuf::from)
        .ok_or(RuntimeError::Unavailable)?;
    let image = std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .ok_or(RuntimeError::Unavailable)?;
    let current = std::env::current_exe()?;
    if !mount.is_absolute() || fs::canonicalize(mount)?.join("usr/bin/lnwjud") != current {
        return Err(invalid_asset("Start the packaged AppImage before updating"));
    }
    let image = validate_launcher(&image)?;
    Ok((image, current))
}

fn validate_launcher(image: &Path) -> Result<PathBuf> {
    if uid() == 0
        || !image.is_absolute()
        || image.extension().and_then(|ext| ext.to_str()) != Some("AppImage")
    {
        return Err(invalid_asset(
            "A user-owned AppImage installation is required",
        ));
    }
    let image = fs::canonicalize(image)?;
    let dir = image
        .parent()
        .ok_or(RuntimeError::Unavailable)?
        .metadata()?;
    let current_uid = uid();
    let private_upg =
        (dir.mode() & 0o020 == 0) || group_write_is_private_user_group(current_uid, dir.gid());
    if dir.uid() != current_uid || !mode_allowed_for_owner(dir.mode(), true, private_upg) {
        return Err(invalid_asset(
            "The AppImage directory must be owned by the desktop user",
        ));
    }
    drop(open_image(&image)?);
    Ok(image)
}

pub fn supported() -> bool {
    origin().is_ok()
}

fn verified_file(path: &Path, package: &Package) -> Result<File> {
    let mut source = open_image(path)?;
    if source.metadata()?.len() != package.size {
        return Err(invalid_asset(
            "AppImage length does not match the official release",
        ));
    }
    let mut content = (&mut source).take(package.size + 1);
    let mut digest = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = content.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    if content.limit() != 1 || hex::encode(digest.finalize()) != package.digest {
        return Err(invalid_asset(
            "AppImage SHA-256 or length does not match the official release",
        ));
    }
    Ok(source)
}

fn replace_appimage(
    launcher: &Path,
    current: &Package,
    staged: &Path,
    candidate: &Package,
) -> Result<()> {
    let active = verified_file(launcher, current)?;
    let candidate = verified_file(staged, candidate)?;
    for (path, handle) in [(launcher, active), (staged, candidate)] {
        let pinned = handle.metadata()?;
        let named = fs::symlink_metadata(path)?;
        if !named.is_file() || (named.dev(), named.ino()) != (pinned.dev(), pinned.ino()) {
            return Err(invalid_asset(
                "The AppImage identity changed before replacement",
            ));
        }
    }
    fs::rename(staged, launcher)?;
    Ok(())
}

fn securely_write(path: &Path, value: &[u8]) -> Result<()> {
    let mut receipt =
        tempfile::NamedTempFile::new_in(path.parent().ok_or(RuntimeError::Unavailable)?)?;
    receipt.write_all(value)?;
    receipt.as_file().sync_all()?;
    receipt
        .persist_noclobber(path)
        .map_err(|error| error.error)?;
    Ok(())
}

pub struct StagedUpdate(tempfile::TempDir);

fn create_update_directory(folder: &Path) -> Result<tempfile::TempDir> {
    Ok(tempfile::Builder::new()
        .prefix(".lnwjud-appimage-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(folder)?)
}

fn check_update_directory(directory: &Path) -> Result<()> {
    let info = directory.metadata()?;
    if !info.is_dir() || info.uid() != uid() || info.mode() & 0o077 != 0 {
        return Err(invalid_asset("Invalid AppImage update worker directory"));
    }
    Ok(())
}

pub async fn stage(version: &str, progress: impl Fn(u8)) -> Result<StagedUpdate> {
    let (launcher, parent_image) = origin()?;
    let latest = fetch_latest().await?;
    if newer_release(&latest, env!("CARGO_PKG_VERSION")) != Some(version) {
        return Err(invalid_asset(
            "The selected AppImage update is no longer current",
        ));
    }
    let next = package(&latest, version)?;
    let current = env!("CARGO_PKG_VERSION");
    let previous = package(&fetch_tagged(current).await?, current)?;
    let folder = launcher.parent().ok_or(RuntimeError::Unavailable)?;
    let directory = create_update_directory(folder)?;
    let saved = directory.path().join(PREVIOUS);
    // Keep a private copy of the original package, even if the launcher gets replaced.
    fs::copy(&launcher, &saved)?;
    verified_file(&saved, &previous)?.sync_all()?;
    let candidate = directory.path().join(NEXT);
    download(&next, &candidate, progress).await?;
    fs::set_permissions(&candidate, fs::Permissions::from_mode(0o700))?;
    let worker = directory.path().join(WORKER);
    fs::copy(&parent_image, &worker)?;
    fs::set_permissions(worker, fs::Permissions::from_mode(0o700))?;
    let manifest = Manifest {
        launcher,
        parent_image,
        parent_pid: std::process::id(),
        previous,
        next,
    };
    let metadata = serde_json::to_vec(&manifest).map_err(|_| RuntimeError::Unavailable)?;
    securely_write(&directory.path().join(MANIFEST), &metadata)?;
    Ok(StagedUpdate(directory))
}

fn linux_command(path: &Path) -> Command {
    let mut command = Command::new(path);
    for name in ["APPIMAGE", "APPDIR", "ARGV0", "OWD", "LNWJUD_DESKTOP_READY"] {
        command.env_remove(name);
    }
    command
}

impl StagedUpdate {
    pub async fn launch(self) -> Result<PathBuf> {
        let mut child = linux_command(&self.0.path().join(WORKER))
            .arg("--apply-staged-appimage-update")
            .current_dir(self.0.path())
            .stdin(Stdio::null())
            .spawn()?;
        let receipt = self.0.path().join(READY);
        if let Err(error) = wait_for_receipt(&mut child, &receipt, Duration::from_secs(20)).await {
            let _ = stop_child(&mut child);
            return Err(error);
        }
        Ok(self.0.keep().join(GO))
    }
}

fn parent_handle(manifest: &Manifest) -> Result<OwnedFd> {
    let process = format!("/proc/{}", manifest.parent_pid);
    // A pidfd remains tied to the original process even if its numeric PID is reused.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_pidfd_open,
            libc::c_long::from(manifest.parent_pid),
            0,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    if fs::metadata(&process)?.uid() != uid()
        || fs::read_link(Path::new(&process).join("exe"))? != manifest.parent_image
    {
        return Err(invalid_asset("The AppImage update parent changed"));
    }
    Ok(fd)
}

fn wait_for_parent(parent: OwnedFd) -> Result<()> {
    let mut poll = libc::pollfd {
        fd: parent.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let result = unsafe { libc::poll(&mut poll, 1, 90_000) };
    if result < 0 {
        return Err(io::Error::last_os_error().into());
    }
    if result == 0 || poll.revents & libc::POLLIN == 0 {
        return Err(invalid_asset(
            "The previous AppImage did not finish shutting down",
        ));
    }
    Ok(())
}

fn readiness_receipt(path: &Path) -> Result<bool> {
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let info = file.metadata()?;
    if !info.is_file() || info.len() != 5 {
        return Err(invalid_asset("Invalid AppImage readiness receipt"));
    }
    let mut value = [0; 5];
    file.read_exact(&mut value)?;
    if &value != b"ready" {
        return Err(invalid_asset("Invalid AppImage readiness receipt"));
    }
    Ok(true)
}

async fn wait_for_receipt(child: &mut Child, receipt: &Path, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if child.try_wait()?.is_some() {
            return Err(RuntimeError::Conflict(
                "The AppImage process exited before reporting readiness".to_owned(),
            ));
        }
        if readiness_receipt(receipt)? && child.try_wait()?.is_none() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(RuntimeError::Conflict(
                "The AppImage did not report readiness before the deadline".to_owned(),
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn stop_child(child: &mut Child) -> io::Result<()> {
    if child.try_wait()?.is_none() {
        child.kill()?;
        child.wait()?;
    }
    Ok(())
}

fn stop_desktop(child: &mut Child) -> io::Result<()> {
    if child.try_wait()?.is_none() {
        // Own only the new process group created for this AppImage launch.
        let pid = i32::try_from(child.id()).map_err(io::Error::other)?;
        if unsafe { libc::kill(-pid, libc::SIGKILL) } != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error);
            }
        }
        child.wait()?;
    }
    Ok(())
}

async fn start_desktop(launcher: &Path, directory: &Path, profile: Option<&Path>) -> Result<Child> {
    let temporary = tempfile::tempdir_in(directory)?;
    let receipt = temporary.path().join("renderer-ready");
    let mut command = linux_command(launcher);
    command.arg("--ready-file").arg(&receipt).process_group(0);
    if let Some(profile) = profile {
        command.arg("--staged-app-profile").arg(profile);
    }
    let mut child = command.spawn()?;
    if let Err(error) = wait_for_receipt(&mut child, &receipt, Duration::from_secs(90)).await {
        stop_desktop(&mut child)?;
        return Err(error);
    }
    Ok(child)
}

async fn replace_and_start(
    manifest: &Manifest,
    directory: &Path,
    profile_root: &Path,
    replaced: &mut bool,
) -> Result<()> {
    // Preparing the candidate waits (bounded) for the outgoing STDIO broker to
    // release `profile-host.lock`, so it must not run on a runtime worker.
    let profile_root = profile_root.to_path_buf();
    let profile = tokio::task::spawn_blocking(move || AppUpdateProfile::prepare(&profile_root))
        .await
        .map_err(|_| RuntimeError::Unavailable)??;
    verified_file(&directory.join(PREVIOUS), &manifest.previous)?;
    replace_appimage(
        &manifest.launcher,
        &manifest.previous,
        &directory.join(NEXT),
        &manifest.next,
    )?;
    *replaced = true;
    File::open(directory.parent().ok_or(RuntimeError::Unavailable)?)?.sync_all()?;
    let mut child = start_desktop(
        &manifest.launcher,
        directory,
        Some(profile.candidate_path()),
    )
    .await?;
    if let Err(error) = profile.promote() {
        stop_desktop(&mut child)?;
        return Err(error);
    }
    Ok(())
}

async fn restore_previous(manifest: &Manifest, directory: &Path, replaced: bool) -> Result<Child> {
    if replaced {
        replace_appimage(
            &manifest.launcher,
            &manifest.next,
            &directory.join(PREVIOUS),
            &manifest.previous,
        )?;
        File::open(directory.parent().ok_or(RuntimeError::Unavailable)?)?.sync_all()?;
    }
    verified_file(&manifest.launcher, &manifest.previous)?;
    start_desktop(&manifest.launcher, directory, None).await
}

pub async fn apply_staged() -> Result<()> {
    let worker = std::env::current_exe()?;
    let directory = worker.parent().ok_or(RuntimeError::Unavailable)?;
    if uid() == 0 || worker.file_name().and_then(|part| part.to_str()) != Some(WORKER) {
        return Err(invalid_asset("Invalid AppImage update worker directory"));
    }
    check_update_directory(directory)?;
    let input = File::open(directory.join(MANIFEST))?;
    if input.metadata()?.len() > 64 * 1024 {
        return Err(invalid_asset("Invalid AppImage update manifest"));
    }
    let manifest: Manifest = serde_json::from_reader(input)
        .map_err(|_| invalid_asset("Invalid AppImage update manifest"))?;
    if validate_launcher(&manifest.launcher)? != manifest.launcher
        || directory.parent() != manifest.launcher.parent()
    {
        return Err(invalid_asset("The AppImage launcher changed"));
    }
    let root = crate::desktop_profile::default_root()?;
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(root.join("appimage-update.lock"))?;
    lock.try_lock().map_err(|_| {
        RuntimeError::Conflict("An AppImage update is already in progress".to_owned())
    })?;
    let parent = parent_handle(&manifest)?;
    securely_write(&directory.join(READY), b"ready")?;
    tokio::task::spawn_blocking(|| wait_for_parent(parent))
        .await
        .map_err(|_| RuntimeError::Unavailable)??;
    let mut replaced = false;
    let result: Result<()> = async {
        if !readiness_receipt(&directory.join(GO))? {
            return Err(invalid_asset(
                "The desktop did not confirm orderly shutdown",
            ));
        }
        let latest = fetch_latest().await?;
        if newer_release(&latest, env!("CARGO_PKG_VERSION")) != Some(manifest.next.version.as_str())
        {
            return Err(invalid_asset(
                "The selected AppImage update is no longer current",
            ));
        }
        let next = package(&latest, &manifest.next.version)?;
        let current = env!("CARGO_PKG_VERSION");
        let previous = package(&fetch_tagged(current).await?, current)?;
        if !same_package(&next, &manifest.next) || !same_package(&previous, &manifest.previous) {
            return Err(invalid_asset(
                "The official AppImage update artifact changed",
            ));
        }
        replace_and_start(&manifest, directory, &root, &mut replaced).await
    }
    .await;
    if let Err(error) = result {
        return match restore_previous(&manifest, directory, replaced).await {
            Ok(_) => Err(RuntimeError::Conflict(format!(
                "The AppImage update failed and the previous Desktop was restored: {error}"
            ))),
            Err(rollback) => Err(RuntimeError::Conflict(format!(
                "AppImage update failed: {error}. Rollback was not verified: {rollback}. Evidence: {}",
                directory.display()
            ))),
        };
    }
    for file in [MANIFEST, PREVIOUS, READY, GO, WORKER] {
        let _ = fs::remove_file(directory.join(file));
    }
    let _ = fs::remove_dir(directory);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires an isolated XDG profile, a packaged AppImage, and a graphical session"]
    async fn unlaunchable_update_restores_previous_appimage_and_profile() -> Result<()> {
        let program = std::env::var_os("LNWJUD_STAGED_PROFILE_TEST_DESKTOP")
            .map(PathBuf::from)
            .ok_or(RuntimeError::Unavailable)?;
        let fixture_home = std::env::var_os("LNWJUD_APPIMAGE_ROLLBACK_FIXTURE")
            .map(PathBuf::from)
            .ok_or(RuntimeError::Unavailable)?;
        let working = dunce::canonicalize(fixture_home)?;
        let profile_root = crate::desktop_profile::default_root()?;
        if profile_root != working.join("lnwjud-native") || profile_root.try_exists()? {
            return Err(invalid_asset(
                "AppImage rollback requires a fresh isolated profile",
            ));
        }
        let previous = crate::desktop_profile::initialize_isolated(&profile_root, None, None)?;
        let key = "appimage-rollback-fixture";
        {
            let store = crate::store::Store::open(&previous.data_path)?;
            crate::store::write_setting(&*store.connection()?, key, "original")?;
        }
        let installer = tempfile::tempdir_in(&working)?;
        let directory = create_update_directory(installer.path())?;
        check_update_directory(directory.path())?;
        let launcher = installer.path().join("lnwjud.AppImage");
        fs::copy(&program, &launcher)?;
        fs::copy(&launcher, directory.path().join(PREVIOUS))?;
        let receipt = |path: &Path, version: &str| -> Result<Package> {
            let mut target = File::open(path)?;
            let mut digest = Sha256::new();
            let mut buffer = [0; 64 * 1024];
            loop {
                let count = target.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                digest.update(&buffer[..count]);
            }
            Ok(Package {
                name: format!("lnwjud-{version}-fixture.AppImage"),
                version: version.to_owned(),
                size: target.metadata()?.len(),
                digest: hex::encode(digest.finalize()),
            })
        };
        let next = directory.path().join(NEXT);
        fs::write(&next, b"unlaunchable AppImage fixture")?;
        fs::set_permissions(&next, fs::Permissions::from_mode(0o700))?;
        let manifest = Manifest {
            previous: receipt(&launcher, env!("CARGO_PKG_VERSION"))?,
            next: receipt(&next, "6.0.1")?,
            launcher,
            parent_image: std::env::current_exe()?,
            parent_pid: std::process::id(),
        };
        let mut replaced = false;
        let result =
            replace_and_start(&manifest, directory.path(), &profile_root, &mut replaced).await;
        assert!(result.is_err(), "An unlaunchable replacement was accepted");
        assert!(
            replaced,
            "The test did not exercise recovery after replacing the AppImage"
        );
        drop(verified_file(&manifest.launcher, &manifest.next)?);

        let mut restored = restore_previous(&manifest, directory.path(), replaced).await?;
        stop_desktop(&mut restored)?;
        drop(verified_file(&manifest.launcher, &manifest.previous)?);
        let selected = crate::desktop_profile::initialize_isolated(&profile_root, None, None)?;
        assert_eq!(selected, previous);
        assert_eq!(
            crate::store::Store::open(&selected.data_path)?
                .setting(key)?
                .as_deref(),
            Some("original")
        );
        Ok(())
    }

    #[test]
    fn interrupted_or_incorrect_shutdown_receipts_do_not_authorize_installation() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let receipt = directory.path().join(GO);
        assert!(!readiness_receipt(&receipt)?);
        securely_write(&receipt, b"queued")?;
        assert!(readiness_receipt(&receipt).is_err());
        assert!(securely_write(&receipt, b"ready").is_err());
        fs::remove_file(&receipt)?;
        securely_write(&receipt, b"ready")?;
        assert!(readiness_receipt(&receipt)?);
        let linked = directory.path().join("receipt-link");
        std::os::unix::fs::symlink(&receipt, &linked)?;
        assert!(readiness_receipt(&linked).is_err());
        Ok(())
    }

    #[test]
    fn appimage_replacement_preserves_the_launcher_until_both_packages_verify() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let launcher = directory.path().join("lnwjud.AppImage");
        let staged = directory.path().join(NEXT);
        let backup = directory.path().join(PREVIOUS);
        let write_image = |path: &Path, bytes: &[u8]| -> Result<()> {
            fs::write(path, bytes)?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
            Ok(())
        };
        let receipt = |version: &str, bytes: &[u8]| Package {
            name: format!("lnwjud-{version}-x64.AppImage"),
            version: version.to_owned(),
            size: bytes.len() as u64,
            digest: hex::encode(Sha256::digest(bytes)),
        };
        let old = b"previous release";
        let new = b"next release";
        let previous = receipt("6.0.0", old);
        let next = receipt("6.0.1", new);
        write_image(&launcher, old)?;
        write_image(&backup, old)?;
        write_image(&staged, b"bad artifact")?;
        assert!(replace_appimage(&launcher, &previous, &staged, &next).is_err());
        assert_eq!(fs::read(&launcher)?, old);
        fs::remove_file(&staged)?;
        std::os::unix::fs::symlink(&backup, &staged)?;
        assert!(replace_appimage(&launcher, &previous, &staged, &previous).is_err());
        fs::remove_file(&staged)?;
        write_image(&staged, new)?;
        replace_appimage(&launcher, &previous, &staged, &next)?;
        assert_eq!(fs::read(&launcher)?, new);
        assert!(replace_appimage(&launcher, &previous, &backup, &previous).is_err());
        assert_eq!(fs::read(&launcher)?, new);
        replace_appimage(&launcher, &next, &backup, &previous)?;
        assert_eq!(fs::read(&launcher)?, old);
        Ok(())
    }

    #[test]
    fn appimage_mode_allows_private_user_group_write_and_rejects_shared_or_world_write() {
        assert!(mode_allowed_for_owner(0o100755, false, false));
        assert!(mode_allowed_for_owner(0o100775, false, true));
        assert!(mode_allowed_for_owner(0o040775, true, true));
        assert!(!mode_allowed_for_owner(0o100775, false, false));
        assert!(!mode_allowed_for_owner(0o040775, true, false));
        assert!(!mode_allowed_for_owner(0o100777, false, true));
        assert!(!mode_allowed_for_owner(0o104755, false, true));
        assert!(!mode_allowed_for_owner(0o102755, false, true));
        assert!(!mode_allowed_for_owner(0o100644, false, true));
    }
}
