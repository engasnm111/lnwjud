use super::*;
use crate::goals::Evidence;

// Match the existing v5 storage contract so profiles keep their capsule chains
// and delivery state. Only write operations initialize these optional tables.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS goal_context_capsules (
    id TEXT PRIMARY KEY NOT NULL, goal_id TEXT NOT NULL REFERENCES goals(id) ON DELETE RESTRICT,
    source_goal_revision INTEGER NOT NULL CHECK(source_goal_revision>=0),
    source_user_intent_revision INTEGER NOT NULL CHECK(source_user_intent_revision>=0),
    previous_capsule_id TEXT REFERENCES goal_context_capsules(id) ON DELETE RESTRICT,
    payload_json TEXT NOT NULL, created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_goal_context_capsules_goal_created
    ON goal_context_capsules(goal_id,created_at DESC);
CREATE TABLE IF NOT EXISTS goal_delivery_receipts (
    id TEXT PRIMARY KEY NOT NULL, goal_id TEXT NOT NULL REFERENCES goals(id) ON DELETE RESTRICT,
    channel TEXT NOT NULL, state TEXT NOT NULL CHECK(state IN
        ('reserved','attempted_unresolved','dispatched_unresolved','host_confirmed','completed','cancelled','retired')),
    based_on_user_intent_revision INTEGER NOT NULL CHECK(based_on_user_intent_revision>=0),
    external_id TEXT, detail TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_goal_delivery_receipts_goal_updated
    ON goal_delivery_receipts(goal_id,updated_at DESC);";

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Create {
    pub(super) workspace_id: Option<String>,
    goal_id: String,
    expected_revision: i64,
    expected_user_intent_revision: i64,
    #[serde(default)]
    user_steering: Vec<String>,
    completed_work: Option<Vec<String>>,
    #[serde(default)]
    decisions: Vec<String>,
    #[serde(default)]
    changed_files: Vec<String>,
    #[serde(default)]
    validation: Vec<Evidence>,
    #[serde(default)]
    artifacts: Vec<Evidence>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Lookup {
    pub(super) workspace_id: Option<String>,
    capsule_id: String,
}

#[derive(Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Reserved,
    AttemptedUnresolved,
    DispatchedUnresolved,
    HostConfirmed,
    Completed,
    Cancelled,
    Retired,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Receipt {
    pub(super) workspace_id: Option<String>,
    receipt_id: String,
    goal_id: String,
    channel: String,
    state: State,
    based_on_user_intent_revision: i64,
    external_id: Option<String>,
    detail: Option<String>,
}

pub(super) fn create(host: &McpHost, input: Create) -> Result<Value> {
    let g = goals::current(
        host,
        &input.goal_id,
        input.expected_revision,
        Some(input.expected_user_intent_revision),
    )?;
    let completed = input.completed_work.unwrap_or_else(|| {
        g["completedSteps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s["summary"].as_str().or_else(|| s["title"].as_str()))
            .map(str::to_owned)
            .collect()
    });
    for values in [
        &input.user_steering,
        &completed,
        &input.decisions,
        &input.changed_files,
    ] {
        if values.len() > 128 {
            return Err(invalid("Each capsule list is limited to 128 entries"));
        }
        for value in values {
            checked(value, 4096)?;
        }
    }
    let remaining = g["pendingSteps"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| &s["title"])
        .collect::<Vec<_>>();
    let payload = json!({
        "objective":g["objective"],"userSteering":input.user_steering,"currentPhase":g["currentPhase"],
        "plan":g["plan"],"acceptanceCriteria":g["acceptanceCriteria"],"completedWork":completed,
        "remainingWork":remaining,"decisions":input.decisions,"validation":input.validation,
        "changedFiles":input.changed_files,"artifacts":input.artifacts,"blockers":g["blockers"],"nextAction":g["nextAction"]
    });
    let encoded = payload.to_string();
    if encoded.len() > 64 * 1024 {
        return Err(RuntimeError::Limit("Context capsule exceeds 64 KiB".into()));
    }
    let id = Uuid::new_v4().to_string();
    let created = now()?;
    let previous = g["currentContextCapsuleId"].as_str();
    let mut db = host.store.connection()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(SCHEMA)?;
    if let Some(prior) = previous
        && !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM goal_context_capsules WHERE id=?1 AND goal_id=?2)",
            params![prior, input.goal_id],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Err(conflict(
            "The previous context capsule does not belong to this goal",
        ));
    }
    tx.execute("INSERT INTO goal_context_capsules
        (id,goal_id,source_goal_revision,source_user_intent_revision,previous_capsule_id,payload_json,created_at)
        VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![id,input.goal_id,input.expected_revision,input.expected_user_intent_revision,previous,encoded,created])?;
    let linked=tx.execute("UPDATE goals SET current_context_capsule_id=?1 WHERE id=?2 AND owner_client_id=?3
        AND workspace_id=?4 AND revision=?5 AND current_context_capsule_id IS ?6 AND status='active'",
        params![id,input.goal_id,host.actor,workspace(host),input.expected_revision,previous])?;
    if linked != 1 {
        return Err(conflict("Goal changed before the capsule could be linked"));
    }
    let updated = goals::checkpoint(
        &tx,
        host,
        &g,
        "Published context capsule",
        json!([{"kind":"note","value":format!("context-capsule:{id}")}]),
    )?;
    tx.commit()?;
    Ok(
        json!({"goal":updated,"capsule":{"id":id,"goalId":input.goal_id,
        "sourceGoalRevision":input.expected_revision,"sourceUserIntentRevision":input.expected_user_intent_revision,
        "previousCapsuleId":previous,"createdAt":created,"payload":payload}}),
    )
}

fn read_capsules(
    host: &McpHost,
    goal_id: Option<&str>,
    capsule_id: Option<&str>,
    limit: usize,
) -> Result<Vec<Value>> {
    let db = host.store.connection()?;
    if !table_exists(&db, "goal_context_capsules")? {
        return Ok(Vec::new());
    }
    let mut stmt = db.prepare(
        "SELECT c.id,c.goal_id,c.source_goal_revision,c.source_user_intent_revision,
            c.previous_capsule_id,c.created_at,c.payload_json
         FROM goal_context_capsules c JOIN goals g ON c.goal_id=g.id
         WHERE g.workspace_id=?1 AND g.owner_client_id=?2 AND (?3 IS NULL OR c.goal_id=?3)
            AND (?4 IS NULL OR c.id=?4) ORDER BY c.created_at DESC,c.id DESC LIMIT ?5",
    )?;
    let mut rows = stmt.query(params![
        workspace(host),
        host.actor,
        goal_id,
        capsule_id,
        limit as i64
    ])?;
    let mut items = Vec::new();
    while let Some(r) = rows.next()? {
        let mut item = json!({"id":r.get::<_,String>(0)?,"goalId":r.get::<_,String>(1)?,
            "sourceGoalRevision":r.get::<_,i64>(2)?,"sourceUserIntentRevision":r.get::<_,i64>(3)?,
            "previousCapsuleId":r.get::<_,Option<String>>(4)?,"createdAt":r.get::<_,String>(5)?});
        if capsule_id.is_some() {
            item["payload"] = stored_json(&r.get::<_, String>(6)?)?;
        }
        items.push(item);
    }
    Ok(items)
}

pub(super) fn get(host: &McpHost, input: Lookup) -> Result<Value> {
    let id = checked(&input.capsule_id, 128)?;
    read_capsules(host, None, Some(id), 1)?
        .pop()
        .ok_or_else(|| RuntimeError::NotFound("Capsule is unavailable in this workspace".into()))
}

pub(super) fn capsules(host: &McpHost, input: GoalPage) -> Result<Value> {
    goal(host, &input.goal_id)?;
    let rows = read_capsules(host, Some(&input.goal_id), None, limit(input.limit)?)?;
    Ok(json!({"goalId":input.goal_id,"capsules":rows}))
}

fn receipt_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(
        json!({"id":row.get::<_,String>(0)?,"goalId":row.get::<_,String>(1)?,
        "channel":row.get::<_,String>(2)?,"state":row.get::<_,String>(3)?,
        "basedOnUserIntentRevision":row.get::<_,i64>(4)?,"externalId":row.get::<_,Option<String>>(5)?,
        "detail":row.get::<_,Option<String>>(6)?,"createdAt":row.get::<_,String>(7)?,"updatedAt":row.get::<_,String>(8)?}),
    )
}

pub(super) fn receipts(host: &McpHost, input: GoalPage) -> Result<Value> {
    goal(host, &input.goal_id)?;
    let count = limit(input.limit)?;
    let db = host.store.connection()?;
    let mut rows = Vec::new();
    if table_exists(&db, "goal_delivery_receipts")? {
        let mut stmt=db.prepare(
            "SELECT id,goal_id,channel,state,based_on_user_intent_revision,external_id,detail,created_at,updated_at
             FROM goal_delivery_receipts WHERE goal_id=?1 ORDER BY updated_at DESC,id DESC LIMIT ?2")?;
        rows = stmt
            .query_map(params![input.goal_id, count as i64], receipt_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
    }
    Ok(json!({"goalId":input.goal_id,"receipts":rows}))
}

fn transition(from: &str, to: &str) -> bool {
    from == to
        || matches!(
            (from, to),
            ("reserved", "attempted_unresolved" | "cancelled" | "retired")
                | (
                    "attempted_unresolved",
                    "dispatched_unresolved" | "host_confirmed" | "cancelled" | "retired"
                )
                | (
                    "dispatched_unresolved",
                    "host_confirmed" | "cancelled" | "retired"
                )
                | ("host_confirmed", "completed" | "cancelled" | "retired")
        )
}

pub(super) fn record(host: &McpHost, input: Receipt) -> Result<Value> {
    let id = checked(&input.receipt_id, 128)?;
    let channel = checked(&input.channel, 128)?;
    if let Some(detail) = &input.detail {
        checked(detail, 4096)?;
    }
    if let Some(external) = &input.external_id {
        checked(external, 512)?;
    }
    let encoded = json!(input.state);
    let state = encoded.as_str().ok_or(RuntimeError::Unavailable)?;
    let intent = input.based_on_user_intent_revision;
    let stamp = now()?;
    let mut db = host.store.connection()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current:i64=tx.query_row(
        "SELECT user_intent_revision FROM goals WHERE id=?1 AND owner_client_id=?2 AND workspace_id=?3",
        params![input.goal_id,host.actor,workspace(host)],|r|r.get(0)
    ).optional()?.ok_or_else(||RuntimeError::NotFound("Goal is unavailable in this workspace".into()))?;
    if intent != current && !matches!(state, "retired" | "cancelled") {
        return Err(conflict("Delivery is based on stale user intent"));
    }
    tx.execute_batch(SCHEMA)?;
    let lookup="SELECT id,goal_id,channel,state,based_on_user_intent_revision,external_id,detail,created_at,updated_at
        FROM goal_delivery_receipts WHERE id=?1";
    if let Some(old) = tx.query_row(lookup, [id], receipt_row).optional()? {
        if old["goalId"] != input.goal_id
            || old["channel"] != channel
            || old["basedOnUserIntentRevision"] != intent
            || !transition(old["state"].as_str().unwrap_or_default(), state)
            || input
                .external_id
                .as_deref()
                .is_some_and(|v| !old["externalId"].is_null() && old["externalId"] != v)
        {
            return Err(conflict(
                "Receipt identity or delivery transition is invalid",
            ));
        }
        tx.execute(
            "UPDATE goal_delivery_receipts SET state=?1,external_id=COALESCE(?2,external_id),
            detail=COALESCE(?3,detail),updated_at=?4 WHERE id=?5",
            params![state, input.external_id, input.detail, stamp, id],
        )?;
    } else {
        if state != "reserved" {
            return Err(conflict(
                "New delivery receipts must begin in reserved state",
            ));
        }
        tx.execute("INSERT INTO goal_delivery_receipts
            (id,goal_id,channel,state,based_on_user_intent_revision,external_id,detail,created_at,updated_at)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?8)",
            params![id,input.goal_id,channel,state,intent,input.external_id,input.detail,stamp])?;
    }
    let result = tx.query_row(lookup, [id], receipt_row)?;
    tx.commit()?;
    Ok(result)
}
