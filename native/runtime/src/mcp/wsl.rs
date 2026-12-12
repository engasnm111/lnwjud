//! Translate project paths under WSL's default /mnt layout and launch bounded
//! developer checks using the same owned process registry as process_start.
use super::{
    McpHost, ToolContract, decode_tool, policy::Permission, schema_tool, workspace_files::read_tool,
};
use crate::{Result, RuntimeError, file_edit, store};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
enum FsAction {
    Status,
    Metadata,
    #[default]
    Translate,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Direction {
    WindowsToWsl,
    WslToWindows,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Inspect {
    #[serde(rename = "workspaceId")]
    workspace_id: String,
    #[serde(default)]
    operation: FsAction,
    direction: Option<Direction>,
    path: Option<String>,
}
#[derive(Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
enum Operation {
    #[default]
    Run,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Run {
    #[serde(rename = "workspaceId")]
    workspace_id: String,
    #[serde(default, rename = "operation")]
    _operation: Operation,
    distro: String,
    executable: String,
    #[serde(default)]
    arguments: Vec<String>,
    cwd: Option<String>,
    #[serde(rename = "approvalId")]
    approval_id: Option<String>,
}
pub(super) fn tools() -> [ToolContract; 2] {
    [
        read_tool::<Inspect>(
            "wsl_fs",
            "Translate an existing project path using the default /mnt drive layout and report Windows file metadata. No raw WSL shares.",
        ),
        schema_tool::<Run>(
            "wsl_exec",
            "Start an approved WSL developer check in the project. Use one executable and arguments, such as uname -s, pwd, node --version, cargo test --offline or go test ./.... Follow the returned processId with process_status and process_logs.",
        ),
    ]
}
pub(super) fn permission(name: &str) -> Option<Permission> {
    match name {
        "wsl_fs" => Some(Permission::Read),
        "wsl_exec" => Some(Permission::Execute),
        _ => None,
    }
}
fn invalid() -> RuntimeError {
    RuntimeError::Input("Use a mounted local drive and an existing active project path".into())
}
fn mount(path: &Path) -> Result<String> {
    let s = path.to_str().ok_or_else(invalid)?;
    let b = s.as_bytes();
    if !b.first().is_some_and(u8::is_ascii_alphabetic) || b.get(1..3) != Some(b":\\") {
        return Err(invalid());
    }
    Ok(format!(
        "/mnt/{}/{}",
        (b[0] as char).to_ascii_lowercase(),
        s[3..].replace('\\', "/")
    ))
}
fn resolve(host: &McpHost, input: &str) -> Result<(PathBuf, String)> {
    let root = &host.files.workspace().real_root_path;
    let relative = if input.starts_with('/') {
        if input.contains('\\') || input.split('/').any(|c| c == "..") {
            return Err(invalid());
        }
        let root = mount(root)?;
        let text = input
            .strip_prefix(root.trim_end_matches('/'))
            .ok_or_else(invalid)?;
        if !text.is_empty() && !text.starts_with('/') {
            return Err(invalid());
        }
        let leaf = text.trim_start_matches('/');
        if leaf.is_empty() {
            PathBuf::from(".")
        } else {
            host.files.read_input_path(Path::new(leaf), true)?
        }
    } else {
        host.files.read_input_path(Path::new(input), true)?
    };
    let target = if relative == Path::new(".") {
        root.clone()
    } else {
        let canonical = host.files.canonical_read_path(&relative)?;
        if canonical != relative {
            return Err(invalid());
        }
        root.join(canonical)
    };
    if !store::same_workspace_path(&dunce::canonicalize(&target)?, &target) {
        return Err(invalid());
    }
    let linux = mount(&target)?;
    Ok((target, linux))
}
fn allowed(program: &str, argv: &[String]) -> bool {
    let args = argv.iter().map(String::as_str).collect::<Vec<_>>();
    match (program, args.as_slice()) {
        ("uname", [] | ["-s"] | ["-m"] | ["-r"]) | ("pwd", []) | ("nproc", []) => true,
        (
            "node" | "npm" | "python3" | "cargo" | "rustc" | "git" | "cmake" | "gcc" | "g++",
            ["--version"],
        ) => true,
        ("cargo", ["test" | "check", "--offline"])
        | ("go", ["version"] | ["test", "./..."])
        | ("node", ["--test"]) => true,
        _ => false,
    }
}
pub(super) fn invoke(host: &McpHost, name: &str, args: Map<String, Value>) -> Result<Value> {
    if name == "wsl_fs" {
        let req: Inspect = decode_tool(name, args)?;
        if !cfg!(windows) {
            return Err(RuntimeError::Unavailable);
        }
        host.check_workspace(Some(&req.workspace_id))?;
        let input = req.path.as_deref().unwrap_or(".");
        if req
            .direction
            .is_some_and(|d| matches!(d, Direction::WslToWindows) != input.starts_with('/'))
        {
            return Err(invalid());
        }
        let (path, linux) = resolve(host, input)?;
        let metadata = std::fs::metadata(&path)?;
        let mut info = json!({"windowsPath":path,"wslPath":linux,"mountLayout":"default","mountVerified":false});
        if matches!(req.operation, FsAction::Metadata | FsAction::Status) {
            info["directory"] = json!(metadata.is_dir());
            info["bytes"] = json!(metadata.is_file().then(|| metadata.len()));
            info["readOnly"] = json!(metadata.permissions().readonly());
        }
        return Ok(info);
    }
    let req: Run = decode_tool(name, args)?;
    if !cfg!(windows) {
        return Err(RuntimeError::Unavailable);
    }
    host.check_workspace(Some(&req.workspace_id))?;
    if req.distro.len() > 64
        || !req.distro.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !req
            .distro
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-._".contains(&c))
        || !allowed(&req.executable, &req.arguments)
    {
        return Err(RuntimeError::Input(
            "Choose a named distribution and a supported diagnostic or test command".into(),
        ));
    }
    let (cwd, linux) = resolve(host, req.cwd.as_deref().unwrap_or("."))?;
    if !cwd.is_dir() {
        return Err(invalid());
    }
    let bin = crate::optional_tools::discover("wsl").ok_or(RuntimeError::Unavailable)?;
    let mut argv = vec![
        "--distribution".to_owned(),
        req.distro,
        "--cd".into(),
        linux,
        "--exec".into(),
        "/usr/bin/timeout".into(),
        "--kill-after=5s".into(),
        "120s".into(),
        req.executable,
    ];
    argv.extend(req.arguments);
    let child = json!({"workspaceId":req.workspace_id,"executable":bin,"args":argv});
    let request = child.as_object().ok_or_else(invalid)?.clone();
    let (admitted, policy) = host.admit("process_start", &request)?;
    if !store::full_bypass_enabled(&*host.store.connection()?, host.actor)? {
        let digest = hex::encode(Sha256::digest(child.to_string()));
        file_edit::authorize_action(
            &host.store,
            &req.workspace_id,
            host.actor,
            name,
            &argv.join(" "),
            &digest,
            req.approval_id.as_deref(),
        )?;
    }
    let mut result = admitted.call("process_start", request, &policy)?;
    result["task_id"] = result["processId"].clone();
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_interpreter_or_extra_flags() {
        assert!(allowed("uname", &["-s".into()]));
        assert!(!allowed("sh", &["-c".into(), "echo".into()]));
        assert!(!allowed("node", &["--test".into(), "-e".into()]));
        assert_eq!(
            mount(Path::new(r"E:\Code Dir\Src")).unwrap(),
            "/mnt/e/Code Dir/Src"
        );
        assert!(mount(Path::new(r"\\wsl$\app")).is_err());
    }
}
