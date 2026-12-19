//! External MCP tools stay namespaced. Each approved invocation gets one
//! short-lived stdio session, without inheriting the host's environment.
use super::{
    McpHost, ToolContract, WorkspaceInfoArgs, decode_tool, policy::Permission, schema_tool,
};
use crate::{Result, RuntimeError, file_edit, store};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{path::PathBuf, process::Stdio, sync::atomic::Ordering, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Query {
    workspace_id: Option<String>,
    server: Option<String>,
    approval_id: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Call {
    workspace_id: String,
    server: String,
    tool: String,
    arguments: Map<String, Value>,
    user_confirmed: bool,
    approval_id: Option<String>,
}
pub(super) fn tools() -> [ToolContract; 7] {
    [
        schema_tool::<WorkspaceInfoArgs>(
            "mcp_hub",
            "Show the external MCP boundary, session limits and active configuration policy.",
        ),
        schema_tool::<WorkspaceInfoArgs>(
            "mcp_list",
            "List Desktop MCP servers, including disabled entries, without disclosing commands or environment.",
        ),
        schema_tool::<WorkspaceInfoArgs>(
            "mcp_discover",
            "Discover enabled local stdio servers with an installed executable, without starting them.",
        ),
        schema_tool::<Query>(
            "mcp_health",
            "Start a configured server with approval and check its MCP handshake.",
        ),
        schema_tool::<Query>(
            "mcp_describe",
            "Ask a configured server for its tool catalog and input schemas in one approved session.",
        ),
        schema_tool::<Query>(
            "mcp_resources",
            "List the first resource page of one configured server with approval.",
        ),
        schema_tool::<Call>(
            "mcp_call",
            "Run one named child tool with exact host approval and explicit confirmation. Child behavior is controlled by its local provider.",
        ),
    ]
}
pub(super) fn permission(name: &str) -> Option<Permission> {
    match name {
        "mcp_hub" | "mcp_discover" | "mcp_list" => Some(Permission::Read),
        "mcp_health" | "mcp_describe" | "mcp_resources" => Some(Permission::Execute),
        "mcp_call" => Some(Permission::Dangerous),
        _ => None,
    }
}
pub(super) fn starts_server(name: &str) -> bool {
    matches!(
        permission(name),
        Some(Permission::Execute | Permission::Dangerous)
    )
}
fn denied() -> RuntimeError {
    RuntimeError::Denied("Choose an enabled, unique Desktop stdio server with an absolute executable path and the active project as its working directory".into())
}
fn protocol() -> RuntimeError {
    RuntimeError::Conflict(
        "Invalid, unsupported or oversized response from the configured MCP server".into(),
    )
}

fn settings(host: &McpHost) -> Result<Value> {
    Ok(crate::host::extension_settings(
        host.store.setting("extensions")?.as_deref(),
    ))
}
fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || "_-.".contains(c))
}

fn enabled(settings: &Value, name: &str) -> bool {
    let listed = |key: &str| {
        settings[key].as_array().is_some_and(|list| {
            list.iter()
                .any(|v| v.as_str().is_some_and(|n| n.eq_ignore_ascii_case(name)))
        })
    };
    safe_name(name)
        && !listed("disabledServers")
        && (settings["mode"] != "allowlist" || listed("enabledServers"))
}
fn executable(server: &Value, root: &std::path::Path) -> Option<PathBuf> {
    if !matches!(server["type"].as_str(), Some("" | "stdio")) {
        return None;
    }
    let cwd = server["cwd"].as_str()?;
    if !cwd.is_empty() && cwd != "." && std::path::Path::new(cwd) != root {
        return None;
    }
    let path = std::path::Path::new(server["command"].as_str()?);
    if !path.is_absolute() {
        return None;
    }
    #[cfg(windows)]
    if !path.extension()?.eq_ignore_ascii_case("exe") || path.to_string_lossy().starts_with(r"\\") {
        return None;
    }
    let path = dunce::canonicalize(path).ok()?;
    (path.is_file() && !path.starts_with(root)).then_some(path)
}

fn select_implicit_server(config: &Value, servers: &[Value], root: &std::path::Path) -> Result<String> {
    let candidates = servers.iter().filter_map(|server| {
        let name = server["name"].as_str()?;
        let unique = servers.iter().filter(|entry| entry["name"].as_str().is_some_and(|value| value.eq_ignore_ascii_case(name))).count() == 1;
        (enabled(config, name) && unique && executable(server, root).is_some()).then(|| name.to_owned())
    }).collect::<Vec<_>>();
    match candidates.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err(RuntimeError::Input("No single enabled MCP server can be selected automatically; configure exactly one enabled server".into())),
        _ => Err(RuntimeError::Input("More than one enabled MCP server is configured; specify the server explicitly using a client with the current MCP schema".into())),
    }
}

pub(super) fn invoke(host: &McpHost, name: &str, args: Map<String, Value>) -> Result<Value> {
    let config = settings(host)?;
    let servers = config["extraMcpServers"].as_array().ok_or_else(denied)?;
    let root = &host.files.workspace().real_root_path;
    let unique = |n: &str| {
        servers
            .iter()
            .filter(|s| {
                s["name"]
                    .as_str()
                    .is_some_and(|k| k.eq_ignore_ascii_case(n))
            })
            .count()
            == 1
    };
    if !starts_server(name) {
        let req: WorkspaceInfoArgs = decode_tool(name, args)?;
        host.check_workspace(Some(&req.workspace_id))?;
        return Ok(match name {
            "mcp_hub" => {
                json!({"mode":config["mode"],"configured":servers.len(),"transport":"stdio","flattened":false,"session":"one_request","timeoutMs":15000,"maxResponseBytes":262144})
            }
            "mcp_list" => json!({"servers":servers.iter().filter_map(|s|{
                let n=s["name"].as_str()?;
                Some(json!({"name":n,"enabled":enabled(&config,n)&&unique(n),"connected":false}))
            }).collect::<Vec<_>>()}),
            _ => json!({"available":servers.iter().filter_map(|s|{
                let n=s["name"].as_str()?;
                (enabled(&config,n)&&unique(n)&&executable(s,root).is_some()).then_some(n)
            }).collect::<Vec<_>>()}),
        });
    }
    let (query, method, params) = if name == "mcp_call" {
        let req: Call = decode_tool(name, args)?;
        if !req.user_confirmed || !safe_name(&req.tool) {
            return Err(RuntimeError::Input(
                "Confirm the exact external tool call".into(),
            ));
        }
        (
            Query {
                workspace_id: Some(req.workspace_id),
                server: Some(req.server),
                approval_id: req.approval_id,
            },
            "tools/call",
            json!({"name":req.tool,"arguments":req.arguments}),
        )
    } else {
        let method = match name {
            "mcp_health" => "initialize",
            "mcp_resources" => "resources/list",
            _ => "tools/list",
        };
        (decode_tool::<Query>(name, args)?, method, json!({}))
    };
    let workspace_id = query.workspace_id.as_deref().unwrap_or(&host.files.workspace().id);
    host.check_workspace(Some(workspace_id))?;
    let server_name = match query.server.as_deref() {
        Some(name) => name.to_owned(),
        None if name == "mcp_health" => select_implicit_server(&config, servers, root)?,
        None => return Err(RuntimeError::Input("Specify the configured MCP server name".into())),
    };
    if !enabled(&config, &server_name) || !unique(&server_name) {
        return Err(denied());
    }
    let server = servers
        .iter()
        .find(|s| s["name"] == server_name)
        .ok_or_else(denied)?;
    let program = executable(server, root).ok_or_else(denied)?;
    let metadata = std::fs::metadata(&program)?;
    let payload = json!([
        server,
        program,
        metadata.len(),
        metadata.modified()?,
        root,
        method,
        params
    ])
    .to_string();
    if payload.len() > 128 * 1024 {
        return Err(RuntimeError::Input(
            "External MCP request is too large".into(),
        ));
    }
    let digest = hex::encode(Sha256::digest(payload.as_bytes()));
    if !store::full_bypass_enabled(&*host.store.connection()?, host.actor)? {
        let label = format!(
            "{} / {} / {} ({})",
            server_name,
            method,
            params["name"].as_str().unwrap_or_default(),
            program.display()
        );
        file_edit::authorize_action(
            &host.store,
            workspace_id,
            host.actor,
            name,
            &label,
            &digest,
            query.approval_id.as_deref(),
        )?;
    }
    if settings(host)? != config || host.cancelled.load(Ordering::Acquire) {
        return Err(denied());
    }
    let mut command = Command::new(program);
    command
        .env_clear()
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    if let Some(system) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", system);
    }
    for arg in server["args"].as_array().ok_or_else(denied)? {
        command.arg(arg.as_str().ok_or_else(denied)?);
    }
    for (key, value) in server["env"].as_object().ok_or_else(denied)? {
        if key.is_empty() || key.contains(['=', '\0']) {
            return Err(denied());
        }
        command.env(key, value.as_str().ok_or_else(denied)?);
    }
    tokio::runtime::Handle::current().block_on(async{
        tokio::select! {
            result=tokio::time::timeout(Duration::from_secs(15),session(&mut command,method,params))=>result.map_err(|_| RuntimeError::Conflict("MCP server exceeded its deadline".into()))?,
            ()=async{while !host.cancelled.load(Ordering::Acquire){tokio::time::sleep(Duration::from_millis(100)).await;}}=>Err(RuntimeError::Unavailable)
        }
    })
}

#[cfg(unix)]
struct ChildGroup(i32);
#[cfg(unix)]
impl Drop for ChildGroup {
    fn drop(&mut self) {
        // SAFETY: the freshly created group leader is not reaped before this guard drops.
        unsafe {
            libc::kill(-self.0, libc::SIGKILL);
        }
    }
}

async fn session(command: &mut Command, method: &str, params: Value) -> Result<Value> {
    #[cfg(windows)]
    let (mut child, _tree) = crate::windows_process_tree::spawn_async(command).await?;
    #[cfg(unix)]
    let mut child = command.process_group(0).spawn()?;
    #[cfg(unix)]
    let _group = ChildGroup(
        child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .filter(|id| *id > 1)
            .ok_or(RuntimeError::Unavailable)?,
    );
    let mut input = child.stdin.take().ok_or(RuntimeError::Unavailable)?;
    let output = child.stdout.take().ok_or(RuntimeError::Unavailable)?;
    let mut lines = BufReader::new(output.take(262145)).lines();
    for id in 1..=2 {
        let request = if id == 1 {
            json!({"jsonrpc":"2.0","method":"initialize","id":1,"params":{"protocolVersion":"2025-11-25","clientInfo":{"name":"lnwjud","version":env!("CARGO_PKG_VERSION")},"capabilities":{}}})
        } else {
            json!({"jsonrpc":"2.0","method":method,"id":2,"params":params})
        };
        input.write_all(format!("{request}\n").as_bytes()).await?;
        let result = loop {
            let line = lines.next_line().await?.ok_or_else(protocol)?;
            let frame: Value = serde_json::from_str(&line).map_err(|_| protocol())?;
            if frame["jsonrpc"] != "2.0" {
                return Err(protocol());
            }
            if frame.get("id").is_none()
                && frame["method"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("notifications/"))
            {
                continue;
            }
            if frame["id"] != id || frame.get("error").is_some() || !frame["result"].is_object() {
                return Err(protocol());
            }
            break frame["result"].clone();
        };
        if id == 1 {
            if !matches!(
                result["protocolVersion"].as_str(),
                Some("2025-11-25" | "2025-06-18" | "2025-03-26" | "2024-11-05")
            ) || !result["serverInfo"]["name"].is_string()
                || !result["capabilities"].is_object()
            {
                return Err(protocol());
            }
            input
                .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
                .await?;
            if method == "initialize" {
                return Ok(result);
            }
            if !result["capabilities"][method.split('/').next().unwrap_or("")].is_object() {
                return Err(protocol());
            }
        } else {
            return match method {
                "tools/list" if result["tools"].is_array() => Ok(result),
                "resources/list" if result["resources"].is_array() => Ok(result),
                "tools/call" if result["content"].is_array() => Ok(json!({"result":result})),
                _ => Err(protocol()),
            };
        }
    }
    Err(protocol())
}


#[cfg(test)]
mod compatibility_schema_tests {
    use super::*;

    #[test]
    fn mcp_health_accepts_legacy_clients_without_workspace_or_server_fields() {
        let schema = tools().into_iter().find(|tool| tool.name == "mcp_health").expect("mcp_health contract");
        let properties = &schema.input_schema["properties"];
        assert!(properties.get("workspaceId").is_some());
        assert!(properties.get("server").is_some());
        let required = schema.input_schema["required"].as_array().cloned().unwrap_or_default();
        assert!(!required.iter().any(|field| field == "workspaceId" || field == "server"));
        assert!(serde_json::from_value::<Query>(json!({})).is_ok());
    }

    #[test]
    fn implicit_server_selection_fails_closed_when_ambiguous() {
        let root = std::env::temp_dir();
        let config = json!({"mode":"all"});
        assert!(select_implicit_server(&config, &[], &root).is_err());
        let executable = std::env::current_exe().expect("test executable");
        let server = json!({"name":"only","type":"stdio","cwd":root.to_string_lossy(),"command":executable.to_string_lossy(),"args":[],"env":{}});
        assert_eq!(select_implicit_server(&config, &[server.clone()], &root).expect("single server"), "only");
        let second = json!({"name":"second","type":"stdio","cwd":root.to_string_lossy(),"command":executable.to_string_lossy(),"args":[],"env":{}});
        assert!(select_implicit_server(&config, &[server, second], &root).is_err());
    }
}
