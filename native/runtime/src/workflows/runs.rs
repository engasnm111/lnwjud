//! Desktop jobs are separate from MCP workflow_start, which only creates a Goal.
use super::*;
use crate::{
    goals::{FinishGoal, FinishStatus},
    host::{ACTIVE_WORKSPACES, SELECTED_WORKSPACE},
    store::{setting_from, workspace_registration},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[path = "review.rs"]
mod review;

pub(crate) const OWNER: &str = "desktop-workflow";

pub(crate) struct Connections {
    pub review_with_codex: bool,
    pub local: Option<(String, String)>,
    pub tunnel: Option<String>,
    pub remote: Arc<crate::remote_mcp::RemoteMcp>,
}

pub(crate) fn prepare_schema(db: &Connection) -> Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS native_workflow_runs(
        goal_id TEXT PRIMARY KEY REFERENCES goals(id) ON DELETE RESTRICT,
        workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE RESTRICT,
        intent TEXT NOT NULL, binding TEXT NOT NULL, template TEXT NOT NULL,
        state TEXT NOT NULL CHECK(state IN ('queued','running','cancelling','publishing','completed','failed','cancelled','interrupted')),
        started_at TEXT NOT NULL, finished_at TEXT, result_json TEXT, message TEXT,
        UNIQUE(workspace_id,intent)
    );
    CREATE INDEX IF NOT EXISTS native_workflow_recent ON native_workflow_runs(workspace_id,started_at DESC);")?;
    Ok(())
}

fn conflict(message: &str) -> RuntimeError {
    RuntimeError::Conflict(message.into())
}
fn decode<T: serde::de::DeserializeOwned>(v: Value) -> Result<T> {
    serde_json::from_value(v).map_err(|_| RuntimeError::Input("Invalid workflow request".into()))
}

pub(super) fn selected(db: &Connection, workspace: &str) -> Result<Value> {
    let project = workspace_registration(db, workspace)?;
    let active: Vec<String> = setting_from(db, ACTIVE_WORKSPACES)?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if project.archived_at.is_some()
        || !active.iter().any(|id| id == workspace)
        || setting_from(db, SELECTED_WORKSPACE)?.as_deref() != Some(workspace)
    {
        return Err(RuntimeError::Denied(
            "Choose the active project before starting a workflow".into(),
        ));
    }
    let permissions = crate::mcp::workflow_permissions(db)?;
    if permissions["defaults"]["READ"] != "ALLOW" {
        return Err(RuntimeError::Denied(
            "This profile does not allow the required local reads".into(),
        ));
    }
    Ok(permissions)
}

pub(crate) fn prepare_desktop(store: &Store, args: PrepareArgs) -> Result<Value> {
    let policy = selected(&*store.connection()?, &args.workspace_id)?;
    let mut draft = prepare(store, args)?;
    let write = draft["templateId"] == "template-report";
    let denied = write && policy["defaults"]["WRITE"] == "DENY";
    draft["local"] = json!({
        "ready":!denied && draft["readiness"]=="ready",
        "reason":denied.then_some("The Desktop permission profile denies writing reports"),
        "writes":write,"permission":policy["defaults"][if write {"WRITE"} else {"READ"}],
        "policyDigest":hex::encode(Sha256::digest(policy.to_string().as_bytes())),
        "external":false,
    });
    Ok(draft)
}

fn recheck(store: &Store, workspace: &str, submitted: &Value) -> Result<()> {
    if submitted["workspaceId"] != workspace || !submitted["preparedAt"].is_string() {
        return Err(RuntimeError::Denied(
            "The workflow draft belongs to a different project".into(),
        ));
    }
    let mut expected = prepare_desktop(
        store,
        decode(json!({
            "workspaceId":workspace,"templateId":submitted["templateId"],"inputs":submitted["inputs"]
        }))?,
    )?;
    expected["preparedAt"] = submitted["preparedAt"].clone();
    if &expected != submitted {
        return Err(conflict(
            "Inputs or permissions changed. Prepare the workflow again.",
        ));
    }
    if expected["local"]["ready"] != true {
        return Err(RuntimeError::Denied(
            "Workflow requirements are not met".into(),
        ));
    }
    Ok(())
}

pub(crate) fn get(store: &Store, workspace: &str, id: Option<&str>) -> Result<Value> {
    let db = store.connection()?;
    workspace_registration(&db, workspace)?;
    let row=db.query_row("SELECT r.goal_id,r.template,r.state,r.started_at,r.finished_at,r.result_json,r.message,g.revision
        FROM native_workflow_runs r JOIN goals g ON g.id=r.goal_id AND g.workspace_id=r.workspace_id
        WHERE r.workspace_id=?1 AND (?2 IS NULL OR r.goal_id=?2) AND g.owner_client_id=?3
        ORDER BY r.finished_at IS NULL DESC,r.rowid DESC LIMIT 1",params![workspace,id,OWNER],|row|{
        let id:String=row.get(0)?;
        let state:String=row.get(2)?;
        let result:Option<String>=row.get(5)?;
        Ok(json!({"workspaceId":workspace,"runId":id,"goalId":id,"templateId":row.get::<_,String>(1)?,
            "state":state,"startedAt":row.get::<_,String>(3)?,"finishedAt":row.get::<_,Option<String>>(4)?,
            "result":result.and_then(|s|serde_json::from_str::<Value>(&s).ok()),"message":row.get::<_,Option<String>>(6)?,
            "goalRevision":row.get::<_,i64>(7)?,"canCancel":matches!(state.as_str(),"queued"|"running")}))
    }).optional()?;
    match row {
        Some(v) => Ok(v),
        None if id.is_none() => Ok(Value::Null),
        None => Err(RuntimeError::NotFound("Workflow run not found".into())),
    }
}

pub(crate) fn cancel(store: &Store, workspace: &str, id: &str, confirmed: bool) -> Result<Value> {
    if !confirmed {
        return Err(RuntimeError::Denied(
            "Confirm the workflow cancellation".into(),
        ));
    }
    let db = store.connection()?;
    workspace_registration(&db, workspace)?;
    request_stop(&db, workspace, id)?;
    drop(db);
    get(store, workspace, Some(id))
}

pub(crate) fn request_stop(db: &Connection, workspace: &str, id: &str) -> Result<bool> {
    let changed=db.execute("UPDATE native_workflow_runs SET state='cancelling' WHERE workspace_id=?1 AND goal_id=?2
        AND state IN ('queued','running') AND EXISTS(SELECT 1 FROM goals WHERE workspace_id=?1 AND id=?2 AND owner_client_id=?3 AND status='active')",
        params![workspace,id,OWNER])?;
    Ok(changed == 1)
}

fn checkpoint(
    db: &Connection,
    workspace: &str,
    id: &str,
    phase: &str,
    summary: &str,
    steps: Value,
    finished: bool,
) -> Result<i64> {
    let rev: i64 = db.query_row("SELECT revision FROM goals WHERE id=?1", [id], |r| r.get(0))?;
    let tasks = if finished {
        json!([])
    } else {
        json!([{"provider":"process","taskId":id,"role":"blocking_job","cancelWithGoal":true}])
    };
    let updated = Store::checkpoint_in_transaction(
        db,
        workspace,
        OWNER,
        decode(json!({
            "goalId":id,"expectedRevision":rev,"currentPhase":phase,"summary":summary,
            "nextAction":if finished {"Review the observed workflow result"}else{"Wait for the local workflow worker"},
            "stepUpdates":steps,"trackedTasks":tasks,
            "resumeContext":{"runId":id,"workspaceId":workspace,"phase":phase,"summary":summary}
        }))?,
    )?;
    updated["revision"]
        .as_i64()
        .ok_or(RuntimeError::Unavailable)
}

pub(crate) fn start(
    store: &Arc<Store>,
    owner: Arc<std::fs::File>,
    workspace: &str,
    draft: Value,
    key: &str,
    confirmed: bool,
    connections: Connections,
) -> Result<Value> {
    if !confirmed {
        return Err(RuntimeError::Denied(
            "Confirm the workflow and its effects".into(),
        ));
    }
    if key.trim().is_empty() || key.len() > 128 {
        return Err(RuntimeError::Input("Invalid workflow key".into()));
    }
    if connections.review_with_codex && draft["templateId"] != "code-review" {
        return Err(RuntimeError::Input(
            "Optional Codex review requires a code review draft".into(),
        ));
    }
    let mut digest = Sha256::new();
    digest.update(draft.to_string().as_bytes());
    if connections.review_with_codex {
        digest.update(b"\0codex-review-v1");
    }
    let binding = hex::encode(digest.finalize());
    let existing = store
        .connection()?
        .query_row(
            "SELECT goal_id,binding FROM native_workflow_runs WHERE workspace_id=?1 AND intent=?2",
            params![workspace, key],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    if let Some((id, original)) = existing {
        if original != binding {
            return Err(conflict("Workflow key belongs to another draft"));
        }
        return get(store, workspace, Some(&id));
    }
    let permit = store.enter_mutation(workspace)?;
    recheck(store, workspace, &draft)?;
    let mut db = store.connection()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check_policy(&tx, workspace, &draft)?;
    let goal = Store::run_in_transaction(
        &tx,
        workspace,
        OWNER,
        decode(json!({
            "goalKey":format!("desktop-{}",hex::encode(Sha256::digest(key.as_bytes()))),
            "objective":draft["objective"],"plan":{"steps":draft["steps"]},"acceptanceCriteria":draft["acceptance"],
            "scheduledContinuation":"off"
        }))?,
        None,
    )?;
    let id = goal["goalId"]
        .as_str()
        .ok_or(RuntimeError::Unavailable)?
        .to_owned();
    let metadata = json!({"schemaVersion":1,"templateId":draft["templateId"],"templateRevision":draft["templateRevision"],
        "inputs":draft["inputs"],"digest":draft["digest"]});
    tx.execute(
        "UPDATE goals SET workflow_json=?1 WHERE id=?2",
        params![metadata.to_string(), id],
    )?;
    tx.execute("INSERT INTO native_workflow_runs(goal_id,workspace_id,intent,binding,template,state,started_at)
        VALUES(?1,?2,?3,?4,?5,'queued',?6)",params![id,workspace,key,binding,draft["templateId"].as_str(),now()])?;
    checkpoint(
        &tx,
        workspace,
        &id,
        "queued",
        "Draft and permissions verified",
        json!([{"stepId":"inspect","status":"completed"}]),
        false,
    )?;
    tx.commit()?;
    drop(db);
    let job = Job {
        store: store.clone(),
        workspace: workspace.into(),
        id: id.clone(),
        draft,
        start: Instant::now(),
    };
    tokio::task::spawn_blocking(move || {
        let (_guard, _profile) = (permit, owner);
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.execute(connections)))
                .unwrap_or(Err(RuntimeError::Unavailable));
        if let Err(error) = settle(&job.store, &job.workspace, &job.id, result, false) {
            eprintln!("Workflow result could not be recorded ({})", error.code());
        }
    });
    get(store, workspace, Some(&id))
}

pub(super) struct Job {
    store: Arc<Store>,
    workspace: String,
    id: String,
    draft: Value,
    start: Instant,
}
fn check_policy(db: &Connection, workspace: &str, draft: &Value) -> Result<()> {
    let policy = selected(db, workspace)?;
    if draft["local"]["policyDigest"] != hex::encode(Sha256::digest(policy.to_string().as_bytes()))
    {
        return Err(conflict("Workflow permissions changed"));
    }
    Ok(())
}
impl Job {
    pub(super) fn check(&self) -> Result<()> {
        let db = self.store.connection()?;
        check_policy(&db, &self.workspace, &self.draft)?;
        let state: String = db.query_row(
            "SELECT state FROM native_workflow_runs WHERE goal_id=?1",
            [&self.id],
            |r| r.get(0),
        )?;
        if state == "cancelling" {
            return Err(conflict("Cancellation requested"));
        }
        if self.start.elapsed() > Duration::from_secs(120) {
            return Err(conflict("Local workflow timed out"));
        }
        Ok(())
    }
    pub(super) fn publish(&self, persist: impl FnOnce() -> Result<()>) -> Result<()> {
        self.check()?;
        recheck(&self.store, &self.workspace, &self.draft)?;
        // Hold the policy and cancellation decision through the single no-clobber rename.
        let mut db = self.store.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_policy(&tx, &self.workspace, &self.draft)?;
        if self.start.elapsed() > Duration::from_secs(120) ||
            tx.execute("UPDATE native_workflow_runs SET state='publishing' WHERE goal_id=?1 AND state='running'",[&self.id])? != 1 {
            return Err(conflict("Workflow stopped before publication"))
        }
        persist()?;
        tx.commit()?;
        Ok(())
    }
    fn execute(&self, connections: Connections) -> Result<Value> {
        {
            let mut db = self.store.connection()?;
            let tx = db.transaction()?;
            if tx.execute("UPDATE native_workflow_runs SET state='running' WHERE goal_id=?1 AND state='queued'",[&self.id])?!=1{
                return Err(conflict("Workflow cancelled before execution"))
            }
            checkpoint(
                &tx,
                &self.workspace,
                &self.id,
                "running",
                "Executing local checks",
                json!([{"stepId":"execute","status":"in_progress"}]),
                false,
            )?;
            tx.commit()?;
        }
        self.check()?;
        recheck(&self.store, &self.workspace, &self.draft)?;
        let observation = crate::audit::begin(
            &self.store,
            &self.workspace,
            "desktop_workflow",
            &self.id,
            Some(&self.id),
            &Map::new(),
            &self.id,
            "unknown",
        )?;
        let with_review = connections.review_with_codex;
        let result = match self.draft["templateId"].as_str() {
            Some("data-audit" | "template-report") => data::execute(self, &self.draft),
            Some("connection-check") => tokio::runtime::Handle::current()
                .block_on(analysis::connection(&self.store, &self.draft, connections)),
            _ => analysis::execute(&self.store, &self.draft),
        }
        .and_then(|mut result| {
            if self.draft["templateId"] != "template-report" {
                self.check()?;
                recheck(&self.store, &self.workspace, &self.draft)?;
            }
            if with_review {
                tokio::runtime::Handle::current().block_on(review::run(self, &mut result));
                self.check()?;
                recheck(&self.store, &self.workspace, &self.draft)?;
            }
            result["elapsedMs"] = json!(self.start.elapsed().as_millis());
            result["observedAt"] = json!(now());
            Ok(result)
        });
        let _ = crate::audit::finish(
            &self.store,
            &observation,
            &self.workspace,
            "desktop_workflow",
            &self.id,
            Some(&self.id),
            &result,
        );
        result
    }
}

fn settle(
    store: &Store,
    workspace: &str,
    id: &str,
    result: Result<Value>,
    interrupted: bool,
) -> Result<()> {
    let mut db = store.connection()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let state:String=tx.query_row("SELECT state FROM native_workflow_runs WHERE goal_id=?1 AND workspace_id=?2 AND finished_at IS NULL",params![id,workspace],|r|r.get(0))?;
    tx.execute(
        "DELETE FROM native_approvals WHERE workspace_id=?1 AND actor=?2 AND action='delegate'",
        params![workspace, review::actor(id)],
    )?;
    let (state, terminal, message, report) = if interrupted {
        (
            "interrupted",
            FinishStatus::Failed,
            "The previous worker stopped. Check any output before starting a new run.".to_string(),
            None,
        )
    } else if state == "cancelling" {
        (
            "cancelled",
            FinishStatus::Cancelled,
            "Workflow stopped before publication".to_string(),
            None,
        )
    } else {
        match result {
            Ok(v) => (
                "completed",
                FinishStatus::Completed,
                v["summary"]
                    .as_str()
                    .unwrap_or("Local checks finished")
                    .to_owned(),
                Some(v),
            ),
            Err(e) => ("failed", FinishStatus::Failed, e.to_string(), None),
        }
    };
    let steps = if report.is_some() {
        json!([{"stepId":"execute","status":"completed"},{"stepId":"report","status":"completed"}])
    } else {
        json!([{"stepId":"execute","status":"blocked","summary":message}])
    };
    let mut revision = checkpoint(&tx, workspace, id, state, &message, steps, true)?;
    if let Some(report) = &report {
        let hash = hex::encode(Sha256::digest(report.to_string().as_bytes()));
        let accepted = Store::acceptance_in_transaction(
            &tx,
            workspace,
            OWNER,
            decode(json!({
                "goalId":id,"expectedRevision":revision,"updates":[{"criterionId":"verified","status":"completed","evidence":[{"kind":"hash","value":hash}]}]
            }))?,
        )?;
        revision = accepted["revision"]
            .as_i64()
            .ok_or(RuntimeError::Unavailable)?;
    }
    Store::finish_in_transaction(
        &tx,
        workspace,
        OWNER,
        FinishGoal {
            workspace_id: Some(workspace.to_owned()),
            goal_id: id.into(),
            expected_revision: revision,
            expected_user_intent_revision: Some(0),
            status: terminal,
            summary: message.clone(),
            evidence: vec![],
        },
    )?;
    // A failed or interrupted optional review must not discard the completed local findings.
    let report = if report.is_none() {
        let local: Option<String> = tx.query_row(
            "SELECT result_json FROM native_workflow_runs WHERE goal_id=?1",
            [id],
            |r| r.get(0),
        )?;
        local
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .map(|mut value| {
                value["aiReview"] = json!({"provider":"Codex CLI","status":state});
                value
            })
    } else {
        report
    };
    tx.execute("UPDATE native_workflow_runs SET state=?1,finished_at=?2,result_json=?3,message=?4 WHERE goal_id=?5",
        params![state,now(),report.map(|v|v.to_string()),message,id])?;
    tx.commit()?;
    Ok(())
}

// Only the exclusive ProfileHost owner can reconcile a previous process.
// Reopening the store for a read or an attached client never replays a job.
pub(crate) fn recover(store: &Store) -> Result<()> {
    let pending = {
        let db = store.connection()?;
        let mut stmt = db.prepare(
            "SELECT workspace_id,goal_id FROM native_workflow_runs WHERE finished_at IS NULL",
        )?;
        stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (workspace, id) in pending {
        settle(store, &workspace, &id, Err(RuntimeError::Unavailable), true)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "run_tests.rs"]
mod tests;
