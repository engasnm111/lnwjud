//! Diagnostics for this native host and project. No machine-wide process,
//! service, environment variable or operating-system event enumeration.
use std::{collections::BTreeMap, path::Path, sync::atomic::Ordering};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{
    McpHost, ToolContract, decode_tool, policy::Permission, schema_tool, workspace_files::read_tool,
};
use crate::{Result, RuntimeError, optional_tools};

#[cfg(windows)]
mod containment_service;
mod events;
#[cfg(test)]
mod tests;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Workspace {
    workspace_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Processes {
    workspace_id: Option<String>,
    #[schemars(range(min = 1, max = 100))]
    #[serde(alias = "top_count", alias = "limit")]
    top_count: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Service {
    workspace_id: Option<String>,
    /// lnwjud, mcp or LnwjudContainment. Other system services are out of scope.
    #[serde(alias = "name")]
    service: Option<String>,
}

pub(super) fn tools() -> Vec<ToolContract> {
    let mut tools = vec![
        read_tool::<Workspace>(
            "port_context",
            "Read the lnwjud MCP port selection and this connection's transport without probing other applications.",
        ),
        read_tool::<Workspace>(
            "startup_context",
            "Review the current lnwjud launch, reconnect and update settings without exposing command lines.",
        ),
        read_tool::<Processes>(
            "process_context",
            "Count and inspect process states owned by this connection and project without arguments or logs.",
        ),
        read_tool::<Workspace>(
            "installed_runtime_context",
            "Inspect this running lnwjud binary, linked SQLite, optional providers and the workspace's detected platforms.",
        ),
        read_tool::<Service>(
            "service_context",
            "Inspect the local MCP runtime or the Windows containment service state and image identity. This does not test RPC readiness.",
        ),
        read_tool::<events::Query>(
            "event_log_context",
            "Summarize completed MCP events for this project with result counts and duration evidence.",
        ),
        read_tool::<events::Query>(
            "crash_trace",
            "Correlate failed MCP calls with failed managed processes. This does not collect system crash dumps.",
        ),
        schema_tool::<events::Watch>(
            "event_watch",
            "Wait up to two seconds for new project MCP completions, or resume from a timestamp. No OS event providers.",
        ),
    ];
    if cfg!(windows) {
        tools.push(read_tool::<Workspace>("registry_context","Inspect lnwjud installer registrations by scope, version, layout and running state. No other registry entries are read."));
        tools.push(read_tool::<Workspace>(
            "windows_environment",
            "Inspect Windows host architecture, OS build and lnwjud runtime metadata without enumerating environment variables.",
        ));
    }
    tools
}

pub(super) fn permission(name: &str) -> Option<Permission> {
    match name {
        "event_watch" => Some(Permission::Execute),
        #[cfg(windows)]
        "windows_environment" | "registry_context" => Some(Permission::Read),
        "port_context" | "startup_context" => Some(Permission::Read),
        "process_context"
        | "installed_runtime_context"
        | "service_context"
        | "event_log_context"
        | "crash_trace" => Some(Permission::Read),
        _ => None,
    }
}

pub(super) fn invoke(host: &McpHost, name: &str, arguments: Map<String, Value>) -> Result<Value> {
    let mut result = match name {
        "startup_context" | "port_context" => {
            let input: Workspace = decode_tool(name, arguments)?;
            host.check_workspace(input.workspace_id.as_deref())?;
            if name == "port_context" {
                let port = crate::desktop_views::configured_mcp_port(&host.store)?;
                json!({"configuredPort":port,"automatic":port==0,"scope":"lnwjud_mcp","transport":if host.actor==crate::profile_ipc::STDIO_ACTOR{"stdio"}else{"desktop_mcp"}})
            } else {
                let flag = |key: &str, default: bool| -> Result<bool> {
                    Ok(host
                        .store
                        .setting(key)?
                        .as_deref()
                        .and_then(crate::store::parse_flag)
                        .unwrap_or(default))
                };
                json!({"scope":"lnwjud","launchAtStartup":flag("launch_at_startup",false)?,"startMinimized":flag("start_minimized",false)?,
                    "tunnelAutoReconnect":flag("tunnel_auto_reconnect",false)?,"updateAutoCheck":flag("update_auto_check",true)?,
                    "updateCheckOnStartup":flag("update_check_on_startup",true)?})
            }
        }
        #[cfg(windows)]
        "registry_context" => {
            let input: Workspace = decode_tool(name, arguments)?;
            host.check_workspace(input.workspace_id.as_deref())?;
            let installations=crate::windows_installations::discover_windows_installations()?.into_iter().map(|install|json!({
                "scope":install.install_scope,"version":install.version,"layout":install.layout,"running":install.running.len(),
                "processIdentityUnverified":install.process_identity_unverified
            })).collect::<Vec<_>>();
            json!({"product":"lnwjud","installations":installations})
        }
        "process_context" => {
            let input: Processes = decode_tool(name, arguments)?;
            host.check_workspace(input.workspace_id.as_deref())?;
            processes(host, input.top_count.unwrap_or(20))?
        }
        "installed_runtime_context" | "windows_environment" => {
            let input: Workspace = decode_tool(name, arguments)?;
            host.check_workspace(input.workspace_id.as_deref())?;
            deployment(host, name == "windows_environment")?
        }
        "service_context" => {
            let input: Service = decode_tool(name, arguments)?;
            host.check_workspace(input.workspace_id.as_deref())?;
            service(host, input.service.as_deref().unwrap_or("lnwjud"))?
        }
        "event_log_context" | "crash_trace" => {
            events::query(host, decode_tool(name, arguments)?, name == "crash_trace")?
        }
        "event_watch" => events::watch(host, decode_tool(name, arguments)?)?,
        _ => return Err(RuntimeError::NotFound("Unknown diagnostic".into())),
    };
    result["tool"] = json!(name);
    result["workspaceId"] = json!(host.files.workspace().id);
    Ok(result)
}

fn processes(host: &McpHost, limit: usize) -> Result<Value> {
    if !(1..=100).contains(&limit) {
        return Err(RuntimeError::Input(
            "topCount must be between 1 and 100".into(),
        ));
    }
    let value = host.read_child(
        "process_list",
        json!({"workspaceId":host.files.workspace().id}),
    )?;
    let managed = value.as_array().ok_or(RuntimeError::Unavailable)?;
    let mut counts = BTreeMap::<&str, usize>::new();
    let mut selected = Vec::new();
    for process in managed {
        let state = process["state"].as_str().unwrap_or("unknown");
        *counts.entry(state).or_default() += 1;
        if selected.len() < limit {
            selected.push(json!({"processId":process["processId"],"state":state}));
        }
    }
    Ok(json!({
        "scope":"current_workspace_and_connection", "counts":counts, "total":managed.len(),
        "processes":selected,"truncated":managed.len()>limit
    }))
}

fn layout(executable: &Path) -> &'static str {
    let path = executable
        .to_string_lossy()
        .replace('\\', "/")
        .to_lowercase();
    if path.contains("/native/releases/") {
        "native_release_slot"
    } else if path.contains(".app/contents/macos/") {
        "macos_app"
    } else if path.starts_with("/opt/lnwjud/") {
        "linux_install"
    } else {
        "unrecognized"
    }
}

fn deployment(host: &McpHost, windows: bool) -> Result<Value> {
    let system = host.read_child("system_info", json!({}))?;
    let path = std::env::current_exe()?;
    let metadata = path.metadata()?;
    // A standalone host may be launched from a private project or profile.
    // Only publish recognized application filenames, never their parent paths.
    let executable = path.file_name().and_then(|s| s.to_str()).filter(|s| {
        matches!(
            *s,
            "lnwjud.exe" | "lnwjud-runtime.exe" | "lnwjud" | "lnwjud-runtime"
        )
    });
    let mut result = json!({
        "status":"ready", "platform":system["platform"],"architecture":system["architecture"],
        "pointerWidth":system["pointerWidth"], "logicalProcessors":system["logicalProcessors"],
        "version":system["version"], "sqliteVersion":rusqlite::version(),
        "executable":executable,"layout":layout(&path),"sizeBytes":metadata.len(),
        "providerSettings":optional_tools::preferences(&host.store)?,
        "transport":if host.actor==crate::profile_ipc::STDIO_ACTOR {"stdio"} else {"desktop_mcp"}
    });
    if windows {
        #[cfg(windows)]
        {
            use winreg::{
                RegKey,
                enums::{HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_WOW64_64KEY},
            };
            let registration = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(
                r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
                KEY_QUERY_VALUE | KEY_WOW64_64KEY,
            );
            let build = registration
                .as_ref()
                .ok()
                .and_then(|key| key.get_value::<String, _>("CurrentBuildNumber").ok())
                .and_then(|value| value.parse::<u32>().ok());
            result["windowsBuild"] = json!(build);
            result["containmentPinEmbedded"] =
                json!(crate::windows_process_authority::bundled_service_pin().is_some());
            result["available"] = json!(true);
        }
    } else {
        let overview = host.read_child(
            "workspace_snapshot",
            json!({"workspaceId":host.files.workspace().id}),
        )?;
        let project = &overview["project"]["project"];
        result["project"] = json!({"platforms":project["platforms"],"packageManager":project["packageManager"],
            "confidence":project["confidence"],"detection":"workspace_manifests"});
    }
    Ok(result)
}

fn service(host: &McpHost, name: &str) -> Result<Value> {
    match name.trim().to_ascii_lowercase().as_str() {
        "lnwjud" | "mcp" => {
            let stopping = *host.store.update_shutdown.borrow();
            let paused = host.active_calls.paused.load(Ordering::Acquire);
            let calls = host.read_child(
                "live_logs_query",
                json!({
                    "workspaceId":host.files.workspace().id,"phase":"completed","limit":1
                }),
            )?;
            Ok(
                json!({"service":"lnwjud","version":env!("CARGO_PKG_VERSION"),
                "status":if stopping {"stopping"} else if paused {"paused"} else {"running"},
                "source":"current_native_mcp_host",
                "lastCompletion":calls["events"][0]["timestamp"]}),
            )
        }
        "lnwjudcontainment" => Ok(containment()),
        _ => Err(RuntimeError::Input(
            "Only lnwjud, mcp and LnwjudContainment can be inspected".into(),
        )),
    }
}

#[cfg(windows)]
fn containment() -> Value {
    let image = crate::windows_process_authority::Authority::open();
    let state = containment_service::query();
    let (service_state, running) = containment_service::describe(state);
    json!({"service":"LnwjudContainment","status":if image.is_ok() {"image_verified"} else {"image_unverified"},
        "serviceState":service_state,"running":running,"queryErrorCode":state.err(),
        "endpointReady":null,"imageVerified":image.is_ok(),
        "diagnosticCode":image.err().map(|e|e.code())})
}

#[cfg(not(windows))]
fn containment() -> Value {
    json!({"service":"LnwjudContainment","status":"unsupported_platform","available":false})
}
