use super::*;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Save {
    pub(super) workspace_id: Option<String>,
    summary: String,
    resume_context: Option<Value>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Resume {
    pub(super) workspace_id: Option<String>,
    #[serde(alias = "id")]
    checkpoint_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Page {
    pub(super) workspace_id: Option<String>,
    limit: Option<usize>,
    cursor: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct History {
    pub(super) workspace_id: Option<String>,
    goal_id: Option<String>,
    tool_name: Option<String>,
    limit: Option<usize>,
    cursor: Option<String>,
    since: Option<String>,
    until: Option<String>,
    transport: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Handoff {
    pub(super) workspace_id: Option<String>,
    goal_id: Option<String>,
    query: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Resources {
    pub(super) workspace_id: Option<String>,
    goal_id: Option<String>,
}

const TABLE: &str = "native_session_checkpoints";

pub(super) fn save(host: &McpHost, input: Save) -> Result<Value> {
    let summary = checked(&input.summary, 8192)?;
    let payload = json!({"summary":summary,"resumeContext":input.resume_context}).to_string();
    if payload.len() > 64 * 1024 {
        return Err(RuntimeError::Limit(
            "Session checkpoint exceeds 64 KiB".into(),
        ));
    }
    let id = Uuid::new_v4().to_string();
    let created = now()?;
    let hash = digest(&payload);
    let mut db = host.store.connection()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS native_session_checkpoints (
            id TEXT PRIMARY KEY NOT NULL, workspace_id TEXT NOT NULL, owner TEXT NOT NULL,
            session_id TEXT NOT NULL, payload TEXT NOT NULL, digest TEXT NOT NULL, created_at TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS native_session_owner ON native_session_checkpoints
            (workspace_id, owner, created_at DESC, id DESC);"
    )?;
    tx.execute(
        "INSERT INTO native_session_checkpoints (id,workspace_id,owner,session_id,payload,digest,created_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![id,workspace(host),host.actor,host.session_id(),payload,hash,created],
    )?;
    tx.execute(
        "DELETE FROM native_session_checkpoints WHERE id IN (
          SELECT id FROM native_session_checkpoints WHERE workspace_id=?1 AND owner=?2
          ORDER BY created_at DESC, id DESC LIMIT -1 OFFSET 100)",
        params![workspace(host), host.actor],
    )?;
    tx.commit()?;
    Ok(
        json!({"id":id,"summary":summary,"createdAt":created,"inputDigest":hash,
        "workspaceId":workspace(host),"sessionId":host.session_id(),"retention":100}),
    )
}

fn cursor(value: Option<String>) -> Result<i64> {
    value.map_or(Ok(i64::MAX), |s| {
        s.parse::<i64>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| invalid("Invalid cursor"))
    })
}

fn checkpoints(
    host: &McpHost,
    count: usize,
    before: i64,
    id: Option<&str>,
    connection_only: bool,
    full: bool,
) -> Result<Value> {
    let db = host.store.connection()?;
    let mut items = Vec::new();
    let mut next = None;
    if table_exists(&db, TABLE)? {
        let mut stmt = db.prepare(
            "SELECT rowid,id,session_id,payload,digest,created_at FROM native_session_checkpoints
             WHERE workspace_id=?1 AND owner=?2 AND (?3 IS NULL OR session_id=?3)
             AND rowid<?4 AND (?5 IS NULL OR id=?5) ORDER BY rowid DESC LIMIT ?6",
        )?;
        let mut rows = stmt.query(params![
            workspace(host),
            host.actor,
            connection_only.then(|| host.session_id()),
            before,
            id,
            count as i64 + 1
        ])?;
        let mut last = 0;
        while let Some(row) = rows.next()? {
            if items.len() == count {
                next = Some(last.to_string());
                break;
            }
            last = row.get::<_, i64>(0)?;
            let payload: String = row.get(3)?;
            let hash: String = row.get(4)?;
            if digest(&payload) != hash {
                return Err(conflict("Session checkpoint failed its integrity check"));
            }
            let mut item = stored_json(&payload)?;
            if !full {
                item.as_object_mut()
                    .ok_or(RuntimeError::Unavailable)?
                    .remove("resumeContext");
            }
            item["id"] = json!(row.get::<_, String>(1)?);
            item["sessionId"] = json!(row.get::<_, String>(2)?);
            item["inputDigest"] = json!(hash);
            item["createdAt"] = json!(row.get::<_, String>(5)?);
            items.push(item);
        }
    }
    Ok(
        json!({"session":{"id":host.session_id(),"workspaceId":workspace(host)},"checkpoints":items,"nextCursor":next}),
    )
}

pub(super) fn history(host: &McpHost, input: Page) -> Result<Value> {
    checkpoints(
        host,
        limit(input.limit)?,
        cursor(input.cursor)?,
        None,
        false,
        false,
    )
}

pub(super) fn resume(host: &McpHost, input: Resume) -> Result<Value> {
    let id = input
        .checkpoint_id
        .as_deref()
        .map(|s| checked(s, 128))
        .transpose()?;
    let mut page = checkpoints(host, 1, i64::MAX, id, false, true)?;
    if id.is_some() && page["checkpoints"][0].is_null() {
        return Err(RuntimeError::NotFound(
            "Checkpoint not found in this workspace".into(),
        ));
    }
    page["resumedFrom"] = page["checkpoints"][0]["sessionId"].clone();
    Ok(page)
}

pub(super) fn context(host: &McpHost, _: Scope) -> Result<Value> {
    let mut data = checkpoints(host, 5, i64::MAX, None, true, false)?;
    if tool_allowed(&host.store, "telemetry_dashboard").is_ok() {
        data["activity"] = telemetry(host, Scope { workspace_id: None })?;
    }
    Ok(data)
}

pub(super) fn economy(host: &McpHost, _: Scope) -> Result<Value> {
    let db = host.store.connection()?;
    let (count, full, summary): (i64, i64, i64) = if table_exists(&db, TABLE)? {
        db.query_row(
            "SELECT COUNT(*), COALESCE(SUM(length(CAST(payload AS BLOB))),0),
             COALESCE(SUM(length(CAST(json_extract(payload,'$.summary') AS BLOB))),0)
             FROM native_session_checkpoints WHERE workspace_id=?1 AND owner=?2",
            params![workspace(host), host.actor],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?
    } else {
        (0, 0, 0)
    };
    Ok(
        json!({"source":"saved-session-checkpoints","workspaceId":workspace(host),
        "checkpoints":count,"payloadBytes":full,"summaryBytes":summary,
        "potentialBytesAvoided":full-summary,"measuredTokenUsage":null}),
    )
}

// The legacy audit table uses a shared actor label. A server-supplied session ID
// is the safe correlation boundary for showing MCP calls and latency.
pub(super) fn calls(host: &McpHost, input: History) -> Result<Value> {
    let count = limit(input.limit)?;
    let before = cursor(input.cursor)?;
    if let Some(id) = input.goal_id.as_deref() {
        goal(host, id)?;
    }
    for timestamp in [input.since.as_deref(), input.until.as_deref()]
        .into_iter()
        .flatten()
    {
        time::OffsetDateTime::parse(timestamp, &time::format_description::well_known::Rfc3339)
            .map_err(|_| invalid("Use an RFC 3339 timestamp"))?;
    }
    let db = host.store.connection()?;
    let mut stmt=db.prepare(
        "SELECT rowid,timestamp,json_extract(metadata_json,'$.toolName'),json_extract(metadata_json,'$.callId'),
                result_code,duration_ms,json_extract(metadata_json,'$.goalId'),json_extract(metadata_json,'$.transport')
         FROM native_audit_events WHERE workspace_id=?1 AND json_extract(metadata_json,'$.sessionId')=?2
           AND json_extract(metadata_json,'$.phase')='completed' AND rowid<?3
           AND (?4 IS NULL OR json_extract(metadata_json,'$.goalId')=?4)
           AND (?5 IS NULL OR json_extract(metadata_json,'$.toolName')=?5)
           AND (?6 IS NULL OR julianday(timestamp)>=julianday(?6))
           AND (?7 IS NULL OR julianday(timestamp)<=julianday(?7))
           AND (?8 IS NULL OR json_extract(metadata_json,'$.transport')=?8)
           ORDER BY rowid DESC LIMIT ?9"
    )?;
    let mut rows = stmt.query(params![
        workspace(host),
        host.session_id(),
        before,
        input.goal_id,
        input.tool_name,
        input.since,
        input.until,
        input.transport,
        count as i64 + 1
    ])?;
    let mut items = Vec::new();
    let mut next = None;
    let mut last = 0_i64;
    while let Some(r) = rows.next()? {
        if items.len() == count {
            next = Some(last.to_string());
            break;
        }
        last = r.get(0)?;
        items.push(
            json!({"timestamp":r.get::<_,String>(1)?,"toolName":r.get::<_,String>(2)?,
            "callId":r.get::<_,String>(3)?,"resultCode":r.get::<_,Option<String>>(4)?,
            "durationMs":r.get::<_,Option<i64>>(5)?,"goalId":r.get::<_,Option<String>>(6)?,
            "transport":r.get::<_,Option<String>>(7)?}),
        );
    }
    Ok(json!({"workspaceId":workspace(host),"scope":"connection","items":items,"nextCursor":next}))
}

pub(super) fn telemetry(host: &McpHost, _: Scope) -> Result<Value> {
    let db = host.store.connection()?;
    let mut stmt=db.prepare(
        "SELECT name,COUNT(*),SUM(result_code='SUCCESS'),ROUND(AVG(duration_ms),1),MAX(duration_ms)
         FROM (SELECT json_extract(metadata_json,'$.toolName') AS name,result_code,duration_ms
           FROM native_audit_events WHERE workspace_id=?1 AND json_extract(metadata_json,'$.sessionId')=?2
           AND json_extract(metadata_json,'$.phase')='completed' ORDER BY rowid DESC LIMIT 500)
         GROUP BY name ORDER BY COUNT(*) DESC,name"
    )?;
    let items=stmt.query_map(params![workspace(host),host.session_id()],|r|Ok(json!({
        "tool":r.get::<_,String>(0)?,"calls":r.get::<_,i64>(1)?,"successes":r.get::<_,i64>(2)?,
        "meanMs":r.get::<_,Option<f64>>(3)?,"maxMs":r.get::<_,Option<i64>>(4)?
    })))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let calls = items
        .iter()
        .filter_map(|v| v["calls"].as_i64())
        .sum::<i64>();
    let successes = items
        .iter()
        .filter_map(|v| v["successes"].as_i64())
        .sum::<i64>();
    Ok(
        json!({"workspaceId":workspace(host),"scope":"connection","window":500,"calls":calls,
        "successes":successes,"failures":calls-successes,"tools":items}),
    )
}

fn matching(host: &McpHost, input: Handoff, full: bool) -> Result<Value> {
    let count = limit(input.limit)?;
    let query = input
        .query
        .as_deref()
        .map(|s| checked(s, 512))
        .transpose()?
        .unwrap_or_default()
        .to_lowercase();
    let mut goals = if let Some(id) = input.goal_id {
        vec![goal(host, &id)?]
    } else {
        host.read_child(
            "list_goals",
            json!({"workspaceId":workspace(host),"limit":50}),
        )?["goals"]
            .as_array()
            .ok_or(RuntimeError::Unavailable)?
            .clone()
    };
    goals.retain(|g| {
        query.is_empty()
            || ["objective", "currentPhase", "nextAction", "goalKey"]
                .iter()
                .any(|field| {
                    g[*field]
                        .as_str()
                        .is_some_and(|s| s.to_lowercase().contains(&query))
                })
    });
    goals.truncate(count);
    let mut points = Vec::new();
    if tool_allowed(&host.store, "session_history").is_ok() {
        let page = checkpoints(host, 50, i64::MAX, None, false, false)?;
        points = page["checkpoints"]
            .as_array()
            .ok_or(RuntimeError::Unavailable)?
            .iter()
            .filter(|v| {
                v["summary"]
                    .as_str()
                    .is_some_and(|s| s.to_lowercase().contains(&query))
            })
            .take(count)
            .cloned()
            .collect();
    }
    if full {
        if let Some(first) = goals.first_mut()
            && first["plan"].is_null()
            && tool_allowed(&host.store, "get_goal").is_ok()
            && let Some(id) = first["goalId"].as_str()
        {
            *first = goal(host, id)?;
        }
        if let Some(point) = points.first_mut()
            && tool_allowed(&host.store, "session_resume").is_ok()
            && let Some(id) = point["id"].as_str()
        {
            *point =
                checkpoints(host, 1, i64::MAX, Some(id), false, true)?["checkpoints"][0].clone();
        }
    }
    Ok(
        json!({"workspaceId":workspace(host),"goals":goals,"checkpoints":points,
        "query":query,"searchedMostRecent":50,"includesResumeContext":full}),
    )
}

pub(super) fn handoff(host: &McpHost, input: Handoff) -> Result<Value> {
    matching(host, input, true)
}
pub(super) fn search(host: &McpHost, input: Handoff) -> Result<Value> {
    matching(host, input, false)
}

pub(super) fn resources(host: &McpHost, input: Resources) -> Result<Value> {
    let goals = if let Some(id) = input.goal_id {
        vec![goal(host, &id)?]
    } else {
        tool_allowed(&host.store, "list_goals")?;
        let db = host.store.connection()?;
        let mut stmt = db.prepare(
            "SELECT id,COALESCE(tracked_tasks_json,'[]'),active_task_ids_json FROM goals
             WHERE workspace_id=?1 AND owner_client_id=?2 ORDER BY updated_at DESC LIMIT 100",
        )?;
        let mut result = Vec::new();
        let mut rows = stmt.query(params![workspace(host), host.actor])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let tasks = stored_json(&row.get::<_, String>(1)?)?;
            let active = stored_json(&row.get::<_, String>(2)?)?;
            result.push(json!({"goalId":id,"trackedTasks":tasks,"activeTaskIds":active}));
        }
        result
    };
    let mut resources = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for g in &goals {
        for entry in g["trackedTasks"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(g["activeTaskIds"].as_array().into_iter().flatten())
        {
            let Some(id) = entry.as_str().or_else(|| entry["taskId"].as_str()) else {
                continue;
            };
            if !seen.insert((g["goalId"].as_str(), id)) {
                continue;
            }
            if resources.len() < 200 {
                resources.push(
                    json!({"taskId":id,"goalId":g["goalId"],"provider":entry["provider"],
                    "role":entry["role"].as_str().unwrap_or("blocking_job"),"canCancel":false}),
                );
            }
        }
    }
    Ok(
        json!({"workspaceId":workspace(host),"sampledAt":now()?,"source":"goal-tracking",
        "sampledGoals":goals.len(),"truncated":seen.len()>resources.len()||goals.len()==100,"resources":resources}),
    )
}
