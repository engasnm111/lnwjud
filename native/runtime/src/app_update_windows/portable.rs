use super::*;
use tempfile::TempPath;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PortableUpdate {
    package: Package,
    rollback: Package,
    launcher: PathBuf,
    previous: PathBuf,
    parent: u32,
}

fn portable_for(release: &Release, version: &str) -> Result<Package> {
    published_asset(
        release,
        version,
        &format!("lnwjud-Portable-{version}.exe"),
        MAX_SETUP,
    )
}

fn origin(launcher: &Path, desktop: &Path) -> Result<(PathBuf, PathBuf)> {
    if !launcher.is_absolute()
        || !crate::profiles::is_regular(&fs::symlink_metadata(launcher)?)
        || !launcher
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Err(denied("A regular portable launcher is required"));
    }
    let launcher = dunce::canonicalize(launcher)?;
    let root = launcher
        .parent()
        .ok_or(RuntimeError::Unavailable)?
        .join("lnwjud-portable");
    let root = dunce::canonicalize(root)?;
    if installation_root(desktop)? != root || !crate::windows_deploy::portable_layout(&root)? {
        return Err(denied(
            "The Desktop does not belong to that portable launcher",
        ));
    }
    Ok((launcher, root))
}

pub fn supports_portable(launcher: &Path, root: &Path) -> bool {
    require_unelevated_desktop().is_ok()
        && std::env::current_exe().is_ok_and(|image| {
            origin(launcher, &image).is_ok_and(|(_, verified)| {
                dunce::canonicalize(root).ok().as_ref() == Some(&verified)
            })
        })
}

fn active_image(root: &Path, package: &Package, provenance: &serde_json::Value) -> Result<PathBuf> {
    let path = root.join("lnwjud-mcp-stdio.cmd");
    if !crate::profiles::is_regular(&fs::symlink_metadata(&path)?) {
        return Err(denied(
            "The portable STDIO launcher is not an ordinary file",
        ));
    }
    let mut launcher = Vec::new();
    File::open(path)?.take(16_385).read_to_end(&mut launcher)?;
    if launcher.len() > 16_384 {
        return Err(denied("The portable STDIO launcher exceeds its size limit"));
    }
    let mut active = None;
    for slot in fs::read_dir(root.join("native/releases"))? {
        let slot = slot?;
        let name = slot.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with(&format!("{}-", package.version))
            || crate::windows_deploy::portable_stdio_launcher(name).as_bytes() != launcher
        {
            continue;
        }
        let identity = crate::windows_deploy::verify_update_slot(&slot.path(), &package.version)?;
        verify_rollback_provenance(provenance, package, &identity)?;
        if active
            .replace(slot.path().join("desktop/lnwjud.exe"))
            .is_some()
        {
            return Err(denied("The portable release is ambiguous"));
        }
    }
    active.ok_or_else(|| denied("The active portable release could not be verified"))
}

pub async fn stage_portable(
    launcher: &Path,
    version: &str,
    on_progress: impl Fn(u8),
) -> Result<StagedUpdate> {
    require_unelevated_desktop()?;
    let previous = dunce::canonicalize(std::env::current_exe()?)?;
    let (launcher, root) = origin(launcher, &previous)?;
    // Check that the launcher folder is writable before asking the user to quit.
    tempfile::NamedTempFile::new_in(launcher.parent().ok_or(RuntimeError::Unavailable)?)?
        .close()?;
    let release = fetch_latest().await?;
    if newer_release(&release, env!("CARGO_PKG_VERSION")) != Some(version) {
        return Err(denied("The selected portable update is no longer current"));
    }
    let package = portable_for(&release, version)?;
    let prior = fetch_tagged(env!("CARGO_PKG_VERSION")).await?;
    let rollback = portable_for(&prior, env!("CARGO_PKG_VERSION"))?;
    let directory = tempfile::Builder::new()
        .prefix("lnwjud-portable-update-")
        .tempdir()?;
    let provenance = release_provenance(
        &prior,
        &rollback.version,
        &directory.path().join("predecessor.json"),
    )
    .await?;
    if active_image(&root, &rollback, &provenance)? != previous {
        return Err(denied(
            "Start the currently selected portable version before updating",
        ));
    }
    let mut installed = verified_package(&launcher, &rollback)?;
    let mut backup = File::create_new(directory.path().join(ROLLBACK))?;
    io::copy(&mut installed, &mut backup)?;
    backup.sync_all()?;
    download(&package, &directory.path().join(PACKAGE), on_progress).await?;
    fs::copy(&previous, directory.path().join("lnwjud-update-worker.exe"))?;
    let manifest = PortableUpdate {
        package,
        rollback,
        launcher,
        previous,
        parent: std::process::id(),
    };
    let mut handoff = File::create_new(directory.path().join(MANIFEST))?;
    serde_json::to_writer(&mut handoff, &manifest).map_err(|_| RuntimeError::Unavailable)?;
    handoff.sync_all()?;
    Ok(StagedUpdate {
        directory,
        worker_argument: "--apply-staged-portable-update",
    })
}

fn copy_for_extraction(package: &Package, source: &Path, folder: &Path) -> Result<TempPath> {
    let mut source = verified_package(source, package)?;
    let mut target = tempfile::Builder::new()
        .prefix("lnwjud-portable-stage-")
        .suffix(".exe")
        .tempfile_in(folder)?;
    io::copy(&mut source, target.as_file_mut())?;
    target.as_file().sync_all()?;
    Ok(target.into_temp_path())
}

fn extract(file: &Path, package: &Package) -> Result<()> {
    let _lock = verified_package(file, package)?;
    let status = Command::new(file)
        .arg("/extract-only")
        .creation_flags(CREATE_NO_WINDOW)
        .status()?;
    if !status.success() {
        return Err(RuntimeError::Conflict(format!(
            "Portable extraction failed: {status}"
        )));
    }
    Ok(())
}

pub async fn apply_staged_portable() -> Result<()> {
    require_unelevated_desktop()?;
    let worker = dunce::canonicalize(std::env::current_exe()?)?;
    if worker.file_name().and_then(|value| value.to_str()) != Some("lnwjud-update-worker.exe") {
        return Err(denied("Invalid portable worker location"));
    }
    let directory = worker.parent().ok_or(RuntimeError::Unavailable)?;
    let input = File::open(directory.join(MANIFEST))?;
    if input.metadata()?.len() > 64 * 1024 {
        return Err(denied("Invalid portable update handoff"));
    }
    let manifest: PortableUpdate =
        serde_json::from_reader(input).map_err(|_| denied("Invalid portable update handoff"))?;
    let (launcher, root) = origin(&manifest.launcher, &manifest.previous)?;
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
        return Err(denied("The portable worker parent changed"));
    }
    File::create_new(directory.join(READY))?.sync_all()?;
    if unsafe { WaitForSingleObject(parent.as_raw_handle(), 90_000) } != WAIT_OBJECT_0 {
        return Err(denied("The portable Desktop did not finish shutting down"));
    }
    let mut exit = 1;
    if unsafe { GetExitCodeProcess(parent.as_raw_handle(), &mut exit) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let folder = launcher.parent().ok_or(RuntimeError::Unavailable)?;
    let mut rollback_image = None;
    let mut rollback_evidence = None;
    let mut activated = false;
    let mut replaced = false;
    let result = async {
        if exit != 0 || !renderer_ready(&directory.join(GO))? {
            return Err(denied("The portable Desktop did not shut down cleanly"));
        }
        let latest = fetch_latest().await?;
        if newer_release(&latest, env!("CARGO_PKG_VERSION"))
            != Some(manifest.package.version.as_str())
        {
            return Err(denied("The selected portable update is no longer current"));
        }
        let package = portable_for(&latest, &manifest.package.version)?;
        let prior = fetch_tagged(env!("CARGO_PKG_VERSION")).await?;
        let rollback = portable_for(&prior, env!("CARGO_PKG_VERSION"))?;
        if !same_package(&package, &manifest.package)
            || !same_package(&rollback, &manifest.rollback)
        {
            return Err(denied("The portable update artifacts changed"));
        }
        let previous_evidence = release_provenance(
            &prior,
            &rollback.version,
            &directory.join("worker-predecessor.json"),
        )
        .await?;
        let target_evidence =
            release_provenance(&latest, &package.version, &directory.join("candidate.json"))
                .await?;
        if active_image(&root, &rollback, &previous_evidence)? != manifest.previous {
            return Err(denied("The installed portable release changed"));
        }
        rollback_evidence = Some(previous_evidence);
        let previous_launcher = verified_package(&launcher, &rollback)?;
        rollback_image = Some(copy_for_extraction(
            &rollback,
            &directory.join(ROLLBACK),
            folder,
        )?);
        let update = copy_for_extraction(&package, &directory.join(PACKAGE), folder)?;
        // The previous Desktop stops the runtime before it hands off, and that
        // runtime holds `profile-host.lock` for its bounded drain. Waiting for
        // the installation to go idle and letting `prepare` retry the lock keeps
        // a normal clean shutdown from failing the whole portable update.
        wait_for_installation_idle(&root).await?;
        let profiles = root.join("profiles");
        let profile = tokio::task::spawn_blocking(move || AppUpdateProfile::prepare(&profiles))
            .await
            .map_err(|_| RuntimeError::Unavailable)??;
        activated = true;
        extract(&update, &package)?;
        let candidate = active_image(&root, &package, &target_evidence)?;
        let mut child = restart_desktop_with_origin(
            &candidate,
            &root,
            directory,
            Some(profile.candidate_path()),
            Some(&launcher),
        )
        .await?;
        match active_image(&root, &package, &target_evidence) {
            Ok(active) if active == candidate => {}
            _ => {
                stop_update_preview(&mut child)?;
                return Err(denied("The portable selection changed before activation"));
            }
        }
        drop(previous_launcher);
        if let Err(error) = update.persist(&launcher) {
            stop_update_preview(&mut child)?;
            return Err(error.error.into());
        }
        replaced = true;
        if let Err(error) = profile.promote() {
            stop_update_preview(&mut child)?;
            return Err(error);
        }
        Ok(())
    }
    .await;

    if let Err(error) = result {
        let recovery: Result<()> = async {
            if activated {
                let old = rollback_image
                    .take()
                    .ok_or_else(|| denied("The verified portable recovery image is unavailable"))?;
                wait_for_installation_idle(&root).await?;
                if replaced {
                    drop(verified_package(&launcher, &manifest.package)?);
                } else {
                    drop(verified_package(&launcher, &manifest.rollback)?);
                }
                extract(&old, &manifest.rollback)?;
                let proven = rollback_evidence.as_ref().ok_or_else(|| {
                    denied("The previous portable activation evidence is missing")
                })?;
                if active_image(&root, &manifest.rollback, proven)? != manifest.previous {
                    return Err(denied(
                        "The portable rollback did not restore the previous launcher",
                    ));
                }
                if replaced {
                    old.persist(&launcher).map_err(|error| error.error)?;
                }
            }
            restart_desktop_with_origin(
                &manifest.previous,
                &root,
                directory,
                None,
                Some(&launcher),
            )
            .await?;
            Ok(())
        }
        .await;
        return match recovery {
            Ok(()) => Err(RuntimeError::Conflict(format!(
                "The portable update failed and the previous version was restored: {error}"
            ))),
            Err(rollback) => Err(RuntimeError::Conflict(format!(
                "Portable update failed: {error}. Rollback was not verified: {rollback}. Evidence: {}",
                directory.display()
            ))),
        };
    }
    for name in [
        PACKAGE,
        ROLLBACK,
        MANIFEST,
        READY,
        GO,
        "predecessor.json",
        "worker-predecessor.json",
        "candidate.json",
    ] {
        let _ = fs::remove_file(directory.join(name));
    }
    Ok(())
}
