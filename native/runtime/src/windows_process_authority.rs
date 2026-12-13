//! Connect to the protected process service installed by a supported lnwjud release.

use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use winreg::{
    RegKey,
    enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY},
};

use crate::{Result, RuntimeError, profiles::is_regular};

// Released Windows containment helper pins (v5.9.5/v5.9.6, v5.9.7, v6.0.0)
// independently checked against the installed service image.
const PROTECTED_RELEASES: &[(&str, u64)] = &[
    (
        "c0896bdb3f24b44c6ea06fe62455c9e144372d4b00d9e5303c3b269e6ce56b4d",
        35_311_161,
    ),
    (
        "98b8290977cc98fc791824e9807416910df572ecc25619eb74696209d6bce685",
        35_311_842,
    ),
    (
        "05eee316a08dd069793b5083c193f253a5784756326b10db42b3523f0131f892",
        35_312_234,
    ),
];

fn has_protected_release_size(size: u64) -> bool {
    PROTECTED_RELEASES
        .iter()
        .any(|(_, expected_size)| *expected_size == size)
}

fn matching_protected_release(size: u64, actual: &str) -> Option<&'static str> {
    PROTECTED_RELEASES
        .iter()
        .find(|(sha256, expected_size)| *expected_size == size && *sha256 == actual)
        .map(|(sha256, _)| *sha256)
}
const SERVICE_REGISTRY: &str = r"SYSTEM\CurrentControlSet\Services\LnwjudContainment";
const PROGRAM_FILES_REGISTRY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion";
const MAX_FRAME: u64 = 1024 * 1024;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BundledServicePin {
    pub(crate) sha256: &'static str,
    pub(crate) size_bytes: u64,
    pub(crate) pin_sha256: &'static str,
    pub(crate) manifest_sha256: &'static str,
}

pub fn bundled_service_pin() -> Option<BundledServicePin> {
    let pin = BundledServicePin {
        sha256: option_env!("LNWJUD_CONTAINMENT_HELPER_SHA256")?,
        size_bytes: option_env!("LNWJUD_CONTAINMENT_HELPER_BYTES")?
            .parse()
            .ok()?,
        pin_sha256: option_env!("LNWJUD_CONTAINMENT_PIN_SHA256")?,
        manifest_sha256: option_env!("LNWJUD_CONTAINMENT_MANIFEST_SHA256")?,
    };
    if pin.size_bytes == 0
        || [pin.sha256, pin.pin_sha256, pin.manifest_sha256]
            .iter()
            .any(|value| {
                value.len() != 64
                    || !value
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            })
    {
        return None;
    }
    Some(pin)
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Binding {
    pub task_id: String,
    pub reservation_id: String,
    pub attempt_id: String,
    pub generation: u32,
    pub request_digest: String,
    pub owner_client_id: String,
    pub owner_session_id: String,
    pub workspace_id: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Operation {
    pub kind: OperationKind,
    pub executable: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub timeout_ms: u32,
    pub windows_verbatim_arguments: bool,
    pub environment: BTreeMap<String, String>,
    pub maximum_output_bytes: u32,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OperationKind {
    RunProcess,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub(crate) enum Observation {
    Prepared,
    Running { pid: u32 },
    NotStarted,
    Terminal { completed: bool, exit_code: i32 },
    Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cursor {
    stdout_offset: usize,
    stderr_offset: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Output {
    identity: Binding,
    stdout_base64: String,
    stderr_base64: String,
    stdout_truncated: bool,
    stderr_truncated: bool,
    complete: bool,
    persisted: bool,
    persistence_status: String,
    incomplete_reason: Option<String>,
    next_cursor: Cursor,
    final_cursor: Option<Cursor>,
}

pub(crate) struct CompleteOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reply {
    identity: Binding,
    phase: u8,
    reservation_held: bool,
    target_pid: Option<u32>,
    outcome: Option<u8>,
    exit_code: Option<i32>,
    active_processes: Option<u32>,
}

impl Reply {
    fn observation(self, expected: &Binding) -> Observation {
        if self.identity != *expected {
            return Observation::Unknown;
        }
        match self.phase {
            0 if self.reservation_held => Observation::Prepared,
            2 if !self.reservation_held => Observation::NotStarted,
            3 if self.target_pid.is_some_and(|pid| pid > 0) => Observation::Running {
                pid: self.target_pid.unwrap_or_default(),
            },
            4 if !self.reservation_held && self.active_processes == Some(0) => {
                match (self.outcome, self.exit_code) {
                    (Some(outcome @ 0..=2), Some(exit_code)) => Observation::Terminal {
                        completed: outcome == 0,
                        exit_code,
                    },
                    (Some(3), Some(125)) => Observation::Terminal {
                        completed: false,
                        exit_code: 125,
                    },
                    _ => Observation::Unknown,
                }
            }
            _ => Observation::Unknown,
        }
    }
}

pub(crate) struct Authority {
    image: PathBuf,
    sha256: &'static str,
    _directories: Vec<File>,
    _image_handle: File,
}

impl Authority {
    pub fn open() -> Result<Self> {
        let registry = RegKey::predef(HKEY_LOCAL_MACHINE);
        let service = registry.open_subkey_with_flags(SERVICE_REGISTRY, KEY_READ)?;
        let location: String = service.get_value("ImagePath")?;
        let image = PathBuf::from(
            location
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix("\" service"))
                .ok_or_else(unavailable)?,
        );
        Self::pin_image(image, false)
    }

    fn pin_image(image: PathBuf, require_bundled: bool) -> Result<Self> {
        let root = program_files()?;
        if !image.is_absolute()
            || !image.starts_with(&root)
            || image.file_name().and_then(|name| name.to_str()) != Some("lnwjud-containment.exe")
            || dunce::canonicalize(&image)? != image
        {
            return Err(unavailable());
        }
        let directories = pin_directories(image.parent().ok_or_else(unavailable)?)?;
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&image)?;
        let metadata = file.metadata()?;
        let size = metadata.len();
        let bundled = bundled_service_pin().filter(|pin| pin.size_bytes == size);
        let legacy = !require_bundled && has_protected_release_size(size);
        if !is_regular(&metadata) || !legacy && bundled.is_none() {
            return Err(unavailable());
        }
        let mut reader = (&file).take(size + 1);
        let mut sha = Sha256::new();
        let mut length = 0u64;
        let mut buffer = vec![0; 128 * 1024];
        loop {
            let count = reader.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            length += count as u64;
            sha.update(&buffer[..count]);
        }
        if length != size {
            return Err(unavailable());
        }
        let actual = hex::encode(sha.finalize());
        let sha256 = bundled
            .filter(|pin| pin.sha256 == actual)
            .map(|pin| pin.sha256)
            .or_else(|| {
                legacy
                    .then(|| matching_protected_release(size, &actual))
                    .flatten()
            })
            .ok_or_else(unavailable)?;
        Ok(Self {
            image,
            sha256,
            _directories: directories,
            _image_handle: file,
        })
    }

    pub(crate) fn configure_bundled(image: &Path, install: bool) -> Result<()> {
        let pinned = Self::pin_image(image.to_owned(), true)?;
        let output = std::process::Command::new(&pinned.image)
            .arg(if install {
                "service-install-v6"
            } else {
                "service-uninstall-v6"
            })
            .current_dir(pinned.image.parent().ok_or_else(unavailable)?)
            .stdin(Stdio::null())
            .creation_flags(0x0800_0000)
            .output()?;
        if output.status.success() {
            return Ok(());
        }
        let reason = std::str::from_utf8(&output.stdout)
            .unwrap_or_default()
            .trim();
        let reason = if !reason.is_empty()
            && reason.len() <= 96
            && if install {
                reason.starts_with("SERVICE_INSTALL_") || reason.starts_with("SERVICE_PACKAGE_")
            } else {
                reason.starts_with("SERVICE_REMOVE_")
            }
            && reason
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
        {
            reason
        } else {
            "SERVICE_SETUP_UNAVAILABLE"
        };
        Err(RuntimeError::Conflict(format!(
            "Windows containment setup was refused ({reason})."
        )))
    }

    pub async fn prepare(&self, binding: &Binding, operation: &Operation) -> Result<Observation> {
        self.observe(
            json!({
                "protocol": 3, "command": "prepare", "identity": binding,
                "reservationKey": "global-managed-writers", "operation": operation,
            }),
            binding,
            Duration::from_secs(15),
        )
        .await
    }

    pub async fn launch(&self, binding: &Binding, operation: &Operation) -> Result<Observation> {
        self.observe(
            json!({
                "protocol": 3, "command": "run", "identity": binding, "operation": operation,
            }),
            binding,
            Duration::from_secs(40),
        )
        .await
    }

    pub async fn inspect(&self, binding: &Binding) -> Result<Observation> {
        self.observe(
            json!({ "protocol": 3, "command": "inspect", "identity": binding }),
            binding,
            Duration::from_secs(15),
        )
        .await
    }

    pub async fn cancel(&self, binding: &Binding) -> Result<Observation> {
        self.observe(
            json!({ "protocol": 3, "command": "cancel", "identity": binding }),
            binding,
            Duration::from_secs(15),
        )
        .await
    }

    pub async fn abort_before_launch(
        &self,
        binding: &Binding,
        operation: &Operation,
    ) -> Result<Observation> {
        self.observe(
            json!({
                "protocol": 3, "command": "abort", "identity": binding,
                "reservationKey": "global-managed-writers", "operation": operation,
            }),
            binding,
            Duration::from_secs(15),
        )
        .await
    }

    pub async fn output(&self, binding: &Binding, maximum: usize) -> Result<CompleteOutput> {
        use base64::Engine as _;
        let value = self
            .rpc(
                json!({
                    "protocol": 3, "command": "read_output", "identity": binding,
                    "outputCursor": { "stdoutOffset": 0, "stderrOffset": 0 },
                }),
                Duration::from_secs(15),
            )
            .await?;
        let output: Output = serde_json::from_value(value).map_err(|_| unavailable())?;
        if output.identity != *binding
            || !output.complete
            || !output.persisted
            || output.persistence_status != "persisted"
            || output.stdout_truncated
            || output.stderr_truncated
            || output.incomplete_reason.is_some()
        {
            return Err(unavailable());
        }
        let decoder = &base64::engine::general_purpose::STANDARD;
        let stdout = decoder
            .decode(output.stdout_base64)
            .map_err(|_| unavailable())?;
        let stderr = decoder
            .decode(output.stderr_base64)
            .map_err(|_| unavailable())?;
        let last = output.final_cursor.ok_or_else(unavailable)?;
        if stdout.len() + stderr.len() > maximum
            || last.stdout_offset != stdout.len()
            || last.stderr_offset != stderr.len()
            || output.next_cursor.stdout_offset != stdout.len()
            || output.next_cursor.stderr_offset != stderr.len()
        {
            return Err(unavailable());
        }
        Ok(CompleteOutput { stdout, stderr })
    }

    async fn observe(
        &self,
        request: Value,
        binding: &Binding,
        deadline: Duration,
    ) -> Result<Observation> {
        let result = self.rpc(request, deadline).await?;
        let parsed: Reply = serde_json::from_value(result).map_err(|_| unavailable())?;
        Ok(parsed.observation(binding))
    }

    async fn rpc(&self, request: Value, deadline: Duration) -> Result<Value> {
        let body = serde_json::to_vec(&request).map_err(|_| unavailable())?;
        if body.len() as u64 > MAX_FRAME {
            return Err(RuntimeError::Limit(
                "The contained process request is too large".to_owned(),
            ));
        }
        let cwd = self.image.parent().ok_or_else(unavailable)?;
        let mut child = Command::new(&self.image)
            .args(["service-rpc", self.sha256])
            .current_dir(cwd)
            .env_clear()
            .envs(std::env::vars_os().filter(|(name, _)| {
                matches!(
                    name.to_string_lossy().to_ascii_lowercase().as_str(),
                    "systemroot" | "windir" | "temp" | "tmp" | "localappdata" | "userprofile"
                )
            }))
            .creation_flags(0x0800_0000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut input = child.stdin.take().ok_or_else(unavailable)?;
        let mut output = child
            .stdout
            .take()
            .ok_or_else(unavailable)?
            .take(MAX_FRAME + 1);
        let mut response = Vec::new();
        let (sent, read, status) = timeout(deadline, async {
            tokio::join!(
                async {
                    input.write_all(&(body.len() as u32).to_le_bytes()).await?;
                    input.write_all(&body).await?;
                    input.shutdown().await?;
                    drop(input);
                    Ok::<(), io::Error>(())
                },
                output.read_to_end(&mut response),
                child.wait(),
            )
        })
        .await
        .map_err(|_| unavailable())?;
        sent?;
        let status = status?;
        if read? as u64 > MAX_FRAME || !matches!(status.code(), Some(0 | 125)) {
            return Err(unavailable());
        }
        let value: Value = serde_json::from_slice(&response).map_err(|_| unavailable())?;
        if value["protocol"] != 3 {
            return Err(unavailable());
        }
        if value["ok"] == false {
            return Err(service_refusal(status.success(), value["error"].as_str()));
        }
        if !status.success() || value["ok"] != true {
            return Err(unavailable());
        }
        value.get("result").cloned().ok_or_else(unavailable)
    }
}

pub(crate) fn program_files() -> Result<PathBuf> {
    let registry = RegKey::predef(HKEY_LOCAL_MACHINE);
    let windows =
        registry.open_subkey_with_flags(PROGRAM_FILES_REGISTRY, KEY_READ | KEY_WOW64_64KEY)?;
    let value: String = windows.get_value("ProgramFilesDir")?;
    Ok(PathBuf::from(value))
}

pub(crate) fn pin_directories(path: &Path) -> io::Result<Vec<File>> {
    let mut ancestors: Vec<_> = path
        .ancestors()
        .filter(|ancestor| ancestor.parent().is_some())
        .collect();
    ancestors.reverse();
    ancestors
        .into_iter()
        .map(|directory| {
            let handle = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(directory)?;
            let metadata = handle.metadata()?;
            if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "A directory is linked or unavailable",
                ));
            }
            Ok(handle)
        })
        .collect()
}

fn unavailable() -> RuntimeError {
    RuntimeError::Conflict("A verified Windows process service is unavailable".to_owned())
}

fn service_refusal(connected: bool, reason: Option<&str>) -> RuntimeError {
    let (code, message) = match (connected, reason) {
        (true, Some("ATTEMPT_STORE_SIZE_LIMIT")) => (
            "ATTEMPT_STORE_SIZE_LIMIT",
            "The Windows containment ledger is full. Use the service to reconcile unresolved attempts before retrying.",
        ),
        (true, Some("ATTEMPT_STORE_UNAVAILABLE")) => (
            "ATTEMPT_STORE_UNAVAILABLE",
            "The Windows containment service could not persist its attempt ledger.",
        ),
        (true, Some("ATTEMPT_STORE_CORRUPT")) => (
            "ATTEMPT_STORE_CORRUPT",
            "The Windows containment service could not verify its attempt history.",
        ),
        (true, Some("ATTEMPT_ID_CONFLICT")) => (
            "ATTEMPT_ID_CONFLICT",
            "The Windows containment service rejected a conflicting attempt identity.",
        ),
        (true, Some("SERVICE_OWNER_MISMATCH")) => (
            "SERVICE_OWNER_MISMATCH",
            "The Windows containment service rejected the attempt owner.",
        ),
        (false, Some("SERVICE_ENDPOINT_PACKAGE_MISMATCH")) => (
            "SERVICE_ENDPOINT_PACKAGE_MISMATCH",
            "The Windows containment service image does not match the verified package.",
        ),
        (false, Some("SERVICE_ENDPOINT_NOT_INSTALLED")) => (
            "SERVICE_ENDPOINT_NOT_INSTALLED",
            "The verified all-users Windows containment service is not installed.",
        ),
        _ => return unavailable(),
    };
    RuntimeError::WindowsService { code, message }
}

pub(crate) fn verified_application(path: &Path) -> Result<PathBuf> {
    let image = dunce::canonicalize(path)?;
    if !is_regular(&fs::symlink_metadata(&image)?)
        || !image
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
    {
        return Err(RuntimeError::Input(
            "Choose the full path to an executable Windows application".to_owned(),
        ));
    }
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_release_pins_cover_v595_v597_and_v600_only() {
        for &(sha, bytes) in PROTECTED_RELEASES {
            assert!(has_protected_release_size(bytes));
            assert_eq!(matching_protected_release(bytes, sha), Some(sha));
            assert_eq!(matching_protected_release(bytes + 1, sha), None);
        }
        assert_eq!(
            matching_protected_release(
                35_311_161,
                "98b8290977cc98fc791824e9807416910df572ecc25619eb74696209d6bce685"
            ),
            None
        );
        assert!(!has_protected_release_size(1234));
    }
}
