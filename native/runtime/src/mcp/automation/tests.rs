use super::*;
use crate::{
    files::WorkspaceFiles,
    store::{Store, write_setting},
};

fn invoke_scoped(host: &McpHost, name: &str, args: Value) -> Result<Value> {
    let input = args.as_object().unwrap().clone();
    let (host, policy) = host.admit(name, &input)?;
    host.call(name, input, &policy)
}

fn fixture() -> Result<(tempfile::TempDir, tempfile::TempDir, McpHost, Value)> {
    let profile = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let store = Store::open(profile.path())?;
    {
        let db = store.connection()?;
        write_setting(&db, "permission_profile", "full")?;
    }
    let project = store.register_workspace(workspace.path())?;
    let host = McpHost::new(WorkspaceFiles::open(project)?, store, "desktop-mcp-http");
    let goal = invoke_scoped(
        &host,
        "run_goal",
        json!({"goalKey":"automation","objective":"Observe an isolated project","scheduledContinuation":"off"}),
    )?;
    let run = invoke_scoped(
        &host,
        "automation_create",
        json!({"goalId":goal["goalId"],
        "plan":{"name":"Inspect","steps":[{"id":"project","tool":"workspace_info","input":{}}]}}),
    )?;
    Ok((profile, workspace, host, run))
}

#[test]
fn pause_invalidates_an_inflight_result_and_persists_across_connections() -> Result<()> {
    let (_p, _w, host, record) = fixture()?;
    let id = record["runId"].as_str().unwrap();
    let mut in_flight = state::load(&host, id)?;
    in_flight.transition(
        &host,
        Status::Running,
        "step_started",
        json!({"stepId":"project"}),
    )?;
    let pause = invoke_scoped(
        &host,
        "automation_control",
        json!({
            "runId":id,"goalId":record["goalId"],"expectedRevision":1,"action":"pause"
        }),
    )?;
    assert_eq!(pause["status"], "paused");
    assert!(matches!(
        in_flight.transition(&host, Status::Completing, "step_completed", json!({})),
        Err(RuntimeError::Conflict(_))
    ));
    let fresh = host.clone().with_new_session();
    let persisted = invoke_scoped(&fresh, "automation_status", json!({"runId":id}))?;
    assert_eq!(persisted["completedSteps"], 0);
    assert_eq!(persisted["status"], "paused");
    let mut other = fresh;
    other.actor = "another-client";
    assert!(invoke_scoped(&other, "automation_events", json!({"runId":id})).is_err());
    Ok(())
}

#[test]
fn disabled_step_blocks_a_previously_valid_plan() -> Result<()> {
    let (_p, _w, host, record) = fixture()?;
    crate::mcp::set_tool_availability(&host.store, "workspace_info", Some(false))?;
    assert!(
        invoke_scoped(
            &host,
            "automation_run",
            json!({
                "runId":record["runId"],"goalId":record["goalId"],"expectedRevision":0
            })
        )
        .is_err()
    );
    let status = invoke_scoped(&host, "automation_status", json!({"runId":record["runId"]}))?;
    assert_eq!(status["status"], "blocked");
    assert_eq!(status["completedSteps"], 0);
    Ok(())
}
