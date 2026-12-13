use super::*;
use crate::{files::WorkspaceFiles, mcp::set_tool_availability, store::Store};

fn call(host: &McpHost, name: &str, value: Value) -> Result<Value> {
    let input = value.as_object().unwrap().clone();
    let (host, policy) = host.admit(name, &input)?;
    host.call(name, input, &policy)
}

fn fixture(profile: &Path, root: &Path) -> Result<McpHost> {
    let store = Store::open(profile)?;
    let workspace = store.register_workspace(root)?;
    Ok(McpHost::new(
        WorkspaceFiles::open(workspace)?,
        store,
        "desktop-mcp-http",
    ))
}

#[test]
fn event_queries_are_project_scoped_and_watchers_do_not_leak_session_details() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let root = tempfile::tempdir()?;
    let host = fixture(profile.path(), root.path())?;
    let id = &host.files.workspace().id;
    let record = |workspace: &str, name: &str, code: &'static str| {
        let call_id = uuid::Uuid::new_v4().to_string();
        host.store
            .activity
            .begin(workspace, name, &call_id, "private-session")
            .finish(code);
        call_id
    };
    record("other", "read_file", "FAILED");
    let completed = record(id, "read_file", "SUCCESS");
    let failed = record(id, "workspace_info", "INVALID_INPUT");
    let summary = call(&host, "event_log_context", json!({}))?;
    assert_eq!(summary["returned"], 2);
    assert_eq!(summary["resultCounts"]["SUCCESS"], 1);
    assert!(!summary.to_string().contains("private-session"));
    let trace = call(&host, "crash_trace", json!({}))?;
    assert_eq!(trace["events"][0]["callId"], failed);
    assert_eq!(trace["returned"], 1);
    assert_eq!(trace["systemCrashDataAvailable"], false);
    let watch = call(
        &host,
        "event_watch",
        json!({
            "provider":"lnwjud","toolName":"read_file","since":"2000-01-01T00:00:00Z","waitMs":0
        }),
    )?;
    assert_eq!(watch["returned"], 1);
    assert_eq!(watch["events"][0]["callId"], completed);
    assert_eq!(watch["timedOut"], false);
    assert_eq!(
        call(&host, "event_watch", json!({"waitMs":0}))?["timedOut"],
        true
    );
    assert_eq!(
        call(&host, "event_watch", json!({"dryRun":true}))?["executed"],
        false
    );
    assert!(call(&host, "event_watch", json!({"waitMs":2001})).is_err());
    assert!(call(&host, "event_log_context", json!({"provider":"system"})).is_err());
    assert!(call(&host, "event_log_context", json!({"since":"yesterday"})).is_err());
    assert!(call(&host, "event_log_context", json!({"workspaceId":"other"})).is_err());
    set_tool_availability(&host.store, "live_logs_query", Some(false))?;
    for name in ["event_log_context", "event_watch", "crash_trace"] {
        assert_eq!(
            call(&host, name, json!({})).unwrap_err().code(),
            "PERMISSION_DENIED"
        );
    }
    Ok(())
}

#[test]
fn nested_diagnostics_stay_in_the_selected_active_project() -> Result<()> {
    use crate::{
        host::{ACTIVE_WORKSPACES, SELECTED_WORKSPACE},
        store::write_setting,
    };

    let profile = tempfile::tempdir()?;
    let primary = tempfile::tempdir()?;
    let secondary = tempfile::tempdir()?;
    let host = fixture(profile.path(), primary.path())?.with_active_projects();
    let first = &host.files.workspace().id;
    let second = host.store.register_workspace(secondary.path())?.id;
    let select = |ids: Value| -> Result<()> {
        let database = host.store.connection()?;
        write_setting(&database, SELECTED_WORKSPACE, first)?;
        write_setting(&database, ACTIVE_WORKSPACES, &ids.to_string())
    };
    select(json!([first, second]))?;
    std::fs::write(secondary.path().join("package.json"), "{}")?;
    let request = json!({"workspaceId":second});
    let runtime = call(&host, "installed_runtime_context", request.clone())?;
    assert_eq!(runtime["workspaceId"], second);
    assert_eq!(runtime["project"]["packageManager"], "npm");
    #[cfg(windows)]
    assert_eq!(
        call(&host, "windows_environment", request.clone())?["workspaceId"],
        second
    );
    assert_eq!(
        call(&host, "installed_runtime_context", json!({}))?["workspaceId"],
        *first
    );

    let (scoped, _) = host.admit("installed_runtime_context", request.as_object().unwrap())?;
    let denied = |name: &str, args| {
        assert_eq!(
            scoped.read_child(name, args).unwrap_err().code(),
            "PERMISSION_DENIED"
        );
    };
    denied("workspace_info", json!({"workspaceId":first}));
    // macOS temporary paths can use /var while registration records /private/var.
    let other_project = host.files.workspace().real_root_path.join("note.txt");
    denied("read_file", json!({"path":other_project}));
    let outside = dunce::canonicalize(profile.path())?.join("note.txt");
    assert_eq!(
        scoped
            .read_child("read_file", json!({"path":outside}))
            .unwrap_err()
            .code(),
        "PATH_OUTSIDE_WORKSPACE"
    );
    set_tool_availability(&host.store, "system_info", Some(false))?;
    denied("system_info", json!({}));
    set_tool_availability(&host.store, "system_info", None)?;
    select(json!([first]))?;
    denied("system_info", json!({}));
    Ok(())
}

#[test]
fn containment_does_not_infer_readiness_from_registration_or_service_state() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let root = tempfile::tempdir()?;
    let host = fixture(profile.path(), root.path())?;
    let result = call(
        &host,
        "service_context",
        json!({"service":"LnwjudContainment"}),
    )?;
    #[cfg(windows)]
    {
        assert_eq!(result.get("endpointReady"), Some(&Value::Null));
        assert_eq!(
            result["imageVerified"],
            result["status"] == "image_verified"
        );
        let expected = match result["serviceState"].as_str().unwrap() {
            "running" => json!(true),
            "stopped" | "paused" | "not_installed" => json!(false),
            "unknown" => Value::Null,
            state if state.ends_with("_pending") => Value::Null,
            state => panic!("Unexpected service state {state}"),
        };
        assert_eq!(result.get("running"), Some(&expected));
    }
    #[cfg(not(windows))]
    assert_eq!(result["status"], "unsupported_platform");
    Ok(())
}

#[test]
fn host_diagnostics_restrict_target_and_process_disclosure() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let root = tempfile::tempdir()?;
    let host = fixture(profile.path(), root.path())?;
    let runtime = call(&host, "installed_runtime_context", json!({}))?;
    assert_eq!(runtime["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(runtime["sqliteVersion"], rusqlite::version());
    assert!(runtime["sizeBytes"].as_u64().unwrap() > 0);
    assert!(
        !runtime
            .to_string()
            .contains(profile.path().to_string_lossy().as_ref())
    );
    assert_eq!(
        tools().iter().any(|t| t.name == "windows_environment"),
        cfg!(windows)
    );
    assert_eq!(permission("windows_environment").is_some(), cfg!(windows));
    #[cfg(windows)]
    assert_eq!(
        call(&host, "windows_environment", json!({}))?["available"],
        true
    );
    assert_eq!(
        call(&host, "service_context", json!({"service":"lnwjud"}))?["status"],
        "running"
    );
    assert!(call(&host, "service_context", json!({"name":"all"})).is_err());
    assert_eq!(call(&host, "process_context", json!({}))?["total"], 0);
    assert!(call(&host, "process_context", json!({"topCount":101})).is_err());
    set_tool_availability(&host.store, "process_list", Some(false))?;
    assert_eq!(
        call(&host, "process_context", json!({}))
            .unwrap_err()
            .code(),
        "PERMISSION_DENIED"
    );
    Ok(())
}
