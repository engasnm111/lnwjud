use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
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
    verify_pinned_payload(source, bundled_service_pin().ok_or_else(invalid_payload)?)
}

fn verify_pinned_payload(source: &Path, pin: BundledServicePin) -> Result<()> {
    let _directories = pin_directories(source)?;
    if fs::symlink_metadata(source.join(EXECUTABLE))?.len() != pin.size_bytes {
        return Err(invalid_payload());
    }
    for (name, sha) in files(pin) {
        verify(&source.join(name), sha, io::sink())?;
    }
    Ok(())
}

fn service_slots(resources: &Path, pin: BundledServicePin) -> [PathBuf; 2] {
    let base = format!("native-containment-v6-{}", &pin.sha256[..12]);
    [
        resources.join(&base),
        resources.join(format!("{base}-{}", &pin.manifest_sha256[..12])),
    ]
}

// Installation may have avoided a damaged base slot. Never run a candidate
// until all three pins match. The helper still checks its exact SCM image and
// the live attempt ledger before removing anything.
fn verified_removal_slot(resources: &Path, pin: BundledServicePin) -> Result<PathBuf> {
    service_slots(resources, pin)
        .into_iter()
        .find(|slot| verify_pinned_payload(slot, pin).is_ok())
        .ok_or_else(invalid_payload)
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
    let [mut target, repair] = service_slots(&resources, pin);
    if let Some(source) = source {
        let source = dunce::canonicalize(source)?;
        verify_service_payload(&source)?;
        if target.try_exists()? && verify_service_payload(&target).is_err() {
            let directories = pin_directories(&target);
            if directories.is_ok()
                && verify(&target.join(EXECUTABLE), pin.sha256, io::sink()).is_ok()
            {
                // The running image is the pinned helper; refresh stale package metadata
                // so an interrupted earlier setup can be retried without a service upgrade.
                for (name, sha) in [(PIN, pin.pin_sha256), (MANIFEST, pin.manifest_sha256)] {
                    if verify(&target.join(name), sha, io::sink()).is_err() {
                        let bytes = fs::read(source.join(name))?;
                        super::replace_small_file(&target, &target.join(name), &bytes)?;
                    }
                }
            } else {
                target = repair;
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
        verify_pinned_payload(&target, pin)?;
    } else {
        target = verified_removal_slot(&resources, pin)?;
    }
    Authority::configure_bundled(&target.join(EXECUTABLE), source.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removal_rechecks_the_exact_repair_slot_and_all_three_pins() -> Result<()> {
        const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let pin = BundledServicePin {
            sha256: ABC,
            size_bytes: 3,
            pin_sha256: ABC,
            manifest_sha256: ABC,
        };
        let temp = tempfile::tempdir()?;
        let root = dunce::canonicalize(temp.path())?;
        let [base, repair] = service_slots(&root, pin);
        fs::create_dir(&base)?;
        fs::write(base.join(EXECUTABLE), b"bad")?;
        let unrelated = root.join("native-containment-v6-ba7816bf8f01-000000000000");
        for folder in [&repair, &unrelated] {
            fs::create_dir(folder)?;
            for (name, _) in files(pin) {
                fs::write(folder.join(name), b"abc")?;
            }
        }
        assert_eq!(verified_removal_slot(&root, pin)?, repair);
        for (name, _) in files(pin) {
            fs::write(repair.join(name), b"bad")?;
            assert!(verified_removal_slot(&root, pin).is_err());
            fs::write(repair.join(name), b"abc")?;
        }
        assert_eq!(fs::read(base.join(EXECUTABLE))?, b"bad");
        Ok(())
    }
}
