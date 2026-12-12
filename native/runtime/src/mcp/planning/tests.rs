use super::*;
use crate::files::WorkspaceFiles;
use std::sync::Arc;

fn fixture() -> Result<(tempfile::TempDir, tempfile::TempDir, McpHost)> {
    let profile = tempfile::tempdir()?;
    let project = tempfile::tempdir()?;
    let store = Arc::new(Store::open(profile.path())?);
    let registered = store.register_workspace(project.path())?;
    let host = McpHost::new(WorkspaceFiles::open(registered)?, store, "desktop-mcp-http");
    Ok((profile, project, host))
}

fn call(host: &McpHost, name: &str, input: Value) -> Result<Value> {
    let args = input.as_object().unwrap().clone();
    let (scoped, policy) = host.admit(name, &args)?;
    scoped.call(name, args, &policy)
}

#[test]
fn handoffs_are_scoped_and_resume_after_reconnection() -> Result<()> {
    let (_p, _w, host) = fixture()?;
    let saved = call(
        &host,
        "session_checkpoint",
        json!({"summary":"test","resumeContext":{"step":2}}),
    )?;
    let fresh = host.clone().with_new_session();
    let got = call(
        &fresh,
        "session_resume",
        json!({"checkpointId":saved["id"]}),
    )?;
    assert_eq!(got["checkpoints"][0]["resumeContext"]["step"], 2);
    assert_eq!(
        call(&fresh, "session_context", json!({}))?["checkpoints"],
        json!([])
    );
    let mut other = fresh;
    other.actor = "another-client";
    assert!(
        call(
            &other,
            "session_resume",
            json!({"checkpointId":saved["id"]})
        )
        .is_err()
    );
    assert!(
        call(
            &host,
            "session_history",
            json!({"workspaceId":"not-authorized"})
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn workflow_rejects_modified_draft_and_starts_once() -> Result<()> {
    let (_p, _w, host) = fixture()?;
    let draft = call(
        &host,
        "workflow_prepare",
        json!({"templateId":"project-check","inputs":{"projectPath":".","focus":"general"}}),
    )?;
    let input = json!({"draft":draft,"idempotencyKey":"verify"});
    let mut changed = input.clone();
    changed["draft"]["steps"][0]["title"] = json!("forged");
    assert!(call(&host, "workflow_start", changed).is_err());
    let started = call(&host, "workflow_start", input.clone())?;
    let replay = call(&host, "workflow_start", input)?;
    assert_eq!(started["goalId"], replay["goalId"]);
    assert_eq!(replay["replayed"], true);
    Ok(())
}

#[test]
fn task_alias_cannot_bypass_disabled_process_tools() -> Result<()> {
    let (_p, _w, host) = fixture()?;
    crate::mcp::set_tool_availability(&host.store, "process_list", Some(false))?;
    assert!(call(&host, "task_list", json!({})).is_err());
    Ok(())
}

fn start(host: &McpHost, key: &str) -> Result<Value> {
    call(
        host,
        "run_goal",
        json!({"goalKey":key, "objective":"Test planning", "scheduledContinuation":"off"}),
    )
}

#[test]
fn stale_batch_rolls_back_and_cannot_cancel_live_tasks() -> Result<()> {
    let (_p, _w, host) = fixture()?;
    let one = start(&host, "first")?;
    let two = start(&host, "second")?;
    let review =
        json!({"goalIds":[one["goalId"], two["goalId"]],"reason":"abandoned","summary":"Review"});
    let preview = call(&host, "reconcile_goals", review.clone())?;
    assert_eq!(preview["goals"][0]["canCancel"], true);
    let updated = call(
        &host,
        "checkpoint_goal",
        json!({
            "goalId":two["goalId"],"expectedRevision":two["revision"],
            "currentPhase":"running","summary":"Active task","nextAction":"Read the result",
            "trackedTasks":[{"taskId":"check","provider":"process","role":"blocking_job","cancelWithGoal":false}]
        }),
    )?;
    let mut apply = review;
    apply["apply"] = json!(true);
    apply["userConfirmed"] = json!(true);
    apply["expectedRevisions"] = preview["expectedRevisions"].clone();
    assert!(matches!(
        call(&host, "reconcile_goals", apply.clone()),
        Err(RuntimeError::Conflict(_))
    ));
    apply["expectedRevisions"][two["goalId"].as_str().unwrap()] = updated["revision"].clone();
    assert!(matches!(
        call(&host, "reconcile_goals", apply),
        Err(RuntimeError::Conflict(_))
    ));
    let live = goal(&host, one["goalId"].as_str().unwrap())?;
    assert_eq!(live["revision"], one["revision"]);
    assert_eq!(live["status"], "active");
    Ok(())
}

#[test]
fn writing_a_capsule_requires_authorized_source_reads() -> Result<()> {
    let (_p, _w, host) = fixture()?;
    let initial = start(&host, "capsule")?;
    let publish = json!({"goalId":initial["goalId"],"expectedRevision":initial["revision"],
        "expectedUserIntentRevision":initial["userIntentRevision"],"decisions":["Keep scoped"]});
    let created = call(&host, "create_context_capsule", publish.clone())?;
    let mut foreign = host.clone();
    foreign.actor = "different-client";
    assert!(
        call(
            &foreign,
            "get_context_capsule",
            json!({"capsuleId":created["capsule"]["id"]})
        )
        .is_err()
    );
    {
        let db = host.store.connection()?;
        crate::store::write_setting(&db, "permission_profile", "custom")?;
        crate::store::write_setting(
            &db,
            "custom_permission_profile",
            r#"{"read":"DENY","write":"ALLOW"}"#,
        )?;
    }
    let mut retry = publish;
    retry["expectedRevision"] = created["goal"]["revision"].clone();
    assert!(matches!(
        call(&host, "create_context_capsule", retry),
        Err(RuntimeError::Denied(_))
    ));
    Ok(())
}
