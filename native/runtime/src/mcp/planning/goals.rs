use super::*;
use std::collections::{BTreeMap, HashSet};

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Step {
    id: String,
    title: String,
    #[serde(default)]
    status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
}

#[derive(Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Status {
    #[default]
    Pending,
    InProgress,
    Completed,
    Blocked,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Iteration {
    #[schemars(range(min = 1, max = 50))]
    max_iterations: u64,
    stop_on_no_new_evidence: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PlanUpdate {
    pub(super) workspace_id: Option<String>,
    goal_id: String,
    expected_revision: i64,
    expected_user_intent_revision: i64,
    steps: Vec<Step>,
    summary: String,
    next_action: Option<String>,
    /// Explicitly enable bounded iteration on a manual goal.
    iteration_policy: Option<Iteration>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Advance {
    pub(super) workspace_id: Option<String>,
    goal_id: String,
    expected_revision: i64,
    expected_user_intent_revision: i64,
    evidence_added: bool,
    next_action: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct EngineeringCheckpoint {
    #[serde(skip_serializing)]
    pub(super) workspace_id: Option<String>,
    goal_id: String,
    expected_revision: i64,
    expected_user_intent_revision: Option<i64>,
    current_phase: String,
    summary: String,
    next_action: String,
    #[serde(default)]
    step_updates: Vec<Map<String, Value>>,
    blockers: Option<Vec<String>>,
    #[serde(default)]
    evidence: Vec<Map<String, Value>>,
    resume_context: Option<Value>,
    active_task_ids: Option<Vec<String>>,
    tracked_tasks: Option<Vec<Map<String, Value>>>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Cancel {
    pub(super) workspace_id: Option<String>,
    goal_id: String,
    expected_revision: i64,
    expected_user_intent_revision: Option<i64>,
    summary: String,
    #[serde(default)]
    evidence: Vec<crate::goals::Evidence>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Recover {
    pub(super) workspace_id: Option<String>,
    goal_id: String,
    expected_revision: i64,
    expected_user_intent_revision: Option<i64>,
    reason: String,
    user_confirmed: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Reconcile {
    pub(super) workspace_id: Option<String>,
    goal_ids: Vec<String>,
    reason: String,
    summary: String,
    #[serde(default)]
    apply: bool,
    #[serde(default)]
    user_confirmed: bool,
    #[serde(default)]
    expected_revisions: BTreeMap<String, i64>,
}

pub(super) fn plan(host: &McpHost, input: Goal) -> Result<Value> {
    let g = goal(host, &input.goal_id)?;
    Ok(
        json!({"workspaceId":workspace(host),"goalId":g["goalId"],"revision":g["revision"],
        "userIntentRevision":g["userIntentRevision"],"status":g["status"],"plan":g["plan"],
        "acceptanceCriteria":g["acceptanceCriteria"],"iterationPolicy":g["iterationPolicy"],
        "completedSteps":g["completedSteps"],"pendingSteps":g["pendingSteps"],"blockers":g["blockers"],
        "nextAction":g["nextAction"]}),
    )
}

pub(super) fn result(host: &McpHost, input: Goal) -> Result<Value> {
    let g = goal(host, &input.goal_id)?;
    let mut result = crate::desktop_ext::task_result(
        &host.store,
        crate::desktop_ext::TaskResultArgs {
            workspace_id: workspace(host).to_owned(),
            goal_id: input.goal_id,
        },
    )?;
    if result["goalRevision"] != g["revision"] {
        return Err(conflict("Goal changed while its result was being read"));
    }
    result["acceptanceCriteria"] = g["acceptanceCriteria"].clone();
    result["evidence"] = if g["terminalEvidence"].is_null() {
        g["lastCheckpoint"]["evidence"].clone()
    } else {
        g["terminalEvidence"].clone()
    };
    result["terminalAt"] = g["terminalAt"].clone();
    Ok(result)
}

pub(super) fn pressure(host: &McpHost, input: Goal) -> Result<Value> {
    let g = goal(host, &input.goal_id)?;
    let size = |v: &Value| if v.is_null() { 0 } else { v.to_string().len() };
    let bytes = size(&g);
    let resume = size(&g["lastCheckpoint"]["resumeContext"]);
    let evidence = size(&g["lastCheckpoint"]["evidence"]);
    let recommendation = bytes >= 64 * 1024 || resume >= 32 * 1024;
    Ok(
        json!({"goalId":g["goalId"],"revision":g["revision"],"goalBytes":bytes,"resumeBytes":resume,
        "evidenceBytes":evidence,"unit":"serialized UTF-8 bytes","contextCapsuleId":g["currentContextCapsuleId"],
        "capsuleRecommended":recommendation,"thresholds":{"goalBytes":65536,"resumeBytes":32768}}),
    )
}

// Fetch the owned snapshot before taking the connection mutex. The native
// checkpoint operation repeats its owner, revision and policy checks inside
// the immediate transaction, so earlier writes roll back on a stale request.
pub(super) fn current(
    host: &McpHost,
    id: &str,
    revision: i64,
    intent: Option<i64>,
) -> Result<Value> {
    tool_allowed(&host.store, "checkpoint_goal")?;
    let g = goal(host, id)?;
    if g["revision"] != revision || intent.is_some_and(|i| g["userIntentRevision"] != i) {
        return Err(conflict(
            "Goal revision or user intent changed. Read the current goal",
        ));
    }
    Ok(g)
}

fn resume_context(db: &Connection, g: &Value) -> Result<Option<Value>> {
    let resume:Option<String>=db.query_row(
        "SELECT resume_context_json FROM goal_checkpoints WHERE goal_id=?1 AND resume_context_json IS NOT NULL
         ORDER BY revision DESC LIMIT 1",
        [g["goalId"].as_str().ok_or(RuntimeError::Unavailable)?],|r|r.get(0)
    ).optional()?;
    resume.as_deref().map(stored_json).transpose()
}

pub(super) fn checkpoint(
    db: &Connection,
    host: &McpHost,
    g: &Value,
    summary: &str,
    evidence: Value,
) -> Result<Value> {
    let id = g["goalId"].as_str().ok_or(RuntimeError::Unavailable)?;
    let args = json!({"goalId":id,"expectedRevision":g["revision"],
        "expectedUserIntentRevision":g["userIntentRevision"],"summary":checked(summary,8192)?,
        "currentPhase":g["currentPhase"],"nextAction":g["nextAction"].as_str().filter(|s|!s.trim().is_empty()).unwrap_or("Review the current goal"),
        "blockers":g["blockers"],"evidence":evidence,"resumeContext":resume_context(db,g)?});
    let request: CheckpointGoal =
        serde_json::from_value(args).map_err(|_| invalid("Invalid goal checkpoint"))?;
    Store::checkpoint_in_transaction(db, workspace(host), host.actor, request)
}

pub(super) fn update_plan(host: &McpHost, input: PlanUpdate) -> Result<Value> {
    let mut g = current(
        host,
        &input.goal_id,
        input.expected_revision,
        Some(input.expected_user_intent_revision),
    )?;
    if !g["engineering"].is_null() || !g["workflow"].is_null() {
        return Err(conflict(
            "Prepared workflows and engineering goals retain their required steps. Update step status with checkpoint_goal",
        ));
    }
    let mut seen = HashSet::new();
    if !(1..=128).contains(&input.steps.len()) {
        return Err(invalid("A plan needs 1 to 128 steps"));
    }
    for step in &input.steps {
        checked(&step.title, 512)?;
        if let Some(summary) = step.summary.as_deref() {
            checked(summary, 4096)?;
        }
        if step.id.len() > 128
            || !step
                .id
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            || !step
                .id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._:-".contains(&c))
            || !seen.insert(&step.id)
        {
            return Err(invalid("Each step needs a unique alphanumeric identifier"));
        }
    }
    let mut plan = json!({"steps":input.steps});
    for old in g["completedSteps"].as_array().into_iter().flatten() {
        let item = plan["steps"]
            .as_array_mut()
            .and_then(|rows| rows.iter_mut().find(|v| v["id"] == old["id"]));
        match item {
            Some(row) if row["status"] == "completed" && row["title"] == old["title"] => {
                *row = old.clone()
            }
            _ => {
                return Err(conflict(
                    "Plan changes must retain completed steps and their titles",
                ));
            }
        }
    }
    let plan = plan.to_string();
    if plan.len() > 128 * 1024 {
        return Err(RuntimeError::Limit("Plan exceeds 128 KiB".into()));
    }
    if let Some(next) = input.next_action {
        g["nextAction"] = json!(checked(&next, 4096)?);
    }
    let mut policy = g["iterationPolicy"].clone();
    if let Some(iter) = input.iteration_policy {
        let current = policy["currentIteration"].as_u64().unwrap_or(0);
        if !(1..=50).contains(&iter.max_iterations) || iter.max_iterations < current {
            return Err(invalid(
                "Choose an iteration limit up to 50 and at least the current iteration",
            ));
        }
        policy = json!({"mode":"iterate","currentIteration":current,"maxIterations":iter.max_iterations,
            "stopOnNoNewEvidence":iter.stop_on_no_new_evidence.unwrap_or(true)});
    }
    let mut db = host.store.connection()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute("UPDATE goals SET plan_json=?1,iteration_policy_json=?2 WHERE id=?3 AND workspace_id=?4 AND owner_client_id=?5 AND revision=?6 AND status='active'",
        params![plan,policy.to_string(),input.goal_id,workspace(host),host.actor,input.expected_revision])?;
    let updated = checkpoint(&tx, host, &g, &input.summary, json!([]))?;
    tx.commit()?;
    Ok(updated)
}

pub(super) fn engineering(host: &McpHost, input: EngineeringCheckpoint) -> Result<Value> {
    let g = current(
        host,
        &input.goal_id,
        input.expected_revision,
        input.expected_user_intent_revision,
    )?;
    if g["engineering"]["nativePolicyVersion"] != 1 {
        return Err(conflict(
            "Use an engineering goal prepared with the current native policy",
        ));
    }
    let mut raw = serde_json::to_value(input).map_err(|_| RuntimeError::Unavailable)?;
    if raw["blockers"].is_null() {
        raw["blockers"] = g["blockers"].clone();
    }
    if raw["resumeContext"].is_null() {
        raw["resumeContext"] = g["lastCheckpoint"]["resumeContext"].clone();
    }
    let request: CheckpointGoal = serde_json::from_value(raw)
        .map_err(|_| invalid("Invalid engineering checkpoint fields"))?;
    let mut updated = host
        .store
        .checkpoint_goal(workspace(host), host.actor, request)?;
    updated["readiness"] = crate::engineering::task_readiness(&updated, &updated["engineering"]);
    Ok(updated)
}

pub(super) fn advance(host: &McpHost, input: Advance) -> Result<Value> {
    let mut g = current(
        host,
        &input.goal_id,
        input.expected_revision,
        Some(input.expected_user_intent_revision),
    )?;
    let mut policy = g["iterationPolicy"].clone();
    if policy["mode"] != "iterate" {
        return Err(conflict(
            "Enable bounded iteration with update_goal_plan first",
        ));
    }
    let current = policy["currentIteration"]
        .as_u64()
        .ok_or(RuntimeError::Unavailable)?;
    let max = policy["maxIterations"]
        .as_u64()
        .ok_or(RuntimeError::Unavailable)?;
    let summary = if !input.evidence_added && policy["stopOnNoNewEvidence"] != false {
        policy["mode"] = json!("outcome");
        "Iteration stopped because there was no new evidence".to_owned()
    } else {
        if current >= max {
            return Err(conflict("Goal iteration limit reached"));
        }
        policy["currentIteration"] = json!(current + 1);
        g["currentPhase"] = json!(format!("iteration-{}", current + 1));
        format!("Advanced to iteration {} of {max}", current + 1)
    };
    g["nextAction"] = json!(checked(&input.next_action, 4096)?);
    let mut db = host.store.connection()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute("UPDATE goals SET iteration_policy_json=?1 WHERE id=?2 AND owner_client_id=?3 AND workspace_id=?4 AND revision=?5 AND status='active'",
        params![policy.to_string(),input.goal_id,host.actor,workspace(host),input.expected_revision])?;
    let updated = checkpoint(&tx, host, &g, &summary, json!([]))?;
    tx.commit()?;
    Ok(updated)
}

fn require_idle(db: &Connection, g: &Value) -> Result<()> {
    let id = g["goalId"].as_str().ok_or(RuntimeError::Unavailable)?;
    if !crate::jobs::active_for_goal(db, id)?.is_empty()
        || ["trackedTasks", "activeTaskIds"]
            .iter()
            .any(|key| g[*key].as_array().is_some_and(|a| !a.is_empty()))
    {
        return Err(conflict(
            "Resolve the goal's tracked tasks before changing its lifecycle",
        ));
    }
    if table_exists(db,"goal_scheduled_continuations")? && db.query_row(
        "SELECT EXISTS(SELECT 1 FROM goal_scheduled_continuations WHERE goal_id=?1 AND status IN
         ('prepared','scheduled','create_uncertain','reschedule_required','reschedule_failed','reschedule_uncertain',
          'cancel_required','cancel_failed','cancel_uncertain'))",[id],|row|row.get::<_,bool>(0))?{
        return Err(conflict("Resolve the live scheduled continuation before changing this goal"));
    }
    Ok(())
}

fn close(
    db: &Connection,
    host: &McpHost,
    g: &Value,
    summary: &str,
    evidence: Value,
) -> Result<Value> {
    require_idle(db, g)?;
    let mut changed = checkpoint(db, host, g, summary, evidence.clone())?;
    let stamp = now()?;
    let rows=db.execute("UPDATE goals SET status='cancelled',terminal_summary=?1,terminal_evidence_json=?2,terminal_at=?3
        WHERE id=?4 AND workspace_id=?5 AND owner_client_id=?6 AND revision=?7 AND status='active'",
        params![summary,evidence.to_string(),stamp,g["goalId"].as_str(),workspace(host),host.actor,changed["revision"].as_i64()])?;
    if rows != 1 {
        return Err(conflict("Goal changed before cancellation"));
    }
    changed["status"] = json!("cancelled");
    changed["terminalSummary"] = json!(summary);
    changed["terminalEvidence"] = evidence;
    changed["terminalAt"] = json!(stamp);
    Ok(changed)
}

pub(super) fn cancel(host: &McpHost, input: Cancel) -> Result<Value> {
    let g = current(
        host,
        &input.goal_id,
        input.expected_revision,
        input.expected_user_intent_revision,
    )?;
    let mut db = host.store.connection()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let changed = close(&tx, host, &g, &input.summary, json!(input.evidence))?;
    tx.commit()?;
    Ok(changed)
}

pub(super) fn recover(host: &McpHost, input: Recover) -> Result<Value> {
    if !input.user_confirmed {
        return Err(RuntimeError::Denied(
            "Recovery requires explicit confirmation".into(),
        ));
    }
    let g = current(
        host,
        &input.goal_id,
        input.expected_revision,
        input.expected_user_intent_revision,
    )?;
    if g["status"] != "blocked" {
        return Err(conflict("Only a blocked goal can be reopened"));
    }
    let mut db = host.store.connection()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_idle(&tx, &g)?;
    let rows=tx.execute("UPDATE goals SET status='active',terminal_summary=NULL,terminal_evidence_json=NULL,terminal_at=NULL
        WHERE id=?1 AND workspace_id=?2 AND owner_client_id=?3 AND revision=?4 AND status='blocked'",
        params![input.goal_id,workspace(host),host.actor,input.expected_revision])?;
    if rows != 1 {
        return Err(conflict("Goal changed before recovery"));
    }
    let result = checkpoint(&tx, host, &g, checked(&input.reason, 4096)?, json!([]))?;
    tx.commit()?;
    Ok(result)
}

pub(super) fn reconcile(host: &McpHost, input: Reconcile) -> Result<Value> {
    if !(1..=25).contains(&input.goal_ids.len())
        || input.goal_ids.iter().collect::<HashSet<_>>().len() != input.goal_ids.len()
    {
        return Err(invalid("Choose 1 to 25 distinct goal IDs"));
    }
    let summary = format!(
        "{} — {}",
        checked(&input.reason, 256)?,
        checked(&input.summary, 4096)?
    );
    tool_allowed(&host.store, "cancel_goal")?;
    tool_allowed(&host.store, "checkpoint_goal")?;
    let selected = input
        .goal_ids
        .iter()
        .map(|id| goal(host, id))
        .collect::<Result<Vec<_>>>()?;
    let mut db = host.store.connection()?;
    let tx = db.transaction_with_behavior(if input.apply {
        TransactionBehavior::Immediate
    } else {
        TransactionBehavior::Deferred
    })?;
    let mut results = Vec::new();
    let mut revisions = BTreeMap::new();
    for (id, g) in input.goal_ids.iter().zip(&selected) {
        let revision = g["revision"].as_i64().ok_or(RuntimeError::Unavailable)?;
        revisions.insert(id, revision);
        if input.apply {
            if !input.user_confirmed || input.expected_revisions.get(id) != Some(&revision) {
                return Err(conflict(
                    "Confirm the exact revisions returned by a reconciliation preview",
                ));
            }
            let updated = close(&tx, host, g, &summary, json!([]))?;
            results.push(
                json!({"goalId":id,"status":updated["status"],"revision":updated["revision"]}),
            );
        } else {
            let eligible = g["status"] == "active"
                && require_idle(&tx, g).is_ok()
                && (g["engineering"].is_null() || g["engineering"]["nativePolicyVersion"] == 1);
            results.push(
                json!({"goalId":id,"status":g["status"],"revision":revision,"canCancel":eligible}),
            );
        }
    }
    tx.commit()?;
    Ok(json!({"applied":input.apply,"goals":results,"expectedRevisions":revisions}))
}
