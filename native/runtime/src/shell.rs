//! Bounded shell execution for local coding agents.

use std::{
    path::{Component, Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

#[cfg(windows)]
use std::{io::Read, thread};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Result, RuntimeError, files::WorkspaceFiles};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::{check_signal_error, isolate_process_group, signal_process_group};

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_TIMEOUT_MS: u64 = 14_400_000;
const DEFAULT_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
const MAX_COMMAND_BYTES: usize = 16 * 1024;

#[derive(Default)]
struct CapturedOutput {
    bytes: Vec<u8>,
    truncated: bool,
}

impl CapturedOutput {
    fn append(&mut self, bytes: &[u8], limit: usize) {
        let keep = bytes.len().min(limit.saturating_sub(self.bytes.len()));
        self.bytes.extend_from_slice(&bytes[..keep]);
        self.truncated |= keep < bytes.len();
    }
}

struct ShellOutput {
    status: Option<ExitStatus>,
    timed_out: bool,
    stdout: CapturedOutput,
    stderr: CapturedOutput,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ShellRequest {
    #[schemars(length(min = 1, max = 128))]
    pub workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 16384))]
    pub command: String,
    #[schemars(length(min = 1, max = 4096))]
    pub cwd: Option<String>,
    #[schemars(range(min = 1, max = 14400000))]
    pub timeout_ms: Option<u64>,
    #[schemars(range(min = 1024, max = 2097152))]
    pub max_output_bytes: Option<usize>,
}

pub(crate) fn invoke(
    files: &WorkspaceFiles,
    request: ShellRequest,
    job: crate::process_activity::ShellJob<'_>,
) -> Result<Value> {
    if request.command.trim().is_empty() || request.command.len() > MAX_COMMAND_BYTES {
        return Err(RuntimeError::Input(
            "Enter a shell command within the size limit".to_owned(),
        ));
    }
    let timeout = Duration::from_millis(
        request
            .timeout_ms
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .clamp(1, MAX_TIMEOUT_MS),
    );
    let limit = request
        .max_output_bytes
        .unwrap_or(DEFAULT_OUTPUT_BYTES)
        .clamp(1024, MAX_OUTPUT_BYTES);
    let root = files.workspace().real_root_path.clone();
    let cwd = match request.cwd.as_deref() {
        Some(value) if !value.trim().is_empty() => resolve_cwd(&root, value)?,
        _ => root.clone(),
    };
    let mut command = if cfg!(windows) {
        let mut command = Command::new("cmd.exe");
        command.args(["/D", "/S", "/C"]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // cmd.exe does not parse the usual Windows C-runtime quoting convention.
            // /S strips the outer quotes; preserve the user's inner command syntax.
            command.raw_arg(format!("\"{}\"", request.command));
            command.creation_flags(0x0800_0000);
        }
        command
    } else {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", &request.command]);
        command
    };
    command
        .current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let started = Instant::now();
    #[cfg(unix)]
    let output = unix::run(&mut command, started + timeout, limit, &job)?;
    #[cfg(windows)]
    let output = run_windows(
        &mut command,
        started,
        timeout,
        limit,
        Some(job.activity()),
        || job.cancelled(),
    )?;
    let state = match output.status {
        Some(status) if status.success() => "exited",
        Some(_) => "failed",
        None if output.timed_out => "timed_out",
        None => "stopped",
    };
    job.finish(state, output.status.and_then(|s| s.code()));
    Ok(json!({
        "command": request.command,
        "cwd": cwd.to_string_lossy(),
        "exitCode": output.status.and_then(|status| status.code()),
        "timedOut": output.timed_out,
        "stopped": state == "stopped",
        "durationMs": started.elapsed().as_millis().min(i64::MAX as u128) as i64,
        "stdout": String::from_utf8_lossy(&output.stdout.bytes),
        "stderr": String::from_utf8_lossy(&output.stderr.bytes),
        "stdoutTruncated": output.stdout.truncated,
        "stderrTruncated": output.stderr.truncated,
    }))
}

#[cfg(windows)]
fn run_windows(
    command: &mut Command,
    started: Instant,
    timeout: Duration,
    limit: usize,
    activity: Option<std::sync::Arc<crate::process_activity::Activity>>,
    cancelled: impl Fn() -> bool,
) -> Result<ShellOutput> {
    let (mut child, tree) = crate::windows_process_tree::spawn(command).map_err(|error| {
        RuntimeError::Input(format!(
            "The contained shell command could not be started: {error}"
        ))
    })?;
    let stdout = child.stdout.take().ok_or(RuntimeError::Unavailable)?;
    let stderr = child.stderr.take().ok_or(RuntimeError::Unavailable)?;
    let out_activity = activity.clone();
    let out_reader = thread::spawn(move || read_bounded(stdout, limit, out_activity, false));
    let err_reader = thread::spawn(move || read_bounded(stderr, limit, activity, true));
    let (status, timed_out) = tree.wait_cancellable(&mut child, started, timeout, cancelled)?;
    Ok(ShellOutput {
        status,
        timed_out,
        stdout: out_reader.join().unwrap_or_default(),
        stderr: err_reader.join().unwrap_or_default(),
    })
}

#[cfg(windows)]
pub(crate) fn scheduled_task_listing() -> Result<Vec<u8>> {
    let system = PathBuf::from(std::env::var_os("SystemRoot").ok_or(RuntimeError::Unavailable)?)
        .join("System32");
    if !system.is_absolute() {
        return Err(RuntimeError::Unavailable);
    }
    let mut command = Command::new(system.join("schtasks.exe"));
    command
        .current_dir(system)
        .args(["/Query", "/FO", "CSV", "/NH"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = run_windows(
        &mut command,
        Instant::now(),
        Duration::from_secs(8),
        MAX_OUTPUT_BYTES,
        None,
        || false,
    )?;
    if out.timed_out || out.stdout.truncated || !out.status.is_some_and(|s| s.success()) {
        return Err(RuntimeError::Unavailable);
    }
    Ok(out.stdout.bytes)
}

fn resolve_cwd(root: &Path, value: &str) -> Result<PathBuf> {
    let candidate = Path::new(value);
    if candidate.is_absolute()
        || candidate
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(RuntimeError::Denied(
            "The shell working directory must stay inside the workspace".to_owned(),
        ));
    }
    let resolved = root.join(candidate);
    let canonical = dunce::canonicalize(&resolved)
        .map_err(|_| RuntimeError::Input("The shell working directory was not found".to_owned()))?;
    if !canonical.starts_with(root) || !canonical.is_dir() {
        return Err(RuntimeError::Denied(
            "The shell working directory must stay inside the workspace".to_owned(),
        ));
    }
    Ok(canonical)
}

#[cfg(windows)]
fn read_bounded(
    mut reader: impl Read,
    limit: usize,
    activity: Option<std::sync::Arc<crate::process_activity::Activity>>,
    stderr: bool,
) -> CapturedOutput {
    let mut output = CapturedOutput::default();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                if let Some(activity) = &activity {
                    activity.output(stderr);
                }
                output.append(&buffer[..read], limit)
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    output
}

pub(crate) fn dangerous(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    [
        " rm ",
        "rm -",
        "del ",
        "erase ",
        "rmdir",
        "rd /s",
        "format ",
        "diskpart",
        "shutdown",
        "git reset --hard",
        "git clean -",
        "remove-item",
        "clear-disk",
        "reg delete",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_classified_without_false_negatives() {
        assert!(dangerous("rm -rf build"));
        assert!(dangerous("git reset --hard origin/main"));
        assert!(!dangerous("cargo test"));
        assert!(!dangerous("echo hello"));
    }

    #[cfg(unix)]
    fn run(command: &str, timeout_ms: u64) -> Result<Value> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let workspace =
            crate::store::Store::open(profile.path())?.register_workspace(project.path())?;
        invoke(
            &WorkspaceFiles::open(workspace)?,
            ShellRequest {
                workspace_id: None,
                command: command.to_owned(),
                cwd: None,
                timeout_ms: Some(timeout_ms),
                max_output_bytes: Some(1024),
            },
            crate::process_activity::ShellJobs::default().start("workspace", "test", "shell"),
        )
    }

    #[cfg(unix)]
    #[test]
    fn deadline_covers_stderr_after_shell_exit() -> Result<()> {
        let result = run("printf ready >&2; sleep 3 >/dev/null & exit 0", 300)?;
        assert_eq!(result["timedOut"], true, "{result}");
        assert_eq!(result["exitCode"], Value::Null);
        assert_eq!(result["stderr"], "ready");
        assert_eq!(result["stderrTruncated"], true);
        assert_eq!(result["stdoutTruncated"], false);
        assert!(result["durationMs"].as_u64().unwrap() < 2_000, "{result}");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn closed_pipes_still_require_shell_exit() -> Result<()> {
        let result = run("exec >/dev/null 2>&1; sleep 3", 300)?;
        assert_eq!(result["timedOut"], true, "{result}");
        assert_eq!(result["exitCode"], Value::Null);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn both_streams_drain_past_the_capture_limit() -> Result<()> {
        let result = run(
            "dd if=/dev/zero bs=1024 count=256 2>/dev/null; \
             dd if=/dev/zero bs=1024 count=256 >&2 2>/dev/null; exit 7",
            5_000,
        )?;
        assert_eq!(result["exitCode"], 7);
        assert_eq!(result["timedOut"], false);
        for stream in ["stdout", "stderr"] {
            assert_eq!(result[stream].as_str().unwrap().len(), 1024);
            assert_eq!(result[format!("{stream}Truncated")], true);
        }
        Ok(())
    }
}
