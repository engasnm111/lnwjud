use super::*;
use rusqlite::{Connection, TransactionBehavior, params};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

const SCHEMA:&str="
CREATE TABLE IF NOT EXISTS native_read_automations (
    run_id TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL,
    owner TEXT NOT NULL,
    goal_id TEXT NOT NULL REFERENCES goals(id) ON DELETE CASCADE,
    intent_revision INTEGER NOT NULL,
    plan_json TEXT NOT NULL,
    status TEXT NOT NULL,
    revision INTEGER NOT NULL,
    next_step INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS native_read_automations_owner ON native_read_automations(workspace_id,owner,goal_id);
CREATE TABLE IF NOT EXISTS native_read_automation_events (
    run_id TEXT NOT NULL REFERENCES native_read_automations(run_id) ON DELETE CASCADE,
    sequence INTEGER NOT NULL,
    kind TEXT NOT NULL,
    payload TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (run_id,sequence)
);";

#[derive(Deserialize, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(super) enum Status {
    Active,
    Running,
    Paused,
    Blocked,
    Completing,
    Completed,
    Cancelled,
}

pub(super) struct Run {
    id: String,
    workspace_id: String,
    goal_id: String,
    intent_revision: i64,
    pub(super) plan: Plan,
    pub(super) status: Status,
    pub(super) next_step: usize,
    revision: u32,
    created: String,
    updated: String,
}

fn timestamp() -> Result<String> {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(|_| RuntimeError::Unavailable)
}

fn missing() -> RuntimeError {
    RuntimeError::NotFound("Automation is unavailable in this workspace".into())
}

fn verify_goal(db: &Connection, host: &McpHost, id: &str, intent: i64) -> Result<()> {
    let live: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM goals WHERE id=?1 AND workspace_id=?2 AND owner_client_id=?3
         AND user_intent_revision=?4 AND status='active')",
        params![id, workspace(host), host.actor, intent],
        |r| r.get(0),
    )?;
    if !live {
        return Err(conflict(
            "The goal changed or stopped. Cancel this run and create a fresh plan",
        ));
    }
    Ok(())
}

pub(super) fn create(host: &McpHost, input: Create, intent: i64) -> Result<Run> {
    let stamp = timestamp()?;
    let run = Run {
        id: Uuid::new_v4().to_string(),
        workspace_id: workspace(host).to_owned(),
        goal_id: input.goal_id,
        intent_revision: intent,
        plan: input.plan,
        status: Status::Active,
        next_step: 0,
        revision: 0,
        created: stamp.clone(),
        updated: stamp,
    };
    let mut db = host.store.connection()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    verify_goal(&tx, host, &run.goal_id, intent)?;
    tx.execute_batch(SCHEMA)?;
    let active: u32 = tx.query_row(
        "SELECT COUNT(*) FROM native_read_automations
        WHERE workspace_id=?1 AND owner=?2 AND status NOT IN ('completed','cancelled')",
        params![workspace(host), host.actor],
        |r| r.get(0),
    )?;
    if active >= 32 {
        return Err(RuntimeError::Limit(
            "Resolve open automations before creating another run".into(),
        ));
    }
    let plan = serde_json::to_string(&run.plan).map_err(|_| RuntimeError::Unavailable)?;
    tx.execute(
        "INSERT INTO native_read_automations
         (run_id,workspace_id,owner,goal_id,intent_revision,plan_json,status,revision,next_step,created_at,updated_at)
         VALUES(?1,?2,?3,?4,?5,?6,'active',0,0,?7,?7)",
        params![run.id,run.workspace_id,host.actor,run.goal_id,run.intent_revision,plan,run.created])?;
    run.event(&tx, "created", json!({"steps":run.plan.steps.len()}))?;
    tx.commit()?;
    Ok(run)
}

pub(super) fn load(host: &McpHost, id: &str) -> Result<Run> {
    let db = host.store.connection()?;
    let exists:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='native_read_automations')",[],|r|r.get(0))?;
    if !exists {
        return Err(missing());
    }
    let mut statement=db.prepare(
        "SELECT a.goal_id,a.intent_revision,a.plan_json,a.status,a.revision,a.next_step,a.created_at,a.updated_at
         FROM native_read_automations a JOIN goals g ON a.goal_id=g.id
         WHERE a.run_id=?1 AND a.workspace_id=?2 AND a.owner=?3 AND g.workspace_id=?2 AND g.owner_client_id=?3"
    )?;
    let mut rows = statement.query(params![id, workspace(host), host.actor])?;
    let row = rows.next()?.ok_or_else(missing)?;
    let encoded: String = row.get(2)?;
    if encoded.len() > MAX_PLAN_BYTES {
        return Err(RuntimeError::Unavailable);
    }
    let plan: Plan = serde_json::from_str(&encoded).map_err(|_| RuntimeError::Unavailable)?;
    let next_step =
        usize::try_from(row.get::<_, i64>(5)?).map_err(|_| RuntimeError::Unavailable)?;
    if next_step > plan.steps.len() || plan.steps.len() > MAX_STEPS {
        return Err(RuntimeError::Unavailable);
    }
    let status: Status = serde_json::from_value(json!(row.get::<_, String>(3)?))
        .map_err(|_| RuntimeError::Unavailable)?;
    Ok(Run {
        id: id.to_owned(),
        workspace_id: workspace(host).to_owned(),
        goal_id: row.get(0)?,
        intent_revision: row.get(1)?,
        plan,
        status,
        next_step,
        revision: row.get(4)?,
        created: row.get(6)?,
        updated: row.get(7)?,
    })
}

impl Run {
    pub(super) fn snapshot(&self) -> Value {
        let steps=self.plan.steps.iter().enumerate().map(|(i,s)|json!({
            "id":s.id,"tool":s.tool.name(),"completed":i<self.next_step,"hasExpectation":s.expect.is_some()
        })).collect::<Vec<_>>();
        json!({
            "runId":self.id,"workspaceId":self.workspace_id,"goalId":self.goal_id,
            "userIntentRevision":self.intent_revision,"revision":self.revision,
            "name":self.plan.name,"status":self.status,"steps":steps,"completedSteps":self.next_step,
            "nextStepId":self.plan.steps.get(self.next_step).filter(|_|self.status!=Status::Cancelled).map(|s|&s.id),
            "createdAt":self.created,"updatedAt":self.updated,"execution":"manual"
        })
    }

    pub(super) fn check(&self, goal_id: &str, revision: u32) -> Result<()> {
        if self.goal_id != goal_id {
            return Err(missing());
        }
        if self.revision != revision {
            return Err(conflict(
                "Automation changed. Read automation_status for its latest revision",
            ));
        }
        Ok(())
    }

    pub(super) fn check_goal(&self, host: &McpHost) -> Result<()> {
        if live_goal(host, &self.goal_id)? != self.intent_revision {
            return Err(conflict(
                "Goal instructions changed. Cancel this run and create a fresh plan",
            ));
        }
        Ok(())
    }

    fn event(&self, db: &Connection, kind: &str, payload: Value) -> Result<()> {
        db.execute(
            "INSERT INTO native_read_automation_events(run_id,sequence,kind,payload,created_at)
             VALUES(?1,?2,?3,?4,?5)",
            params![
                self.id,
                self.revision + 1,
                kind,
                payload.to_string(),
                self.updated
            ],
        )?;
        Ok(())
    }

    pub(super) fn transition(
        &mut self,
        host: &McpHost,
        status: Status,
        kind: &str,
        payload: Value,
    ) -> Result<()> {
        // Reserve space for completion of an in-flight step and cancellation.
        if self.revision >= 1020 && matches!(status, Status::Running | Status::Paused)
            || self.revision >= 1022 && status != Status::Cancelled
        {
            return Err(RuntimeError::Limit(
                "The automation reached its event budget. Cancel it to close the run".into(),
            ));
        }
        let mut db = host.store.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !matches!(status, Status::Paused | Status::Cancelled | Status::Blocked) {
            verify_goal(&tx, host, &self.goal_id, self.intent_revision)?;
        }
        let stamp = timestamp()?;
        let encoded = json!(status);
        let updated=tx.execute(
            "UPDATE native_read_automations SET revision=revision+1,status=?1,next_step=?2,updated_at=?3
             WHERE run_id=?4 AND workspace_id=?5 AND owner=?6 AND revision=?7 AND goal_id=?8",
            params![encoded.as_str(),i64::try_from(self.next_step).map_err(|_| RuntimeError::Unavailable)?,stamp,self.id,workspace(host),host.actor,self.revision,self.goal_id]
        )?;
        if updated != 1 {
            return Err(conflict(
                "The run changed before the operation could finish",
            ));
        }
        self.status = status;
        self.revision += 1;
        self.updated = stamp;
        self.event(&tx, kind, payload)?;
        tx.commit()?;
        Ok(())
    }
}

pub(super) fn events(host: &McpHost, input: Events) -> Result<Value> {
    let run = load(host, &input.run_id)?;
    let count = input.limit.unwrap_or(25);
    if !(1..=100).contains(&count) {
        return Err(invalid("Choose 1 to 100 events"));
    }
    let after = input.after_sequence.unwrap_or(0);
    let db = host.store.connection()?;
    let mut stmt = db.prepare(
        "SELECT sequence,kind,payload,created_at FROM native_read_automation_events
         WHERE run_id=?1 AND sequence>?2 AND sequence<=?3 ORDER BY sequence LIMIT ?4",
    )?;
    let mut rows = stmt.query(params![run.id, after, run.revision + 1, count])?;
    let mut results = Vec::new();
    let mut last = after;
    while let Some(row) = rows.next()? {
        last = row.get(0)?;
        let payload: Value = serde_json::from_str(&row.get::<_, String>(2)?)
            .map_err(|_| RuntimeError::Unavailable)?;
        results.push(json!({"sequence":last,"kind":row.get::<_,String>(1)?,
            "payload":payload,"createdAt":row.get::<_,String>(3)?}));
    }
    Ok(
        json!({"runId":run.id,"events":results,"revision":run.revision,
        "nextSequence":last,"hasMore":last<=run.revision}),
    )
}
