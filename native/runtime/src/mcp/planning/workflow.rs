use super::*;
use crate::workflows;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Prepare {
    pub(super) workspace_id: Option<String>,
    template_id: String,
    #[serde(default)]
    inputs: Map<String, Value>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Start {
    pub(super) workspace_id: Option<String>,
    /// Use the full object returned by workflow_prepare, without editing it.
    draft: Map<String, Value>,
    idempotency_key: String,
}

pub(super) fn templates(host: &McpHost, _: Scope) -> Result<Value> {
    workflows::list(
        &host.store,
        workflows::WorkspaceArgs {
            workspace_id: workspace(host).to_owned(),
        },
    )
}

pub(super) fn prepare(host: &McpHost, input: Prepare) -> Result<Value> {
    workflows::prepare(
        &host.store,
        workflows::PrepareArgs {
            workspace_id: workspace(host).to_owned(),
            template_id: input.template_id,
            inputs: input.inputs,
        },
    )
}

pub(super) fn start(host: &McpHost, input: Start) -> Result<Value> {
    let key = checked(&input.idempotency_key, 128)?;
    let mut submitted = Value::Object(input.draft);
    if submitted["workspaceId"] != workspace(host) {
        return Err(RuntimeError::Denied(
            "Workflow draft is outside the active project".into(),
        ));
    }
    // Regenerate all steps, requirements and objectives. A caller-supplied digest
    // alone cannot authorize a changed draft or a now-unavailable template.
    let canonical = child(
        host,
        "workflow_prepare",
        json!({
            "templateId": submitted["templateId"],
            "inputs": submitted["inputs"],
        }),
    )?;
    if !submitted["preparedAt"].is_string() {
        return Err(invalid("A complete workflow draft is required"));
    }
    submitted["preparedAt"] = canonical["preparedAt"].clone();
    if submitted != canonical || canonical["readiness"] != "ready" {
        return Err(conflict(
            "Workflow draft was changed, is stale or has unmet requirements. Prepare it again",
        ));
    }
    let goal_key = format!(
        "workflow-{}",
        digest(&json!([workspace(host), host.actor, key]).to_string())
    );
    let mut goal = child(
        host,
        "run_goal",
        json!({
            "goalKey": goal_key,
            "objective": canonical["objective"],
            "plan":{"steps": canonical["steps"]},
            "acceptanceCriteria": canonical["acceptance"],
        }),
    )?;
    let id = goal["goalId"].as_str().ok_or(RuntimeError::Unavailable)?;
    let metadata = json!({
        "schemaVersion": canonical["schemaVersion"],
        "templateId": canonical["templateId"],
        "templateRevision": canonical["templateRevision"],
        "digest": canonical["digest"],
        "inputs": canonical["inputs"],
    });
    // run_goal is replay-safe. A retry can finish linking an unchanged draft
    // after interruption without resetting a goal that has progressed.
    let db = host.store.connection()?;
    let inserted = db.execute(
        "UPDATE goals SET workflow_json = ?1
         WHERE id = ?2 AND workspace_id = ?3 AND owner_client_id = ?4 AND revision = 0
           AND status = 'active' AND workflow_json IS NULL AND goal_key = ?5",
        params![
            metadata.to_string(),
            id,
            workspace(host),
            host.actor,
            goal_key
        ],
    )?;
    if inserted == 0 && goal["workflow"] != metadata {
        let stored: Option<String> = db.query_row(
            "SELECT workflow_json FROM goals WHERE id = ?1 AND workspace_id = ?2 AND owner_client_id = ?3",
            params![id, workspace(host), host.actor], |r| r.get(0),
        )?;
        if stored.as_deref().map(stored_json).transpose()?.as_ref() != Some(&metadata) {
            return Err(conflict("Workflow key is already in use by another draft"));
        }
    }
    goal["workflow"] = metadata.clone();
    Ok(json!({"goalId":goal["goalId"], "goal":goal, "workflow":metadata, "replayed":inserted==0}))
}
