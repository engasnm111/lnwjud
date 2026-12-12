use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    process::Command,
};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{McpHost, Result, RuntimeError, provider_error};

#[cfg(target_os = "linux")]
const NAME: &str = "lnwjud-linux-host";
#[cfg(target_os = "macos")]
const NAME: &str = "lnwjud-macos-host";

pub(super) struct Provider {
    #[cfg(target_os = "linux")]
    executable: File,
    #[cfg(target_os = "macos")]
    path: std::path::PathBuf,
}

fn trusted(metadata: &Metadata, owner: u32, executable: bool) -> Result<()> {
    if metadata.uid() != owner
        || metadata.mode() & 0o6022 != 0
        || (executable && metadata.mode() & 0o100 == 0)
    {
        return Err(RuntimeError::Denied(
            "Untrusted desktop provider installation".into(),
        ));
    }
    Ok(())
}

fn installed_file(path: &Path, owner: u32, executable: bool) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > if executable { 128 * 1024 * 1024 } else { 65 } {
        return Err(RuntimeError::Unavailable);
    }
    trusted(&metadata, owner, executable)?;
    Ok(file)
}

pub(super) fn available() -> bool {
    Provider::locate().is_ok()
}

impl Provider {
    pub(super) fn locate() -> Result<Self> {
        Self::from_runtime(&std::env::current_exe()?).map_err(|error| match error {
            RuntimeError::Io(_) => provider_error("EXECUTABLE_NOT_FOUND"),
            other => other,
        })
    }

    fn from_runtime(runtime: &Path) -> Result<Self> {
        let directory = runtime.parent().ok_or(RuntimeError::Unavailable)?;
        let metadata = fs::symlink_metadata(runtime)?;
        let owner = metadata.uid();
        // SAFETY: geteuid has no preconditions.
        if !metadata.is_file() || (owner != 0 && owner != unsafe { libc::geteuid() }) {
            return Err(RuntimeError::Unavailable);
        }
        trusted(&metadata, owner, true)?;
        trusted(&fs::symlink_metadata(directory)?, owner, true)?;
        #[cfg(target_os = "macos")]
        let resources = {
            let bundle = directory.parent().ok_or(RuntimeError::Unavailable)?;
            let resources = bundle.join("Resources");
            trusted(&fs::symlink_metadata(bundle)?, owner, true)?;
            trusted(&fs::symlink_metadata(&resources)?, owner, true)?;
            resources
        };
        #[cfg(target_os = "linux")]
        let resources = directory;
        let mut expected = String::new();
        installed_file(&resources.join(format!("{NAME}.sha256")), owner, false)?
            .take(66)
            .read_to_string(&mut expected)?;
        let path = directory.join(NAME);
        let mut executable = installed_file(&path, owner, true)?;
        let mut digest = Sha256::new();
        let mut chunk = [0; 32 * 1024];
        loop {
            let count = executable.read(&mut chunk)?;
            if count == 0 {
                break;
            }
            digest.update(&chunk[..count]);
        }
        if expected != format!("{}\n", hex::encode(digest.finalize())) {
            return Err(RuntimeError::Denied(
                "Desktop provider integrity check failed".into(),
            ));
        }
        Ok(Self {
            #[cfg(target_os = "linux")]
            executable,
            #[cfg(target_os = "macos")]
            path,
        })
    }

    pub(super) fn command(&self) -> Result<Command> {
        #[cfg(target_os = "linux")]
        let mut command = {
            use std::os::fd::AsRawFd;
            // Execute the exact verified inode, even if the package is replaced.
            Command::new(format!("/proc/self/fd/{}", self.executable.as_raw_fd()))
        };
        #[cfg(target_os = "macos")]
        let mut command = Command::new(&self.path);
        command
            .current_dir("/")
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
        for name in [
            "HOME",
            "LANG",
            "LC_ALL",
            "DISPLAY",
            "XAUTHORITY",
            "WAYLAND_DISPLAY",
            "XDG_SESSION_TYPE",
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
            "AT_SPI_BUS_ADDRESS",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        Ok(command)
    }
}

pub(super) fn prepare(host: &McpHost, name: &str, input: &mut Value) -> Result<()> {
    if input.get("expected_window_id").is_some() {
        // A separate get_active query is not an in-provider focus guard.
        return Err(provider_error("UNSUPPORTED_PLATFORM"));
    }
    if name == "vision" && input["action"] == "ocr" && input.get("language").is_some() {
        // macOS Vision selects languages itself. Never acknowledge a language
        // selection the native provider cannot enforce.
        return Err(provider_error("UNSUPPORTED_PLATFORM"));
    }
    input["metadata"] = json!({"lnwjud.taskOwner.v1": {
        "clientId": host.actor,
        "sessionId": host.session_id(),
        "workspaceId": host.files.workspace().id,
    }});
    Ok(())
}

pub(super) fn encode(frame: Vec<u8>) -> Result<Vec<u8>> {
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::os::unix::process::CommandExt;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    #[test]
    fn provider_must_match_the_installed_digest_permissions_and_file_kind() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let directory = fixture.path();
        #[cfg(target_os = "linux")]
        let (bin, resources) = (directory.to_owned(), directory.to_owned());
        #[cfg(target_os = "macos")]
        let (bin, resources) = {
            let bin = directory.join("MacOS");
            let resources = directory.join("Resources");
            fs::create_dir(&bin)?;
            fs::create_dir(&resources)?;
            (bin, resources)
        };
        let runtime = bin.join("lnwjud-runtime");
        let helper = bin.join(NAME);
        let manifest = resources.join(format!("{NAME}.sha256"));
        fs::write(&runtime, "runtime")?;
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;
        // A concurrent fork can inherit the test runner's writable descriptor
        // until exec and make Linux refuse this executable with ETXTBSY.
        assert!(
            Command::new("/bin/cp")
                .arg("/bin/cat")
                .arg(&helper)
                .status()?
                .success()
        );
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700))?;
        let sha = hex::encode(Sha256::digest(fs::read(&helper)?));
        fs::write(&manifest, format!("{sha}\n"))?;
        fs::set_permissions(&manifest, fs::Permissions::from_mode(0o600))?;
        let provider = Provider::from_runtime(&runtime)?;
        let request = b"{\"id\":\"fixture\"}\n";
        // Some distributions install cat as a multicall binary.
        let echo = || {
            super::super::exchange(
                provider.command()?.arg0("cat"),
                request.to_vec(),
                &AtomicBool::new(false),
                Duration::from_secs(5),
            )
        };
        assert_eq!(echo()?, request);
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o775))?;
        assert!(Provider::from_runtime(&runtime).is_err());
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700))?;
        let replacement = bin.join("replacement");
        fs::write(&replacement, "tampered")?;
        fs::set_permissions(&replacement, fs::Permissions::from_mode(0o700))?;
        fs::rename(&replacement, &helper)?;
        assert!(matches!(
            Provider::from_runtime(&runtime),
            Err(RuntimeError::Denied(message)) if message == "Desktop provider integrity check failed"
        ));
        #[cfg(target_os = "linux")]
        {
            assert_ne!(
                provider.executable.metadata()?.ino(),
                fs::metadata(&helper)?.ino()
            );
            assert_eq!(echo()?, request);
        }
        fs::remove_file(&helper)?;
        symlink("/bin/cat", &helper)?;
        assert!(Provider::from_runtime(&runtime).is_err());
        Ok(())
    }
}
