//! One bounded request per child. Closing stdin releases any portal opened by the call.
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use super::McpHost;
use crate::{Result, RuntimeError};

#[cfg(unix)]
#[path = "desktop_bridge/unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "desktop_bridge/windows.rs"]
mod platform;

// An 8 MiB PNG needs just under 11 MiB as base64, plus the response metadata.
const MAX_FRAME: usize = 12 * 1024 * 1024;
const POLL: Duration = Duration::from_millis(15);

pub(super) fn available() -> bool {
    platform::available()
}

pub(super) fn invoke(
    host: &McpHost,
    name: &str,
    request: &Value,
    timeout: Duration,
) -> Result<Value> {
    let started = Instant::now();
    let mut input = normalize(name, request)?;
    let active = name == "window" && input["operation"] == "get_active";
    if host.cancelled.load(Ordering::Acquire) || timeout.is_zero() {
        return Err(provider_error("PROCESS_TIMEOUT"));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let provider = platform::Provider::locate()?;
    let mut command = provider.command()?;
    platform::prepare(host, name, &mut input)?;
    let envelope = json!({"id": id, "operation": name, "input": input});
    let mut frame = serde_json::to_vec(&envelope).map_err(|_| RuntimeError::Unavailable)?;
    if frame.len() > MAX_FRAME {
        return Err(provider_error("FILE_TOO_LARGE"));
    }
    frame.push(b'\n');
    let reply = exchange(
        &mut command,
        platform::encode(frame)?,
        &host.cancelled,
        timeout.saturating_sub(started.elapsed()),
    )?;
    let mut value = decode(&reply, &id)?;
    if active {
        normalize_active(&mut value);
    }
    // One-shot Wayland portal handles are closed by the provider before EOF.
    if let Some(object) = value.as_object_mut()
        && object.remove("session_id").is_some()
    {
        object.insert("session_closed".into(), Value::Bool(true));
    }
    Ok(value)
}

fn normalize(name: &str, request: &Value) -> Result<Value> {
    let key = match name {
        "input_event" | "window" => "operation",
        "accessibility" | "vision" => "action",
        #[cfg(windows)]
        "notification" | "file_dialog" | "clipboard" | "audio" => "action",
        _ => return Err(provider_error("UNSUPPORTED_PLATFORM")),
    };
    let invalid = || provider_error("INVALID_INPUT");
    let mut fields = request.as_object().ok_or_else(invalid)?.clone();
    for wrapper in [
        "workspaceId",
        "approvalId",
        "timeout_seconds",
        "previousHash",
        "verify",
        "postcondition",
    ] {
        fields.remove(wrapper);
    }
    let action = fields.remove(key).ok_or_else(invalid)?;
    let action = action.as_str().ok_or_else(invalid)?;
    // Accept only the internally prepared provider shape. In particular,
    // playback never takes an executable, shell fragment, or path.
    let local_valid = match name {
        "notification" => action == "show",
        "file_dialog" => matches!(action, "open" | "save"),
        "clipboard" => matches!(action, "get_text" | "set_text"),
        "audio" => {
            action == "play"
                && fields.len() == 1
                && fields.get("wave_base64").is_some_and(Value::is_string)
        }
        _ => true,
    };
    if !local_valid || fields.contains_key("dry_run") {
        return Err(invalid());
    }
    // The PowerShell comparison operators ignore case. Admit only canonical opcodes.
    if !action
        .bytes()
        .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
        || action.is_empty()
        || matches!(action, "launch_app" | "sequence")
    {
        return Err(invalid());
    }
    if let Some(nested) = fields.remove("parameters").filter(|value| !value.is_null()) {
        let Value::Object(parameters) = nested else {
            return Err(invalid());
        };
        for (key, value) in parameters {
            if key == "expected_window_id" || fields.insert(key, value).is_some() {
                return Err(invalid());
            }
        }
    }
    fields.retain(|_, value| !value.is_null());
    if fields.keys().any(|key| {
        !key.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            || matches!(
                key.as_str(),
                "action"
                    | "operation"
                    | "parameters"
                    | "metadata"
                    | "authorization"
                    | "session_id"
                    | "handle"
                    | "command"
                    | "executable"
                    | "arguments"
            )
    }) {
        return Err(invalid());
    }
    if let Some(expected) = fields.get("expected_window_id") {
        let id = expected.as_str().ok_or_else(invalid)?;
        if name != "input_event"
            || action == "status"
            || !id
                .parse::<u64>()
                .is_ok_and(|n| n > 0 && n.to_string() == id)
        {
            return Err(invalid());
        }
    }
    fields.insert(key.into(), Value::String(action.to_owned()));
    Ok(Value::Object(fields))
}

fn normalize_active(value: &mut Value) {
    let id = value["window"]["hwnd"]
        .as_u64()
        .or_else(|| value["window"]["id"].as_u64())
        .or_else(|| value["window_id"].as_u64());
    value["window_id"] = json!(id.filter(|id| *id != 0).map(|id| id.to_string()));
}

fn read_reply(mut stdout: impl Read, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 32 * 1024];
    loop {
        let len = chunk.len().min(limit - bytes.len() + 1);
        match stdout.read(&mut chunk[..len]) {
            Ok(0) => return Ok(bytes),
            Ok(n) if bytes.len() + n > limit => return Err(provider_error("FILE_TOO_LARGE")),
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
}

fn exchange(
    command: &mut Command,
    request: Vec<u8>,
    cancelled: &AtomicBool,
    timeout: Duration,
) -> Result<Vec<u8>> {
    let started = Instant::now();
    let expired = || cancelled.load(Ordering::Acquire) || started.elapsed() >= timeout;
    if expired() {
        return Err(provider_error("PROCESS_TIMEOUT"));
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    let (mut child, tree) = crate::windows_process_tree::spawn(command)?;
    #[cfg(unix)]
    let mut child = std::os::unix::process::CommandExt::process_group(command, 0).spawn()?;

    #[cfg(unix)]
    let mut reaped = false;
    let outcome = (|| {
        let mut stdin = child.stdin.take().ok_or(RuntimeError::Unavailable)?;
        let stdout = child.stdout.take().ok_or(RuntimeError::Unavailable)?;
        // Both pipes can block. Keep the deadline outside the reader and writer.
        let reader = thread::Builder::new().spawn(move || read_reply(stdout, MAX_FRAME))?;
        if expired() {
            return Err(provider_error("PROCESS_TIMEOUT"));
        }
        let writer = thread::Builder::new().spawn(move || stdin.write_all(&request))?;
        while !reader.is_finished() {
            if expired() {
                return Err(provider_error("PROCESS_TIMEOUT"));
            }
            thread::sleep(POLL);
        }
        let bytes = reader.join().map_err(|_| RuntimeError::Unavailable)??;
        loop {
            if expired() {
                return Err(provider_error("PROCESS_TIMEOUT"));
            }
            if writer.is_finished()
                && let Some(status) = child.try_wait()?
            {
                #[cfg(unix)]
                {
                    reaped = true;
                }
                if !status.success() {
                    return Err(RuntimeError::Unavailable);
                }
                writer.join().map_err(|_| RuntimeError::Unavailable)??;
                return Ok(bytes);
            }
            thread::sleep(POLL);
        }
    })();
    if outcome.is_err() {
        #[cfg(windows)]
        tree.terminate()?;
        #[cfg(unix)]
        if !reaped {
            // The group can hold a pipe even after its leader exits. Keep the
            // leader unreaped until this signal, so its ID cannot be reused.
            // SAFETY: this child was spawned as leader of its own process group.
            let signalled = unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGKILL) };
            if signalled < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
            {
                // The last process may have exited after producing the final
                // byte. A dead group can no longer receive a signal on Darwin.
                // Do not replace the protocol error if exit is already proven.
                if child.try_wait()?.is_none() {
                    let _ = child.kill();
                    child.wait()?;
                    return Err(RuntimeError::Unavailable);
                }
            }
        }
        child.wait()?;
    }
    outcome
}

fn decode(bytes: &[u8], id: &str) -> Result<Value> {
    let line = bytes.strip_suffix(b"\n").ok_or(RuntimeError::Unavailable)?;
    if line.contains(&b'\n') {
        return Err(RuntimeError::Unavailable);
    }
    let mut reply: Value = serde_json::from_slice(line).map_err(|_| RuntimeError::Unavailable)?;
    if reply["id"] != id {
        return Err(RuntimeError::Unavailable);
    }
    match reply["ok"].as_bool() {
        Some(true) if reply["value"].is_object() && reply.get("error").is_none() => {
            Ok(reply["value"].take())
        }
        Some(false) => Err(provider_error(
            reply["error"]["code"].as_str().unwrap_or(""),
        )),
        _ => Err(RuntimeError::Unavailable),
    }
}

// Never surface raw provider errors, which may contain window titles or typed text.
fn provider_error(code: &str) -> RuntimeError {
    let (code, message) = match code {
        "CONFLICT" => {
            return RuntimeError::Conflict("The desktop target changed or is ambiguous".into());
        }
        "INVALID_INPUT" => return RuntimeError::Input("Invalid desktop provider request".into()),
        "PERMISSION_DENIED" => return RuntimeError::Denied("Desktop access was denied".into()),
        "FILE_NOT_FOUND" => ("FILE_NOT_FOUND", "The desktop target was not found"),
        "FILE_TOO_LARGE" => (
            "FILE_TOO_LARGE",
            "Desktop provider payload exceeds the limit",
        ),
        "UNSUPPORTED_PLATFORM" => (
            "UNSUPPORTED_PLATFORM",
            "This desktop action is unavailable on this platform",
        ),
        "PERMISSION_REQUIRED" => (
            "PERMISSION_REQUIRED",
            "Grant the required operating system desktop permission",
        ),
        "OCR_LANGUAGE_UNAVAILABLE" => (
            "OCR_LANGUAGE_UNAVAILABLE",
            "Install the requested Windows OCR language pack",
        ),
        "EXECUTABLE_NOT_FOUND" => (
            "EXECUTABLE_NOT_FOUND",
            "The desktop provider or a required dependency is unavailable",
        ),
        "PROCESS_TIMEOUT" => (
            "PROCESS_TIMEOUT",
            "The desktop action timed out or was cancelled",
        ),
        _ => return RuntimeError::Unavailable,
    };
    RuntimeError::WorkspaceRead { code, message }
}

#[cfg(test)]
mod tests;
