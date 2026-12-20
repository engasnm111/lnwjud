use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::windows::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::Command,
    ptr,
    sync::OnceLock,
};

use serde_json::Value;
use sha2::{Digest, Sha256};
use windows_sys::Win32::{
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    },
    System::Com::CoTaskMemFree,
    UI::{
        Shell::{FOLDERID_System, SHGetKnownFolderPath},
        WindowsAndMessaging::GetForegroundWindow,
    },
};

use super::{McpHost, Result, RuntimeError, provider_error};

const BRIDGE: &[u8] =
    include_bytes!("../../../../../packages/capabilities/src/windows-capability-bridge.ps1");
const DISPATCH: &str = include_str!("windows.ps1");
const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";

static ASSEMBLED_SCRIPT: OnceLock<std::result::Result<Vec<u8>, ()>> = OnceLock::new();

pub(super) struct Provider {
    system: PathBuf,
    shell: PathBuf,
    pub(super) script_path: PathBuf,
    _pinned_script: File,
}

fn locate_shell() -> Result<(PathBuf, PathBuf)> {
    let mut path = ptr::null_mut();
    // SAFETY: Shell returns a NUL-terminated COM allocation on success.
    let system = unsafe {
        if SHGetKnownFolderPath(&FOLDERID_System, 0, ptr::null_mut(), &mut path) < 0
            || path.is_null()
        {
            return Err(RuntimeError::Unavailable);
        }
        let mut len = 0;
        while *path.add(len) != 0 {
            len += 1;
        }
        let directory = OsString::from_wide(std::slice::from_raw_parts(path, len));
        CoTaskMemFree(path.cast());
        PathBuf::from(directory)
    };
    let shell = system.join(r"WindowsPowerShell\v1.0\powershell.exe");
    if !shell.is_absolute() || !shell.is_file() {
        return Err(provider_error("EXECUTABLE_NOT_FOUND"));
    }
    Ok((system, shell))
}

pub(super) fn available() -> bool {
    locate_shell().is_ok()
}

pub(super) fn assembled_script() -> Result<&'static [u8]> {
    let cached = ASSEMBLED_SCRIPT.get_or_init(|| {
        let source = std::str::from_utf8(BRIDGE).map_err(|_| ())?;
        // Only load the desktop functions. The original file also dispatches Office
        // and system commands. Never fall back to copying unrelated desktop pixels
        // when PrintWindow fails for a selected window.
        let (source, other) = source
            .split_once("\nfunction Invoke-SystemInfoAction")
            .ok_or(())?;
        // Reuse the three WinForms functions only. Do not load the old MCI,
        // screen-recording, Office or process dispatchers.
        let local = other
            .split_once("\nfunction Invoke-NotificationAction")
            .and_then(|(_, tail)| tail.split_once("\n$audioSource = @'"))
            .map(|(part, _)| {
                part.replace(
                    "Test-Path $initialDirectory",
                    "Test-Path -LiteralPath $initialDirectory",
                )
            })
            .ok_or(())?;
        let (before, after) = source
            .split_once("  if (-not $usedPrintWindow) { $graphics.CopyFromScreen")
            .ok_or(())?;
        let body = format!(
            "{before}  if ($Action -eq 'capture_window' -and -not $usedPrintWindow) {{ throw 'Window capture failed' }}\n  if (-not $usedPrintWindow) {{ $graphics.CopyFromScreen{after}\nfunction Invoke-NotificationAction{local}\n{DISPATCH}"
        );
        let mut bytes = Vec::with_capacity(UTF8_BOM.len() + body.len());
        bytes.extend_from_slice(UTF8_BOM);
        bytes.extend_from_slice(body.as_bytes());
        Ok(bytes)
    });
    cached.as_deref().map_err(|()| RuntimeError::Unavailable)
}

fn open_pinned_verified(path: &Path, expected: &[u8]) -> Option<File> {
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file()
        || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        || meta.len() != expected.len() as u64
    {
        return None;
    }
    let mut bytes = Vec::with_capacity(expected.len());
    let limit = (expected.len() as u64).saturating_add(1);
    Read::by_ref(&mut file)
        .take(limit)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes == expected { Some(file) } else { None }
}

pub(super) fn materialize_pinned_script_in(dir: &Path, script: &[u8]) -> Result<(PathBuf, File)> {
    fs::create_dir_all(dir)?;
    let dir_meta = fs::symlink_metadata(dir)?;
    if !dir_meta.is_dir() || (dir_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err(RuntimeError::Denied(
            "Untrusted desktop provider cache directory".into(),
        ));
    }
    let digest = hex::encode(Sha256::digest(script));
    let prefix = &digest[..16];
    let path = dir.join(format!("bridge-{prefix}.ps1"));
    if let Some(file) = open_pinned_verified(&path, script) {
        return Ok((path, file));
    }
    let temp = dir.join(format!("bridge-{prefix}-{}.tmp", uuid::Uuid::new_v4()));
    {
        let mut out = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)?;
        if let Err(err) = out.write_all(script).and_then(|()| out.sync_all()) {
            drop(out);
            let _ = fs::remove_file(&temp);
            return Err(err.into());
        }
    }
    if fs::rename(&temp, &path).is_err() {
        if let Some(file) = open_pinned_verified(&path, script) {
            let _ = fs::remove_file(&temp);
            return Ok((path, file));
        }
        let _ = fs::remove_file(&path);
        if let Err(err) = fs::rename(&temp, &path) {
            let _ = fs::remove_file(&temp);
            return Err(err.into());
        }
    }
    open_pinned_verified(&path, script)
        .map(|file| (path, file))
        .ok_or(RuntimeError::Unavailable)
}

fn cache_dir() -> PathBuf {
    directories::BaseDirs::new()
        .map(|dirs| dirs.cache_dir().join("lnwjud").join("desktop-bridge"))
        .unwrap_or_else(|| std::env::temp_dir().join("lnwjud-desktop-bridge"))
}

impl Provider {
    pub(super) fn locate() -> Result<Self> {
        let (system, shell) = locate_shell()?;
        let (script_path, pinned_script) =
            materialize_pinned_script_in(&cache_dir(), assembled_script()?)?;
        Ok(Self {
            system,
            shell,
            script_path,
            _pinned_script: pinned_script,
        })
    }

    pub(super) fn command(&self) -> Result<Command> {
        Self::command_for_script(&self.system, &self.shell, &self.script_path)
    }

    pub(super) fn command_for_script(
        system: &Path,
        shell: &Path,
        script_path: &Path,
    ) -> Result<Command> {
        let windows = system.parent().ok_or(RuntimeError::Unavailable)?;
        let home = shell.parent().ok_or(RuntimeError::Unavailable)?;
        let mut command = Command::new(shell);
        command
            .current_dir(system)
            .env_clear()
            .env("SystemRoot", windows)
            .env("WINDIR", windows)
            .env("PATH", system)
            .env("PSModulePath", home.join("Modules"))
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-STA",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(script_path);
        for name in [
            "SystemDrive",
            "ComSpec",
            "PATHEXT",
            "ProgramData",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "CommonProgramFiles",
            "PROCESSOR_ARCHITECTURE",
            "NUMBER_OF_PROCESSORS",
            "TEMP",
            "TMP",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        Ok(command)
    }
}

pub(super) fn prepare(_: &McpHost, name: &str, input: &mut Value) -> Result<()> {
    if name == "input_event"
        && let Some(expected) = input.get("expected_window_id").and_then(Value::as_str)
    {
        // Fast pre-spawn check avoids compiling LnwjudNative when focus already
        // differs; the provider re-checks immediately before SendInput.
        // SAFETY: GetForegroundWindow takes no pointers and returns a window handle or null.
        let active = unsafe { GetForegroundWindow() } as usize as u64;
        if active.to_string() != expected {
            return Err(provider_error("CONFLICT"));
        }
    }
    Ok(())
}

pub(super) fn encode(frame: Vec<u8>) -> Result<Vec<u8>> {
    Ok(frame)
}
