use std::{
    fs::{self, File},
    io,
    path::Path,
};

use crate::{
    Result, RuntimeError,
    windows_process_authority::{
        Authority, BundledServicePin, bundled_service_pin, pin_directories, program_files,
    },
};

use super::{checked_subdirectory, invalid_payload, require_idle, verify};

const EXECUTABLE: &str = "lnwjud-containment.exe";
const PIN: &str = "lnwjud-containment-pin.node";
const MANIFEST: &str = "manifest.json";

fn files(pin: BundledServicePin) -> [(&'static str, &'static str); 3] {
    [
        (EXECUTABLE, pin.sha256),
        (PIN, pin.pin_sha256),
        (MANIFEST, pin.manifest_sha256),
    ]
}

pub fn verify_service_payload(source: &Path) -> Result<()> {
    let pin = bundled_service_pin().ok_or_else(invalid_payload)?;
    let _directories = pin_directories(source)?;
    if fs::symlink_metadata(source.join(EXECUTABLE))?.len() != pin.size_bytes {
        return Err(invalid_payload());
    }
    for (name, sha) in files(pin) {
        verify(&source.join(name), sha, io::sink())?;
    }
    Ok(())
}

pub fn configure_service(root: &Path, source: Option<&Path>) -> Result<()> {
    let pin = bundled_service_pin().ok_or_else(invalid_payload)?;
    let root = dunce::canonicalize(root)?;
    let programs = program_files()?;
    if root == programs || !root.starts_with(&programs) {
        return Err(RuntimeError::Denied(
            "Managed Windows service installation requires a protected Program Files directory"
                .to_owned(),
        ));
    }
    require_idle(&root)?;
    let _root = pin_directories(&root)?;
    let resources = checked_subdirectory(&root, "resources")?;
    let _resources = pin_directories(&resources)?;
    let base = resources.join(format!("native-containment-v6-{}", &pin.sha256[..12]));
    let mut target = base.clone();
    if let Some(source) = source {
        let source = dunce::canonicalize(source)?;
        verify_service_payload(&source)?;
        if target.try_exists()? && verify_service_payload(&target).is_err() {
            if verify(&target.join(EXECUTABLE), pin.sha256, io::sink()).is_ok() {
                // The running image is the pinned helper; refresh stale package metadata
                // so an interrupted earlier setup can be retried without a service upgrade.
                for (name, sha) in [(PIN, pin.pin_sha256), (MANIFEST, pin.manifest_sha256)] {
                    if verify(&target.join(name), sha, io::sink()).is_err() {
                        let bytes = fs::read(source.join(name))?;
                        super::replace_small_file(&target, &target.join(name), &bytes)?;
                    }
                }
            } else {
                target = resources.join(format!(
                    "native-containment-v6-{}-{}",
                    &pin.sha256[..12],
                    &pin.manifest_sha256[..12]
                ));
            }
        }
        if !target.try_exists()? {
            let temporary = tempfile::Builder::new()
                .prefix(".lnwjud-containment-")
                .tempdir_in(&resources)?;
            for (name, sha) in files(pin) {
                let output = File::create_new(temporary.path().join(name))?;
                verify(&source.join(name), sha, &output)?;
                output.sync_all()?;
            }
            fs::rename(temporary.path(), &target)?;
        }
    }
    verify_service_payload(&target)?;
    Authority::configure_bundled(&target.join(EXECUTABLE), source.is_some())
}
