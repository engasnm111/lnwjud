//! Refuse to start over a legacy or externally managed tunnel process.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
};

use serde::Deserialize;

use crate::{Result, RuntimeError, dependencies::Provider};

pub(crate) struct TunnelOwnership {
    provider: Provider,
    legacy: Option<PathBuf>,
    _lock: File,
}

impl TunnelOwnership {
    pub fn acquire(provider: Provider, legacy: Option<PathBuf>) -> Result<Self> {
        let home = directories::BaseDirs::new().ok_or(RuntimeError::Unavailable)?;
        let directory = home
            .data_local_dir()
            .join("lnwjud-native")
            .join("tunnel-owners");
        fs::create_dir_all(&directory)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .read(true)
            .open(directory.join(format!("{}.lock", provider.folder())))?;
        lock.try_lock().map_err(|_| occupied())?;
        Ok(Self {
            provider,
            legacy,
            _lock: lock,
        })
    }

    pub async fn confirm_available(&self, executable: &Path) -> Result<()> {
        if self.provider == Provider::TunnelClient
            && let Some(path) = &self.legacy
            && live_legacy_lock(path)?
        {
            return Err(occupied());
        }
        let candidate = executable
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let matches = |name: &str| {
            let name = name.strip_suffix(".exe").unwrap_or(name);
            let candidate = candidate.strip_suffix(".exe").unwrap_or(&candidate);
            name.eq_ignore_ascii_case(candidate)
                || name == self.provider.folder()
                || name
                    .strip_prefix(self.provider.folder())
                    .is_some_and(|suffix| {
                        suffix.starts_with("-windows-")
                            || suffix.starts_with("-linux-")
                            || suffix.starts_with("-darwin-")
                    })
        };
        if running_vendor_image(matches).await? {
            return Err(occupied());
        }
        Ok(())
    }
}

fn occupied() -> RuntimeError {
    RuntimeError::Conflict("Another process is already running this tunnel provider or its ownership could not be confirmed".to_owned())
}

#[derive(Deserialize)]
struct LegacyOwner {
    pid: u32,
}

fn live_legacy_lock(directory: &Path) -> Result<bool> {
    let path = directory.join("lnwjud.tunnel.lock");
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    const LIMIT: u64 = 4096;
    if !crate::profiles::is_regular(&metadata) || metadata.len() > LIMIT {
        return Err(occupied());
    }
    let mut record = Vec::new();
    File::open(path)?.take(LIMIT + 1).read_to_end(&mut record)?;
    let owner: LegacyOwner = serde_json::from_slice(&record).map_err(|_| occupied())?;
    if record.len() as u64 > LIMIT || owner.pid == 0 || owner.pid > i32::MAX as u32 {
        return Err(occupied());
    }
    Ok(pid_live(owner.pid))
}

#[cfg(windows)]
fn pid_live(pid: u32) -> bool {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::{ERROR_INVALID_PARAMETER, WAIT_OBJECT_0},
        System::Threading::{OpenProcess, WaitForSingleObject},
    };
    const SYNCHRONIZE: u32 = 0x0010_0000;
    // The handle pins one process identity even if the PID is recycled later.
    let raw = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
    if raw.is_null() {
        return io::Error::last_os_error().raw_os_error() != Some(ERROR_INVALID_PARAMETER as i32);
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    (unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) }) != WAIT_OBJECT_0
}

#[cfg(unix)]
fn pid_live(pid: u32) -> bool {
    // Signal zero checks existence without delivering a signal to the process.
    let found = unsafe { libc::kill(pid as libc::pid_t, 0) };
    found == 0 || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(windows)]
async fn running_vendor_image(matches: impl Fn(&str) -> bool) -> Result<bool> {
    Ok(!crate::windows_processes::observed_images(matches)?.is_empty())
}

#[cfg(unix)]
async fn running_vendor_image(matches: impl Fn(&str) -> bool) -> Result<bool> {
    let binary = if cfg!(target_os = "macos") {
        "/bin/ps"
    } else {
        "/usr/bin/ps"
    };
    let report = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        tokio::process::Command::new(binary)
            .args(["-A", "-o", "comm="])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| occupied())??;
    if !report.status.success() || report.stdout.len() > 4 * 1024 * 1024 {
        return Err(occupied());
    }
    let report = String::from_utf8_lossy(&report.stdout);
    Ok(report.lines().any(|line| {
        let name = Path::new(line.trim())
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        matches(name)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_legacy_records_without_removing_them() -> Result<()> {
        let directory = tempfile::tempdir()?;
        assert!(!live_legacy_lock(directory.path())?);
        let path = directory.path().join("lnwjud.tunnel.lock");
        fs::write(&path, format!("{{\"pid\":{}}}", std::process::id()))?;
        assert!(live_legacy_lock(directory.path())?);
        fs::write(&path, b"incomplete")?;
        assert!(matches!(
            live_legacy_lock(directory.path()),
            Err(RuntimeError::Conflict(_))
        ));
        assert_eq!(fs::read(path)?, b"incomplete");
        Ok(())
    }
}
