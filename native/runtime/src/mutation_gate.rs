//! Operation-scoped filesystem locks; no persistent session ownership.
use crate::{Result, RuntimeError};
use sha2::{Digest, Sha256};

/// Live admission across native profile owners and separate Engineering CLI
/// processes. Lock files are stable and never unlinked by admission. This is
/// not durable termination evidence after a process or host crash.
pub(crate) struct MutationGate {
    directory: std::path::PathBuf,
}

pub(crate) struct MutationPermit {
    _lock: std::fs::File,
    _profile: std::fs::File,
}

#[cfg(unix)]
impl Drop for MutationPermit {
    fn drop(&mut self) {
        // A child created concurrently with this operation can briefly keep
        // the lock's open file description alive between fork and exec.
        // Release ownership now so that descriptor cannot prolong admission.
        let _ = self._lock.unlock();
        let _ = self._profile.unlock();
    }
}

impl MutationGate {
    pub(crate) fn new(profile: &std::path::Path) -> Self {
        Self {
            directory: profile.join("workspace-mutation-locks"),
        }
    }

    fn open_lock(&self, name: &str) -> Result<std::fs::File> {
        use std::fs::{self, OpenOptions};
        fs::create_dir_all(&self.directory)?;
        if dunce::canonicalize(&self.directory)? != self.directory {
            return Err(conflict("Workspace mutation lock directory is linked"));
        }
        #[cfg(windows)]
        let _directories = crate::windows_process_authority::pin_directories(&self.directory)?;
        let path = self.directory.join(name);
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW).mode(0o600);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
            };
            options
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
        }
        let lock = options.open(&path)?;
        if !crate::profiles::is_regular(&lock.metadata()?) {
            return Err(conflict("Workspace mutation lock is not a regular file"));
        }
        Ok(lock)
    }

    pub(crate) fn block_for_update(&self) -> Result<std::fs::File> {
        let lock = self.open_lock("profile-update.lock")?;
        match lock.try_lock() {
            Ok(()) => Ok(lock),
            Err(std::fs::TryLockError::WouldBlock) => Err(conflict(
                "Another native workspace mutation prevents safe updating",
            )),
            Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
        }
    }

    fn try_profile_shared(&self) -> Result<Option<std::fs::File>> {
        use std::fs::TryLockError;
        let profile = self.open_lock("profile-update.lock")?;
        match profile.try_lock_shared() {
            Ok(()) => Ok(Some(profile)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    pub(crate) fn try_enter(&self, workspace: &str) -> Result<Option<MutationPermit>> {
        use std::fs::TryLockError;
        let Some(profile) = self.try_profile_shared()? else {
            return Ok(None);
        };
        let lock = self.open_lock(&format!("{}.lock", hash(workspace)))?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(MutationPermit {
                _lock: lock,
                _profile: profile,
            })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    pub(crate) fn enter(&self, workspace: &str) -> Result<MutationPermit> {
        self.try_enter(workspace)?
            .ok_or_else(|| conflict("Another workspace mutation is in progress"))
    }
}

fn conflict(message: &str) -> RuntimeError {
    RuntimeError::Conflict(message.to_owned())
}

fn hash(workspace: &str) -> String {
    hex::encode(Sha256::digest(workspace.as_bytes()))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::store::Store;

    #[cfg(unix)]
    #[test]
    fn ending_a_mutation_releases_locks_even_during_a_concurrent_fork() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let gate = &store.mutation_gate;
        let owner = gate.enter("workspace")?;
        assert!(gate.try_enter("workspace")?.is_none());
        assert!(gate.block_for_update().is_err());

        // Duplicates model the open file descriptions copied by a Unix fork.
        let inherited_workspace = owner._lock.try_clone()?;
        let inherited_profile = owner._profile.try_clone()?;
        drop(owner);
        assert!(gate.try_enter("workspace")?.is_some());
        assert!(gate.block_for_update().is_ok());
        drop((inherited_workspace, inherited_profile));
        Ok(())
    }
}
