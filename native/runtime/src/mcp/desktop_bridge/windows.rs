use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf, process::Command, ptr};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use windows_sys::Win32::{
    System::Com::CoTaskMemFree,
    UI::Shell::{FOLDERID_System, SHGetKnownFolderPath},
};

use super::{McpHost, Result, RuntimeError, provider_error};

const BRIDGE: &[u8] =
    include_bytes!("../../../../../packages/capabilities/src/windows-capability-bridge.ps1");
const DISPATCH: &str = include_str!("windows.ps1");

// The first line is exclusively the embedded code. Request JSON is a separate
// line, read as data by windows.ps1, and never interpolated into a command.
const BOOTSTRAP: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::InputEncoding = [Text.UTF8Encoding]::new($false, $true)
$source = [Convert]::FromBase64String([Console]::ReadLine())
$desktopFrame = [Console]::ReadLine()
. ([ScriptBlock]::Create([Text.Encoding]::UTF8.GetString($source)))
"#;

pub(super) struct Provider {
    system: PathBuf,
    shell: PathBuf,
}

pub(super) fn available() -> bool {
    Provider::locate().is_ok()
}

impl Provider {
    pub(super) fn locate() -> Result<Self> {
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
        Ok(Self { system, shell })
    }

    pub(super) fn command(&self) -> Result<Command> {
        let windows = self.system.parent().ok_or(RuntimeError::Unavailable)?;
        let home = self.shell.parent().ok_or(RuntimeError::Unavailable)?;
        let mut command = Command::new(&self.shell);
        command
            .current_dir(&self.system)
            .env_clear()
            .env("SystemRoot", windows)
            .env("WINDIR", windows)
            .env("PATH", &self.system)
            .env("PSModulePath", home.join("Modules"))
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-STA",
                "-Command",
                BOOTSTRAP,
            ]);
        for name in ["TEMP", "TMP", "USERPROFILE", "APPDATA", "LOCALAPPDATA"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        Ok(command)
    }
}

pub(super) fn prepare(_: &McpHost, _: &str, _: &mut Value) -> Result<()> {
    Ok(())
}

pub(super) fn encode(frame: Vec<u8>) -> Result<Vec<u8>> {
    let source = std::str::from_utf8(BRIDGE).map_err(|_| RuntimeError::Unavailable)?;
    // Only load the desktop functions. The original file also dispatches Office
    // and system commands. Never fall back to copying unrelated desktop pixels
    // when PrintWindow fails for a selected window.
    let (source, other) = source
        .split_once("\nfunction Invoke-SystemInfoAction")
        .ok_or(RuntimeError::Unavailable)?;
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
        .ok_or(RuntimeError::Unavailable)?;
    let (before, after) = source
        .split_once("  if (-not $usedPrintWindow) { $graphics.CopyFromScreen")
        .ok_or(RuntimeError::Unavailable)?;
    let code = format!(
        "{before}  if ($Action -eq 'capture_window' -and -not $usedPrintWindow) {{ throw 'Window capture failed' }}\n  if (-not $usedPrintWindow) {{ $graphics.CopyFromScreen{after}\nfunction Invoke-NotificationAction{local}\n{DISPATCH}"
    );
    let mut bytes = STANDARD.encode(code).into_bytes();
    bytes.push(b'\n');
    bytes.extend(frame);
    Ok(bytes)
}
