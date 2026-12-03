//! Desktop read projections backed by the shared SQLite profile.

use std::collections::{BTreeMap, BTreeSet};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{Result, RuntimeError, store::Store};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CallHistoryArgs {
    pub workspace_id: String,
    pub goal_id: Option<String>,
    pub tool_name: Option<String>,
    pub transport: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DoctorGoalsArgs {
    pub workspace_id: String,
    pub view: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TaskResultArgs {
    pub workspace_id: String,
    pub goal_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ResourceSnapshotArgs {
    pub workspace_id: String,
    pub goal_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DetailRefArgs {
    pub detail_ref: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ActivitySearchArgs {
    pub query: String,
    pub candidates: Vec<ActivityCandidate>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ActivityCandidate {
    pub id: String,
    pub detail_ref: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CallRow {
    id: String,
    timestamp: String,
    tool_name: String,
    workspace_id: Option<String>,
    goal_id: Option<String>,
    phase: String,
    result_code: Option<String>,
    duration_ms: Option<i64>,
    call_id: String,
    target_detail: Option<Value>,
    error_message: Option<String>,
    session_id: Option<String>,
    transport: String,
}

pub(crate) fn call_history(store: &Store, args: CallHistoryArgs) -> Result<Value> {
    if args.workspace_id.is_empty()
        || args.workspace_id.len() > 128
        || args
            .goal_id
            .as_deref()
            .is_some_and(|value| value.is_empty() || value.len() > 128)
        || args
            .tool_name
            .as_deref()
            .is_some_and(|value| value.is_empty() || value.len() > 128)
    {
        return Err(RuntimeError::Input(
            "Invalid call history filters".to_owned(),
        ));
    }
    let limit = args.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        return Err(RuntimeError::Input("Invalid call limit".to_owned()));
    }
    let connection = store.connection()?;
    let workspace = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM workspaces WHERE id = ?1)",
        [&args.workspace_id],
        |row| row.get::<_, bool>(0),
    )?;
    if !workspace {
        return Err(RuntimeError::NotFound(
            "Workspace is not registered".to_owned(),
        ));
    }
    let cursor = args.cursor.as_deref().map(decode_cursor).transpose()?;
    let mut sql = String::from(
        "SELECT id, timestamp, COALESCE(json_extract(metadata_json, '$.toolName'), 'tool'),
                workspace_id, json_extract(metadata_json, '$.goalId'),
                COALESCE(json_extract(metadata_json, '$.phase'), 'started'),
                result_code, duration_ms,
                COALESCE(json_extract(metadata_json, '$.callId'), id),
                json_extract(metadata_json, '$.activityTargetDetail'),
                json_extract(metadata_json, '$.errorMessage'),
                json_extract(metadata_json, '$.sessionId'),
                COALESCE(json_extract(metadata_json, '$.transport'), 'unknown')
         FROM native_audit_events
         WHERE workspace_id = ?1",
    );
    let mut values: Vec<Value> = vec![Value::String(args.workspace_id.clone())];
    if let Some(goal_id) = &args.goal_id {
        sql.push_str(" AND json_extract(metadata_json, '$.goalId') = ?");
        values.push(Value::String(goal_id.clone()));
    }
    if let Some(tool_name) = &args.tool_name {
        sql.push_str(" AND json_extract(metadata_json, '$.toolName') = ?");
        values.push(Value::String(tool_name.clone()));
    }
    if let Some(transport) = &args.transport {
        sql.push_str(" AND COALESCE(json_extract(metadata_json, '$.transport'), 'unknown') = ?");
        values.push(Value::String(transport.clone()));
    }
    if let Some(since) = &args.since {
        sql.push_str(" AND timestamp >= ?");
        values.push(Value::String(since.clone()));
    }
    if let Some(until) = &args.until {
        sql.push_str(" AND timestamp <= ?");
        values.push(Value::String(until.clone()));
    }
    if let Some((timestamp, id)) = &cursor {
        sql.push_str(" AND (timestamp < ? OR (timestamp = ? AND id < ?))");
        values.push(Value::String(timestamp.clone()));
        values.push(Value::String(timestamp.clone()));
        values.push(Value::String(id.clone()));
    }
    sql.push_str(" ORDER BY timestamp DESC, id DESC LIMIT ?");
    values.push(Value::Number(((limit as usize * 4).max(64) as i64).into()));
    let params = rusqlite::params_from_iter(values.iter().map(json_param));
    let mut statement = connection.prepare(&sql)?;
    let rows = statement
        .query_map(params, decode_call_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let calls = merge_calls(rows);
    let truncated = calls.len() > limit as usize;
    let selected: Vec<_> = calls.iter().take(limit as usize).cloned().collect();
    let next = if truncated {
        selected
            .last()
            .map(|row| encode_cursor(&row.timestamp, &row.id))
    } else {
        None
    };
    let items: Vec<Value> = selected.into_iter().map(call_observation).collect();
    Ok(page(items, next, "partial"))
}

fn json_param(value: &Value) -> Box<dyn rusqlite::ToSql + '_> {
    match value {
        Value::String(value) => Box::new(value.clone()),
        Value::Number(value) => Box::new(value.as_i64().unwrap_or_default()),
        _ => Box::new(Option::<String>::None),
    }
}

fn decode_call_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CallRow> {
    Ok(CallRow {
        id: row.get(0)?,
        timestamp: row.get(1)?,
        tool_name: row.get(2)?,
        workspace_id: row.get(3)?,
        goal_id: row.get(4)?,
        phase: row.get(5)?,
        result_code: row.get(6)?,
        duration_ms: row.get(7)?,
        call_id: row.get(8)?,
        target_detail: row
            .get::<_, Option<String>>(9)?
            .and_then(|value| serde_json::from_str(&value).ok()),
        error_message: row.get(10)?,
        session_id: row.get(11)?,
        transport: row.get(12)?,
    })
}

fn merge_calls(rows: Vec<CallRow>) -> Vec<CallRow> {
    let mut merged: BTreeMap<String, CallRow> = BTreeMap::new();
    for mut row in rows {
        if let Some(existing) = merged.get_mut(&row.call_id) {
            if existing.phase == "completed"
                && (row.phase != "completed" || row.timestamp <= existing.timestamp)
            {
                if existing.target_detail.is_none() {
                    existing.target_detail = row.target_detail;
                }
                continue;
            }
            if row.target_detail.is_none() {
                row.target_detail = existing.target_detail.clone();
            }
        }
        merged.insert(row.call_id.clone(), row);
    }
    let mut rows: Vec<_> = merged.into_values().collect();
    rows.sort_by(|left, right| {
        right
            .timestamp
            .cmp(&left.timestamp)
            .then_with(|| right.id.cmp(&left.id))
    });
    rows
}

fn call_observation(row: CallRow) -> Value {
    let completed = row.phase == "completed";
    let outcome = if !completed {
        "incomplete"
    } else {
        match row.result_code.as_deref() {
            Some("SUCCESS") => "success",
            Some("CANCELLED") => "cancelled",
            Some(_) => "failure",
            None => "unknown",
        }
    };
    let items = row
        .target_detail
        .as_ref()
        .filter(|detail| valid_detail(detail))
        .and_then(|detail| detail["items"].as_array());
    let count = items.map_or(0, Vec::len);
    let preview: Vec<_> = items
        .into_iter()
        .flatten()
        .take(3)
        .filter_map(Value::as_str)
        .filter(|item| item.len() <= 240 && !item.contains('\n'))
        .map(|item| json!(item))
        .collect();
    let target = items
        .and_then(|items| items.first())
        .and_then(Value::as_str)
        .map(|item| {
            let first = item.lines().next().unwrap_or("");
            let mut summary: String = first.chars().take(160).collect();
            if first.chars().count() > 160 || item.contains('\n') {
                summary.push('…');
            }
            summary
        });
    json!({
        "correlationKey": row.id,
        "callId": row.call_id,
        "observedAt": row.timestamp,
        "resultCode": row.result_code,
        "errorMessage": row.error_message,
        "targetSummary": target,
        "targetDetail": {
            "detailRef": (count > 0).then_some(&row.call_id),
            "itemCount": count,
            "preview": preview,
            "hasAdditionalDetail": count > preview.len(),
            "legacyIncomplete": false,
        },
        "toolName": row.tool_name,
        "workspaceId": row.workspace_id,
        "sessionId": row.session_id,
        "goalId": row.goal_id,
        "transport": row.transport,
        "outcome": outcome,
        "serverMs": row.duration_ms,
        "tunnelObservedMs": null,
        "completedAt": completed.then_some(row.timestamp),
    })
}

// This is a UI projection, not a deletion of durable audit evidence.
pub(crate) fn native_work_log_rows(
    connection: &rusqlite::Connection,
    workspace: Option<&str>,
    session: Option<&str>,
    limit: u16,
) -> Result<Vec<Value>> {
    let mut statement = connection.prepare_cached(
        "SELECT a.id, a.timestamp, COALESCE(json_extract(a.metadata_json, '$.toolName'), a.action),
                a.workspace_id, json_extract(a.metadata_json, '$.goalId'),
                COALESCE(json_extract(a.metadata_json, '$.phase'), 'started'),
                a.result_code, a.duration_ms,
                COALESCE(json_extract(a.metadata_json, '$.callId'), a.id),
                json_extract(a.metadata_json, '$.activityTargetDetail'),
                json_extract(a.metadata_json, '$.errorMessage'),
                json_extract(a.metadata_json, '$.sessionId'),
                COALESCE(json_extract(a.metadata_json, '$.transport'), 'unknown')
         FROM native_audit_events a
         WHERE (?1 IS NULL OR a.workspace_id = ?1)
           AND (?2 IS NULL OR json_extract(a.metadata_json, '$.sessionId') = ?2)
           AND NOT EXISTS (
              SELECT 1 FROM native_work_log_cutoffs c
              WHERE (c.workspace_id = '' OR c.workspace_id = a.workspace_id)
                AND (c.session_id = '' OR c.session_id = json_extract(a.metadata_json, '$.sessionId'))
                AND julianday(a.timestamp) <= julianday(c.cleared_at)
           )
         ORDER BY a.timestamp DESC, a.id DESC LIMIT ?3"
    )?;
    let rows = statement
        .query_map(
            params![workspace, session, i64::from(limit) * 4],
            decode_call_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(merge_calls(rows).into_iter().take(usize::from(limit)).map(|row| {
        let call = call_observation(row);
        let outcome = call["outcome"].as_str().unwrap_or("unknown");
        let kind = match outcome {
            "failure" => "error",
            "incomplete" => "task",
            _ => "result",
        };
        json!({
            "id": call["correlationKey"],
            "timestamp": call["observedAt"],
            "kind": kind,
            "toolName": call["toolName"],
            "resultCode": call["resultCode"].as_str().unwrap_or(if kind == "task" { "STARTED" } else { "UNKNOWN" }),
            "errorMessage": call["errorMessage"],
            "targetSummary": call["targetSummary"],
            "targetDetail": call["targetDetail"],
            "durationMs": call["serverMs"].as_i64().unwrap_or_default().max(0),
            "workspaceId": call["workspaceId"],
            "sessionId": call["sessionId"],
            "callId": call["callId"],
        })
    }).collect())
}

pub(crate) fn native_work_log_sessions(connection: &rusqlite::Connection) -> Result<Vec<Value>> {
    let mut statement = connection.prepare_cached(
        "SELECT json_extract(a.metadata_json, '$.sessionId'), a.workspace_id,
                min(a.timestamp), max(a.timestamp)
         FROM native_audit_events a
         WHERE json_type(a.metadata_json, '$.sessionId') = 'text'
           AND NOT EXISTS (
              SELECT 1 FROM native_work_log_cutoffs c
              WHERE (c.workspace_id = '' OR c.workspace_id = a.workspace_id)
                AND (c.session_id = '' OR c.session_id = json_extract(a.metadata_json, '$.sessionId'))
                AND julianday(a.timestamp) <= julianday(c.cleared_at)
           )
         GROUP BY json_extract(a.metadata_json, '$.sessionId'), a.workspace_id
         ORDER BY max(a.timestamp) DESC LIMIT 80"
    )?;
    let rows = statement.query_map([], |row| {
        Ok(json!({
            "sessionId": row.get::<_, String>(0)?,
            "workspaceId": row.get::<_, Option<String>>(1)?,
            "startedAt": row.get::<_, String>(2)?,
            "lastActivityAt": row.get::<_, String>(3)?,
        }))
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn page(items: Vec<Value>, next: Option<String>, coverage: &str) -> Value {
    let totals = aggregate(&items);
    json!({
        "items": items,
        "nextCursor": next,
        "sampledAt": now(),
        "coverage": coverage,
        "truncated": next.is_some(),
        "totals": totals,
    })
}

fn aggregate(items: &[Value]) -> Value {
    let terminal: Vec<_> = items
        .iter()
        .filter(|item| {
            matches!(
                item["outcome"].as_str(),
                Some("success" | "failure" | "cancelled")
            ) && !item["completedAt"].is_null()
        })
        .collect();
    let mut server: Vec<i64> = terminal
        .iter()
        .filter_map(|item| item["serverMs"].as_i64())
        .filter(|value| *value >= 0)
        .collect();
    server.sort_unstable();
    json!({
        "completedCount": terminal.len(),
        "incompleteCount": items.len() - terminal.len(),
        "serverSampleCount": server.len(),
        "serverP50Ms": nearest_rank(&server, 0.5),
        "serverP95Ms": nearest_rank(&server, 0.95),
        "tunnelSampleCount": 0,
        "tunnelP50Ms": null,
        "tunnelP95Ms": null,
    })
}

fn nearest_rank(sorted: &[i64], percentile: f64) -> Option<i64> {
    if sorted.is_empty() {
        return None;
    }
    let rank = (percentile * sorted.len() as f64).ceil() as usize;
    sorted.get(rank.saturating_sub(1)).copied()
}

fn encode_cursor(timestamp: &str, id: &str) -> String {
    URL_SAFE_NO_PAD.encode(format!("{timestamp}\n{id}"))
}

fn decode_cursor(cursor: &str) -> Result<(String, String)> {
    if cursor.is_empty() || cursor.len() > 1024 {
        return Err(RuntimeError::Input(
            "Call history query or cursor is invalid".to_owned(),
        ));
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(cursor)
        .map_err(|_| RuntimeError::Input("Call history query or cursor is invalid".to_owned()))?;
    let text = String::from_utf8(bytes)
        .map_err(|_| RuntimeError::Input("Call history query or cursor is invalid".to_owned()))?;
    let (timestamp, id) = text
        .split_once('\n')
        .ok_or_else(|| RuntimeError::Input("Call history query or cursor is invalid".to_owned()))?;
    Ok((timestamp.to_owned(), id.to_owned()))
}

pub(crate) fn doctor_goals(store: &Store, args: DoctorGoalsArgs) -> Result<Value> {
    if args.workspace_id.is_empty() || args.workspace_id.len() > 128 {
        return Err(RuntimeError::Input("Invalid Doctor Goal view".to_owned()));
    }
    if let Some(view) = &args.view
        && !matches!(view.as_str(), "calls" | "results")
    {
        return Err(RuntimeError::Input("Invalid Doctor Goal view".to_owned()));
    }
    let connection = store.connection()?;
    let mut statement = connection.prepare_cached(
        "SELECT g.id, g.goal_key, g.objective, g.status, g.updated_at,
                EXISTS(SELECT 1 FROM native_audit_events a WHERE a.workspace_id = g.workspace_id
                    AND json_extract(a.metadata_json, '$.goalId') = g.id
                    AND json_extract(a.metadata_json, '$.phase') = 'completed'),
                (g.terminal_summary IS NOT NULL AND trim(g.terminal_summary) <> '')
                    OR EXISTS(SELECT 1 FROM goal_checkpoints c WHERE c.goal_id = g.id
                        AND trim(c.summary) <> '')
         FROM goals g WHERE g.workspace_id = ?1
         ORDER BY g.updated_at DESC, g.id DESC LIMIT 100",
    )?;
    let rows = statement
        .query_map([&args.workspace_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, bool>(5)?,
                row.get::<_, bool>(6)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let items: Vec<Value> = rows
        .into_iter()
        .filter(
            |(_, _, _, _, _, has_calls, has_results)| match args.view.as_deref() {
                Some("calls") => *has_calls,
                Some("results") => *has_results,
                _ => true,
            },
        )
        .map(|(goal_id, goal_key, objective, status, updated_at, _, _)| {
            json!({
                "goalId": goal_id,
                "goalKey": goal_key,
                "objective": objective,
                "status": status,
                "updatedAt": updated_at,
            })
        })
        .collect();
    Ok(Value::Array(items))
}

pub(crate) fn task_result(store: &Store, args: TaskResultArgs) -> Result<Value> {
    if args.workspace_id.is_empty()
        || args.goal_id.is_empty()
        || args.workspace_id.len() > 128
        || args.goal_id.len() > 128
    {
        return Err(RuntimeError::Input(
            "workspaceId and goalId are required".to_owned(),
        ));
    }
    let connection = store.connection()?;
    let row = connection
        .query_row(
            "SELECT goal_id, workspace_id, status, revision, current_phase, next_action,
                    plan_json, blockers_json, updated_at, terminal_summary,
                    engineering_metadata_json
             FROM (SELECT id AS goal_id, workspace_id, status, revision, current_phase,
                          next_action, plan_json, blockers_json, updated_at, terminal_summary,
                          engineering_metadata_json
                   FROM goals WHERE id = ?1)
             WHERE workspace_id = ?2",
            params![args.goal_id, args.workspace_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, Option<String>>(9)?,
                    row.get::<_, Option<String>>(10)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| RuntimeError::NotFound("Goal is not in requested workspace".to_owned()))?;
    let (
        goal_id,
        workspace_id,
        status,
        revision,
        phase,
        next_action,
        plan,
        blockers,
        updated_at,
        terminal,
        engineering,
    ) = row;
    let plan: Value = serde_json::from_str(&plan).unwrap_or_else(|_| json!({"steps": []}));
    let blockers: Value = serde_json::from_str(&blockers).unwrap_or_else(|_| json!([]));
    let steps: Vec<Value> = plan["steps"]
        .as_array()
        .map(|steps| {
            steps
                .iter()
                .take(50)
                .filter_map(|step| {
                    Some(json!({
                        "id": step["id"].as_str()?,
                        "title": step["title"].as_str()?,
                        "status": step["status"].as_str().unwrap_or("pending"),
                        "summary": step.get("summary").cloned(),
                    }))
                })
                .collect()
        })
        .unwrap_or_default();
    let last_checkpoint: Option<(String, String)> = connection
        .query_row(
            "SELECT id, summary FROM goal_checkpoints WHERE goal_id = ?1
             ORDER BY revision DESC LIMIT 1",
            [&goal_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let checks: Vec<Value> = engineering
        .and_then(|value| serde_json::from_str::<Value>(&value).ok())
        .and_then(|value| value["gates"].as_array().cloned())
        .map(|gates| {
            gates
                .into_iter()
                .filter_map(|gate| {
                    let status = gate["status"].as_str()?;
                    Some(json!({
                        "name": gate["title"].as_str().unwrap_or("check"),
                        "status": if status == "not_applicable" { "unknown" } else { status },
                    }))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut progress = json!({
        "currentPhase": phase,
        "nextAction": next_action,
        "updatedAt": updated_at,
        "lastCheckpointSummary": last_checkpoint.as_ref().map(|(_, summary)| summary),
        "steps": steps,
    });
    if let Some(terminal) = terminal {
        progress["terminalSummary"] = Value::String(terminal);
    }
    Ok(json!({
        "workspaceId": workspace_id,
        "goalId": goal_id,
        "goalRevision": revision,
        "status": status,
        "progress": progress,
        "observedChanges": [],
        "artifacts": [],
        "checks": checks,
        "blockers": blockers,
        "lastCheckpointId": last_checkpoint.map(|(id, _)| id),
        "evidenceCoverage": "partial",
    }))
}

pub(crate) fn resource_snapshot(store: &Store, args: ResourceSnapshotArgs) -> Result<Value> {
    if args.workspace_id.is_empty() || args.workspace_id.len() > 128 {
        return Err(RuntimeError::Input("Workspace not registered".to_owned()));
    }
    let connection = store.connection()?;
    let goals: Vec<(String, String)> = if let Some(goal_id) = &args.goal_id {
        connection
            .prepare_cached(
                "SELECT id, tracked_tasks_json FROM goals WHERE id = ?1 AND workspace_id = ?2",
            )?
            .query_map(params![goal_id, args.workspace_id], |row| {
                Ok((
                    row.get(0)?,
                    row.get::<_, Option<String>>(1)?
                        .unwrap_or_else(|| "[]".to_owned()),
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        connection
            .prepare_cached(
                "SELECT id, tracked_tasks_json FROM goals WHERE workspace_id = ?1
                 ORDER BY updated_at DESC LIMIT 100",
            )?
            .query_map([&args.workspace_id], |row| {
                Ok((
                    row.get(0)?,
                    row.get::<_, Option<String>>(1)?
                        .unwrap_or_else(|| "[]".to_owned()),
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    if args.goal_id.is_some() && goals.is_empty() {
        return Err(RuntimeError::NotFound("Goal is unavailable".to_owned()));
    }
    let mut resources = Vec::new();
    let mut seen = BTreeSet::new();
    for (goal_id, tracked) in goals {
        let tasks: Value = serde_json::from_str(&tracked).unwrap_or_else(|_| json!([]));
        for task in tasks.as_array().into_iter().flatten() {
            let task_id = task["taskId"].as_str().unwrap_or_default();
            let provider = task["provider"].as_str().unwrap_or("process");
            let role = task["role"].as_str().unwrap_or("blocking_job");
            if task_id.is_empty() || !seen.insert((goal_id.clone(), task_id.to_owned())) {
                continue;
            }
            resources.push(json!({
                "taskId": task_id,
                "provider": provider,
                "goalId": goal_id,
                "role": role,
                "ownership": if role == "supporting_service" { "shared" } else { "unknown" },
                "canCancel": false,
            }));
            if resources.len() == 200 {
                break;
            }
        }
        if resources.len() == 200 {
            break;
        }
    }
    Ok(json!({
        "workspaceId": args.workspace_id,
        "sampledAt": now(),
        "stale": false,
        "coverage": "unknown",
        "contextScope": "unavailable",
        "resources": resources,
        "context": {
            "rawContextBytes": null,
            "contextSentBytes": null,
            "previouslySeenBytesAvoided": null,
            "ledgerHits": null,
        },
    }))
}

pub(crate) fn resolve_activity_detail(store: &Store, args: DetailRefArgs) -> Result<Value> {
    if args.detail_ref.is_empty() || args.detail_ref.len() > 512 {
        return Ok(json!({ "status": "unavailable", "detail": null }));
    }
    let (reference, phase) = match args.detail_ref.strip_suffix(":completed") {
        Some(reference) => (reference, "completed"),
        None => (args.detail_ref.as_str(), ""),
    };
    let connection = store.connection()?;
    let detail: Option<String> = connection
        .query_row(
            "SELECT json_extract(metadata_json, '$.activityTargetDetail')
             FROM native_audit_events
             WHERE (id = ?1 OR json_extract(metadata_json, '$.callId') = ?1)
               AND (?2 = '' OR json_extract(metadata_json, '$.phase') = ?2)
               AND json_type(metadata_json, '$.activityTargetDetail') = 'object'
             ORDER BY (id = ?1) DESC, (json_extract(metadata_json, '$.phase') = 'completed') DESC, timestamp DESC, id DESC LIMIT 1",
            params![reference, phase],
            |row| row.get(0),
        )
        .optional()?;
    let Some(detail) = detail.and_then(|value| serde_json::from_str::<Value>(&value).ok()) else {
        return Ok(json!({ "status": "unavailable", "detail": null }));
    };
    if !valid_detail(&detail) {
        return Ok(json!({ "status": "unavailable", "detail": null }));
    }
    Ok(json!({ "status": "complete", "detail": detail }))
}

pub(crate) fn search_activity_details(store: &Store, args: ActivitySearchArgs) -> Result<Value> {
    let query = args.query.trim();
    if query.is_empty() || query.len() > 512 || args.candidates.len() > 5000 {
        return Err(RuntimeError::Input("Invalid IPC payload".to_owned()));
    }
    let mut matching = Vec::new();
    let mut resolved: BTreeMap<String, Value> = BTreeMap::new();
    for candidate in &args.candidates {
        if candidate.id.is_empty() || candidate.id.len() > 1024 {
            continue;
        }
        let Some(reference) = candidate.detail_ref.as_deref() else {
            continue;
        };
        let detail = match resolved.get(reference) {
            Some(value) => value.clone(),
            None => {
                let value = resolve_activity_detail(
                    store,
                    DetailRefArgs {
                        detail_ref: reference.to_owned(),
                    },
                )?;
                resolved.insert(reference.to_owned(), value.clone());
                value
            }
        };
        let Some(items) = detail["detail"]["items"].as_array() else {
            continue;
        };
        if items
            .iter()
            .filter_map(Value::as_str)
            .any(|item| item.to_lowercase().contains(&query.to_lowercase()))
        {
            matching.push(Value::String(candidate.id.clone()));
        }
    }
    Ok(json!({ "matchingIds": matching }))
}

fn valid_detail(detail: &Value) -> bool {
    matches!(detail["kind"].as_str(), Some("files" | "tools" | "details"))
        && detail["items"]
            .as_array()
            .is_some_and(|items| items.len() <= 200 && items.iter().all(Value::is_string))
}

pub(crate) fn audit_payload(tool_name: &str, arguments: &Map<String, Value>) -> Option<Value> {
    let mut items = Vec::<String>::new();
    for key in [
        "path",
        "filePath",
        "relativePath",
        "sourcePath",
        "destinationPath",
        "workspacePath",
        "cwd",
    ] {
        if let Some(path) = arguments
            .get(key)
            .and_then(Value::as_str)
            .filter(|path| safe_audit_path(path))
        {
            if !items.iter().any(|item| item == path) {
                items.push(path.to_owned());
            }
        }
    }
    if let Some(files) = arguments.get("files").and_then(Value::as_array) {
        for file in files.iter().take(180) {
            if let Some(path) = file
                .as_str()
                .or_else(|| file["path"].as_str())
                .filter(|path| safe_audit_path(path))
            {
                if !items.iter().any(|item| item == path) {
                    items.push(path.to_owned());
                }
            }
        }
    }
    // Prefer the actual command or executable as the row target. Never serialize
    // arbitrary arguments or credential-bearing request objects.
    if tool_name == "shell" {
        if let Some(command) = arguments.get("command").and_then(Value::as_str) {
            items.insert(0, diagnostic_item("command", command, 4096));
        }
    } else if tool_name == "process_start" {
        if let Some(executable) = arguments.get("executable").and_then(Value::as_str) {
            items.insert(0, diagnostic_item("executable", executable, 1024));
        }
        if let Some(args) = arguments.get("args").and_then(Value::as_array) {
            items.push(diagnostic_item("args", &json!(args).to_string(), 4096));
        }
    }
    if items.is_empty() {
        items.push(tool_name.to_owned());
    }
    for key in [
        "startLine",
        "endLine",
        "maxResults",
        "limit",
        "maxDepth",
        "maxEntries",
        "pageSize",
        "timeoutMs",
        "maxOutputBytes",
        "maxLines",
        "expectedOccurrences",
        "includeIgnored",
        "regex",
        "staged",
        "rebuild",
    ] {
        if let Some(value) = arguments
            .get(key)
            .filter(|value| value.is_number() || value.is_boolean())
        {
            items.push(format!("{key}={value}"));
        }
    }
    for key in ["operation", "action", "mode"] {
        if let Some(value) = arguments.get(key).and_then(Value::as_str).filter(|value| {
            !value.is_empty()
                && value.len() <= 32
                && value
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b == b'_' || b == b'-')
        }) {
            items.push(format!("{key}={value}"));
        }
    }
    for key in [
        "content",
        "oldText",
        "newText",
        "query",
        "prompt",
        "objective",
    ] {
        if let Some(value) = arguments.get(key).and_then(Value::as_str) {
            if tool_name == "edit_file"
                && matches!(key, "oldText" | "newText")
                && arguments
                    .get("path")
                    .and_then(Value::as_str)
                    .is_some_and(safe_audit_path)
            {
                items.push(format!(
                    "{key}: {} bytes, {} lines",
                    value.len(),
                    value.lines().count()
                ));
                // An old and new replacement can be two halves of a credential edit.
                if ["oldText", "newText"].iter().any(|name| {
                    arguments
                        .get(*name)
                        .and_then(Value::as_str)
                        .is_some_and(sensitive_diagnostic)
                }) {
                    items.push(format!("{key}: [sensitive replacement omitted]"));
                } else {
                    items.push(diagnostic_item(key, value, 1536));
                }
            } else {
                items.push(format!(
                    "{key}: {} bytes, {} lines (body not retained)",
                    value.len(),
                    value.lines().count()
                ));
            }
        }
    }
    items.truncate(200);
    Some(json!({ "kind": "details", "items": items }))
}

// Local work-log previews are deliberately conservative: redact an entire field
// rather than trying to parse every shell syntax or recover a secret from output.
// This is best-effort detection, not a guarantee that arbitrary output is secret-free.
pub(crate) fn sensitive_diagnostic(value: &str) -> bool {
    static PATTERNS: std::sync::OnceLock<regex::RegexSet> = std::sync::OnceLock::new();
    crate::files::contains_credentials(value.as_bytes())
        || PATTERNS.get_or_init(|| regex::RegexSet::new([
            r"(?i)(?:token|password|passwd|secret|credential|api[_-]?key|private[_-]?key|authorization|cookie|bearer|encodedcommand|connection[_-]?string)",
            r"(?i)(?:[a-z][a-z0-9+.-]*://[^/\s]*@|\.env\b|\.npmrc\b|\.netrc\b|\.ssh\b|\.aws\b|\.(?:pem|pfx|p12|key)\b)",
            r"(?i)(?:env:|env\s*\(|printenv|Get-ChildItem\s+env|\bset\s*$|\benv\s*$|\$\{?[A-Z_]*(?:TOKEN|KEY|SECRET|PASS)[A-Z_]*\}?)",
            r"\b(?:AIza[A-Za-z0-9_-]{20,}|sk-[A-Za-z0-9_-]{12,}|gh[pousr]_[A-Za-z0-9_]{12,}|eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+)\b",
        ]).expect("valid audit diagnostic patterns")).is_match(value)
}

pub(crate) fn diagnostic_item(label: &str, value: &str, limit: usize) -> String {
    if sensitive_diagnostic(value) {
        return format!("{label}: [sensitive detail omitted; {} bytes]", value.len());
    }
    let mut preview = String::new();
    for character in value.chars() {
        let c = if character.is_control() && !matches!(character, '\n' | '\r' | '\t') {
            '�'
        } else {
            character
        };
        if preview.len() + c.len_utf8() > limit {
            break;
        }
        preview.push(c);
    }
    if preview.len() < value.len() {
        format!(
            "{label}: {preview}\n[preview limited; original {} bytes]",
            value.len()
        )
    } else if preview.is_empty() {
        format!("{label}: (empty)")
    } else {
        format!("{label}: {preview}")
    }
}

pub(crate) fn safe_audit_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 1024
        && !path.chars().any(char::is_control)
        && !crate::files::secret_path(std::path::Path::new(path))
        && !crate::files::contains_credentials(path.as_bytes())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RestoreRecoveryArgs {
    pub workspace_id: String,
    pub recovery_id: String,
    pub user_confirmed: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecoveryMetadata {
    version: u32,
    recovery_id: String,
    workspace_id: String,
    relative_path: String,
    deleted_at: String,
    is_directory: bool,
    kind: Option<String>,
}

pub(crate) fn restore_recovery_item(store: &Store, args: RestoreRecoveryArgs) -> Result<Value> {
    use cap_std::{
        ambient_authority,
        fs::{Dir, OpenOptions},
    };
    use std::{
        io::{self, Read, Write},
        path::{Path, PathBuf},
    };

    if !args.user_confirmed {
        return Err(RuntimeError::Input(
            "Restoring a Recovery Trash item requires explicit user confirmation".to_owned(),
        ));
    }
    if !valid_recovery_id(&args.recovery_id) || !valid_recovery_id(&args.workspace_id) {
        return Err(RuntimeError::Input("Recovery ID is invalid".to_owned()));
    }
    let _handoff = store.mcp_handoff.try_write().map_err(|_| {
        RuntimeError::Conflict("Wait for active MCP calls before restoring a file".to_owned())
    })?;
    if store
        .mcp_processes
        .has_active_in_workspace(&args.workspace_id)?
        || store
            .desktop_processes
            .blocks_workspace_mutation(&args.workspace_id)
        || store.legacy_writer_is_active(&args.workspace_id)?
    {
        return Err(RuntimeError::Conflict(
            "Another writer still owns this workspace".to_owned(),
        ));
    }
    let _mutation = store.enter_unleased_mutation(&args.workspace_id)?;
    let workspace = store
        .list_workspaces()?
        .into_iter()
        .find(|w| w.id == args.workspace_id)
        .ok_or_else(|| RuntimeError::NotFound("Workspace was not found".to_owned()))?;
    let files = crate::files::WorkspaceFiles::open(workspace)?;
    let mut connection = store.connection()?;
    let transaction =
        connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    crate::goals::verify_file_mutation_lease(&transaction, &args.workspace_id, "desktop", None)?;
    if crate::jobs::active_in_workspace(&transaction, &args.workspace_id)? {
        return Err(RuntimeError::Conflict(
            "A contained Engineering process is still active in this workspace".to_owned(),
        ));
    }

    let profile = Dir::open_ambient_dir(store.profile_dir(), ambient_authority())?;
    let item_path = PathBuf::from("recovery-trash")
        .join(&args.workspace_id)
        .join(&args.recovery_id);
    if profile.canonicalize(&item_path)? != item_path {
        return Err(RuntimeError::Denied(
            "Recovery directory is linked".to_owned(),
        ));
    }
    let item = profile.open_dir(&item_path)?;
    let mut metadata_text = String::new();
    recovery_regular_file(&item, Path::new("metadata.json"))?
        .take(64 * 1024 + 1)
        .read_to_string(&mut metadata_text)?;
    if metadata_text.len() > 64 * 1024 {
        return Err(RuntimeError::Limit(
            "Recovery metadata exceeds its limit".to_owned(),
        ));
    }
    let metadata: RecoveryMetadata = serde_json::from_str(&metadata_text)
        .map_err(|_| RuntimeError::Conflict("Recovery metadata is invalid".to_owned()))?;
    if !matches!(metadata.version, 1 | 2)
        || metadata.recovery_id != args.recovery_id
        || metadata.workspace_id != args.workspace_id
        || metadata.deleted_at.is_empty()
        || !matches!(
            metadata.kind.as_deref(),
            None | Some("deleted" | "replacement_backup")
        )
    {
        return Err(RuntimeError::Conflict(
            "Recovery metadata is invalid".to_owned(),
        ));
    }
    let replacement = metadata.kind.as_deref() == Some("replacement_backup");
    if replacement && metadata.is_directory {
        return Err(RuntimeError::Input(
            "Replacement backups must contain a file".to_owned(),
        ));
    }
    let relative = Path::new(&metadata.relative_path);
    if relative.is_absolute() {
        return Err(RuntimeError::Denied(
            "Recovery target escapes the workspace".to_owned(),
        ));
    }
    let relative = files.scoped_path(relative)?;
    let parent = relative
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let leaf = Path::new(
        relative
            .file_name()
            .ok_or_else(|| RuntimeError::Input("Choose a recovery target".to_owned()))?,
    );
    let root = files.directory();
    if parent != Path::new(".") {
        root.create_dir_all(parent)?;
        if root.canonicalize(parent)? != parent {
            return Err(RuntimeError::Denied(
                "Recovery target parent is linked".to_owned(),
            ));
        }
    }
    let target_dir = root.open_dir(parent)?;
    let existing = match target_dir.symlink_metadata(leaf) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if existing.is_some() && !replacement {
        return Err(RuntimeError::Conflict(
            "Restore target already exists; refusing to overwrite it".to_owned(),
        ));
    }
    let payload = Path::new("payload");
    let payload_metadata = item.symlink_metadata(payload)?;
    if payload_metadata.file_type().is_symlink()
        || (metadata.is_directory && !payload_metadata.is_dir())
        || (!metadata.is_directory && !payload_metadata.is_file())
    {
        return Err(RuntimeError::Conflict(
            "Recovery payload type does not match metadata".to_owned(),
        ));
    }
    let mut rollback_id: Option<String> = None;
    if metadata.is_directory {
        if item.canonicalize(payload)? != payload {
            return Err(RuntimeError::Denied(
                "Recovery directory is linked".to_owned(),
            ));
        }
        // The legacy runtime supports non-empty directory recovery. Create the
        // destination exclusively and retain the original payload on any error.
        target_dir.create_dir(leaf)?;
        crate::profiles::copy_recovery_tree(&item.open_dir(payload)?, &target_dir.open_dir(leaf)?)
            .map_err(|error| {
                RuntimeError::Conflict(format!(
                    "Directory restore did not finish; original recovery data was retained: {}",
                    error
                ))
            })?;
    } else {
        let temporary = PathBuf::from(format!(".lnwjud-restore-{}.tmp", uuid::Uuid::new_v4()));
        struct Staged<'a> {
            directory: &'a Dir,
            path: PathBuf,
        }
        impl Drop for Staged<'_> {
            fn drop(&mut self) {
                let _ = self.directory.remove_file(&self.path);
            }
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        let mut staged = target_dir.open_with(&temporary, &options)?;
        let temporary = Staged {
            directory: &target_dir,
            path: temporary,
        };
        io::copy(&mut recovery_regular_file(&item, payload)?, &mut staged)?;
        if let Some(existing) = &existing {
            if existing.file_type().is_symlink() || !existing.is_file() {
                return Err(RuntimeError::Conflict(
                    "Replacement restore target must be a regular file".to_owned(),
                ));
            }
            staged.set_permissions(existing.permissions())?;
        }
        staged.sync_all()?;
        drop(staged);
        if existing.is_some() {
            let rollback = uuid::Uuid::new_v4().to_string();
            let rollback_path = PathBuf::from("recovery-trash")
                .join(&args.workspace_id)
                .join(&rollback);
            profile.create_dir(&rollback_path)?;
            let saved = profile.open_dir(&rollback_path)?;
            let mut backup = saved.open_with("payload", &options)?;
            io::copy(&mut recovery_regular_file(&target_dir, leaf)?, &mut backup)?;
            backup.sync_all()?;
            drop(backup);
            let mut description = saved.open_with("metadata.json", &options)?;
            serde_json::to_writer_pretty(
                &mut description,
                &json!({
                    "version": 2, "recoveryId": rollback, "workspaceId": args.workspace_id,
                    "relativePath": relative, "deletedAt": now(), "isDirectory": false,
                    "kind": "replacement_backup",
                }),
            )
            .map_err(|_| RuntimeError::Unavailable)?;
            description.flush()?;
            description.sync_all()?;
            // Retain the rollback even if the subsequent replacement fails.
            if recovery_digest(recovery_regular_file(&target_dir, leaf)?)?
                != recovery_digest(recovery_regular_file(&saved, Path::new("payload"))?)?
            {
                return Err(RuntimeError::Conflict(
                    "Restore target changed while its rollback backup was staged".to_owned(),
                ));
            }
            target_dir.rename(&temporary.path, &target_dir, leaf)?;
            rollback_id = Some(rollback);
        } else {
            // No-clobber publication, including races with an external writer.
            target_dir.hard_link(&temporary.path, &target_dir, leaf)?;
        }
    }
    // The original recovery item is removed only after publishing the target.
    // A cleanup failure retains its data rather than silently losing it.
    // Windows cannot remove a directory while its capability handle is open.
    drop(item);
    let cleanup_pending = profile.remove_dir_all(&item_path).is_err();
    transaction.commit()?;
    Ok(json!({
        "restored": true,
        "path": relative,
        "rollbackRecoveryId": rollback_id,
        "cleanupPending": cleanup_pending,
    }))
}

fn recovery_regular_file(
    directory: &cap_std::fs::Dir,
    path: &std::path::Path,
) -> Result<cap_std::fs::File> {
    if !directory.symlink_metadata(path)?.is_file() || directory.canonicalize(path)? != path {
        return Err(RuntimeError::Denied(
            "Recovery payload must be an ordinary file".to_owned(),
        ));
    }
    let mut options = cap_std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = directory.open_with(path, &options)?;
    if !file.metadata()?.is_file() {
        return Err(RuntimeError::Denied(
            "Recovery payload must be an ordinary file".to_owned(),
        ));
    }
    Ok(file)
}

fn recovery_digest(mut file: cap_std::fs::File) -> Result<[u8; 32]> {
    use std::io::Read;
    let mut hash = Sha256::new();
    let mut bytes = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut bytes)?;
        if count == 0 {
            break;
        }
        hash.update(&bytes[..count]);
    }
    Ok(hash.finalize().into())
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use std::fs;

    #[test]
    fn replacement_recovery_restores_binary_and_retains_a_rollback() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let workspace = store.register_workspace(project.path())?;
        let original = [0x50, 0x4b, 0x03, 0x04, 0x00, 0x10];
        let replaced = [0x50, 0x4b, 0x03, 0x04, 0x00, 0x20];
        let target = project.path().join("report.docx");
        fs::write(&target, replaced)?;
        let recovery_id = uuid::Uuid::new_v4().to_string();
        let item = store
            .profile_dir()
            .join("recovery-trash")
            .join(&workspace.id)
            .join(&recovery_id);
        fs::create_dir_all(&item)?;
        let make_metadata = |kind: &str, path: &str| -> Result<()> {
            fs::write(
                item.join("metadata.json"),
                json!({
                    "version":2,"kind":kind,"recoveryId":recovery_id,"workspaceId":workspace.id,
                    "relativePath":path,"deletedAt":now(),"isDirectory":false
                })
                .to_string(),
            )?;
            Ok(())
        };
        fs::write(item.join("payload"), original)?;
        make_metadata("deleted", "report.docx")?;
        let args = |confirmed| RestoreRecoveryArgs {
            workspace_id: workspace.id.clone(),
            recovery_id: recovery_id.clone(),
            user_confirmed: confirmed,
        };
        assert!(restore_recovery_item(&store, args(false)).is_err());
        assert!(restore_recovery_item(&store, args(true)).is_err());
        assert_eq!(fs::read(&target)?, replaced);
        make_metadata("replacement_backup", "../outside.docx")?;
        assert!(restore_recovery_item(&store, args(true)).is_err());
        make_metadata("replacement_backup", "report.docx")?;
        let result = restore_recovery_item(&store, args(true))?;
        assert_eq!(result["restored"], true);
        assert_eq!(fs::read(&target)?, original);
        assert!(!item.exists());
        let rollback = result["rollbackRecoveryId"].as_str().unwrap();
        let backup = store
            .profile_dir()
            .join("recovery-trash")
            .join(&workspace.id)
            .join(rollback);
        assert_eq!(fs::read(backup.join("payload"))?, replaced);
        let summary = recovery_summary(
            &store,
            RecoverySummaryArgs {
                workspace_id: workspace.id.clone(),
            },
        )?;
        assert!(
            summary["trashItems"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["recoveryId"] == rollback && item["kind"] == "replacement_backup")
        );
        restore_recovery_item(
            &store,
            RestoreRecoveryArgs {
                workspace_id: workspace.id.clone(),
                recovery_id: rollback.to_owned(),
                user_confirmed: true,
            },
        )?;
        assert_eq!(fs::read(&target)?, replaced);
        let corrupt = store
            .profile_dir()
            .join("recovery-trash")
            .join(&workspace.id)
            .join("corrupt");
        fs::create_dir_all(&corrupt)?;
        fs::write(corrupt.join("metadata.json"), b"not json")?;
        let foreign = corrupt.with_file_name("foreign");
        fs::create_dir_all(&foreign)?;
        fs::write(
            foreign.join("metadata.json"),
            json!({
                "version": 2, "recoveryId": "wrong-id", "workspaceId": workspace.id,
                "relativePath": "report.docx", "deletedAt": now(), "isDirectory": false
            })
            .to_string(),
        )?;
        let before = recovery_summary(
            &store,
            RecoverySummaryArgs {
                workspace_id: workspace.id.clone(),
            },
        )?;
        assert_eq!(before["trashItems"].as_array().unwrap().len(), 1);
        assert_eq!(purge_recovery_trash(&store)?, 1);
        assert_eq!(purge_recovery_trash(&store)?, 0);
        assert!(corrupt.exists());
        assert!(foreign.exists());
        assert_eq!(fs::read(&target)?, replaced);

        // A legacy directory payload can contain real files, not only an empty folder.
        let folder = corrupt.with_file_name("folder-recovery");
        fs::create_dir_all(folder.join("payload/nested"))?;
        fs::write(folder.join("payload/nested/report.docx"), original)?;
        fs::write(
            folder.join("metadata.json"),
            json!({
                "version": 2, "recoveryId": "folder-recovery", "workspaceId": workspace.id,
                "relativePath": "restored-folder", "deletedAt": now(), "isDirectory": true
            })
            .to_string(),
        )?;
        let result = restore_recovery_item(
            &store,
            RestoreRecoveryArgs {
                workspace_id: workspace.id.clone(),
                recovery_id: "folder-recovery".to_owned(),
                user_confirmed: true,
            },
        )?;
        assert_eq!(result["restored"], true);
        assert_eq!(
            fs::read(project.path().join("restored-folder/nested/report.docx"))?,
            original
        );
        assert!(!folder.exists());
        Ok(())
    }
}

fn valid_recovery_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

pub(crate) fn export_work_log(store: &Store, row_ids: &[String], locale: &str) -> Result<String> {
    if row_ids.is_empty() || row_ids.len() > 5000 {
        return Err(RuntimeError::Input(
            "Invalid IPC payload: rowIds".to_owned(),
        ));
    }
    let connection = store.connection()?;
    let thai = locale == "th";
    let mut output = String::new();
    output.push_str(if thai {
        "บันทึกการทำงาน lnwjud\n"
    } else {
        "lnwjud work log\n"
    });
    for (index, row_id) in row_ids.iter().enumerate() {
        let reference = row_id
            .strip_prefix("audit:")
            .or_else(|| row_id.strip_prefix("inflight:"))
            .unwrap_or(row_id);
        if reference.is_empty() || reference.len() > 1024 {
            continue;
        }
        let row = connection
            .query_row(
                "SELECT a.timestamp, COALESCE(json_extract(a.metadata_json, '$.toolName'), a.action),
                        a.result_code, a.duration_ms, a.workspace_id,
                        json_extract(a.metadata_json, '$.goalId'),
                        json_extract(a.metadata_json, '$.errorMessage'),
                        json_extract(a.metadata_json, '$.phase'),
                        json_extract(a.metadata_json, '$.sessionId'),
                        json_extract(a.metadata_json, '$.activityTargetDetail')
                 FROM native_audit_events a
                 WHERE a.id = ?1 OR json_extract(a.metadata_json, '$.callId') = ?1
                 ORDER BY (a.id = ?1) DESC, a.timestamp DESC LIMIT 1",
                [reference],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, Option<String>>(6)?,
                        row.get::<_, Option<String>>(7)?,
                        row.get::<_, Option<String>>(8)?,
                        row.get::<_, Option<String>>(9)?,
                    ))
                },
            )
            .optional()?;
        output.push_str(&format!(
            "-------------------- #{} --------------------\n",
            index + 1
        ));
        let Some((
            timestamp,
            tool,
            result,
            duration,
            workspace,
            goal,
            error,
            phase,
            session,
            detail,
        )) = row
        else {
            output.push_str(if thai {
                "รายละเอียดไม่พร้อมใช้งาน: ไม่พบเหตุการณ์ที่เก็บไว้\n"
            } else {
                "Detail unavailable: the retained audit event no longer exists.\n"
            });
            continue;
        };
        output.push_str(&format!(
            "{timestamp}  {tool}  {}  {}ms\n",
            result.unwrap_or_else(|| "INCOMPLETE".to_owned()),
            duration.unwrap_or_default()
        ));
        if let Some(workspace) = workspace {
            output.push_str(&format!("workspace={workspace}\n"));
        }
        if let Some(goal) = goal {
            output.push_str(&format!("goal={goal}\n"));
        }
        if let Some(session) = session {
            output.push_str(&format!("session={session}\n"));
        }
        if let Some(detail) = detail
            .and_then(|value| serde_json::from_str::<Value>(&value).ok())
            .filter(valid_detail)
        {
            if let Some(items) = detail["items"].as_array() {
                for item in items.iter().filter_map(Value::as_str) {
                    if !crate::files::contains_credentials(item.as_bytes()) {
                        output.push_str(&format!("detail: {item}\n"));
                    }
                }
            }
        }
        if let Some(phase) = phase {
            output.push_str(&format!("phase={phase}\n"));
        }
        if let Some(error) = error {
            output.push_str(&format!("error={error}\n"));
        }
        output.push('\n');
    }
    Ok(output)
}

pub(crate) fn incident_rows(store: &Store) -> Result<Value> {
    let connection = store.connection()?;
    let mut statement = connection.prepare(
        "SELECT id, timestamp, workspace_id, action, result_code, duration_ms, metadata_json
         FROM native_audit_events ORDER BY timestamp DESC, id DESC LIMIT 500",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok(json!({
                "id": row.get::<_, String>(0)?,
                "timestamp": row.get::<_, String>(1)?,
                "workspaceId": row.get::<_, Option<String>>(2)?,
                "action": row.get::<_, String>(3)?,
                "resultCode": row.get::<_, Option<String>>(4)?,
                "durationMs": row.get::<_, Option<i64>>(5)?,
                "metadata": row.get::<_, Option<String>>(6)?
                    .and_then(|value| serde_json::from_str::<Value>(&value).ok()),
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Value::Array(rows))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RestoreTaskArgs {
    pub workspace_id: String,
    pub goal_id: String,
    pub goal_revision: i64,
    pub checkpoint_id: String,
    pub expected_current_hashes: std::collections::BTreeMap<String, String>,
    pub user_confirmed: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CancelTaskArgs {
    pub workspace_id: String,
    pub goal_id: String,
    pub task_id: String,
    pub provider: String,
    pub user_confirmed: bool,
}

pub(crate) fn restore_task_checkpoint(store: &Store, args: RestoreTaskArgs) -> Result<Value> {
    if !args.user_confirmed {
        return Err(RuntimeError::Input(
            "Checkpoint restore requires explicit confirmation".to_owned(),
        ));
    }
    if args.expected_current_hashes.is_empty() || args.expected_current_hashes.len() > 20 {
        return Err(RuntimeError::Input(
            "Restore requires hashes for 1–20 files".to_owned(),
        ));
    }
    let _handoff = store.mcp_handoff.try_write().map_err(|_| {
        RuntimeError::Conflict("Wait for active MCP calls before restoring a checkpoint".to_owned())
    })?;
    let _mutation = store.enter_unleased_mutation(&args.workspace_id)?;
    if store
        .mcp_processes
        .has_active_in_workspace(&args.workspace_id)?
        || store
            .desktop_processes
            .blocks_workspace_mutation(&args.workspace_id)
        || store.legacy_writer_is_active(&args.workspace_id)?
    {
        return Err(RuntimeError::Conflict(
            "Another writer still owns this workspace".to_owned(),
        ));
    }
    let workspace = store
        .list_workspaces()?
        .into_iter()
        .find(|workspace| workspace.id == args.workspace_id)
        .ok_or_else(|| RuntimeError::NotFound("Workspace was not found".to_owned()))?;
    let connection = store.connection()?;
    crate::goals::verify_file_mutation_lease(&connection, &args.workspace_id, "desktop", None)?;
    if crate::jobs::active_in_workspace(&connection, &args.workspace_id)? {
        return Err(RuntimeError::Conflict(
            "A contained Engineering process is still active in this workspace".to_owned(),
        ));
    }
    let goal: (i64, String) = connection
        .query_row(
            "SELECT revision, workspace_id FROM goals WHERE id = ?1",
            [&args.goal_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| RuntimeError::NotFound("Goal is unavailable".to_owned()))?;
    if goal.1 != args.workspace_id {
        return Err(RuntimeError::Denied(
            "Goal does not belong to the selected workspace".to_owned(),
        ));
    }
    if goal.0 != args.goal_revision {
        return Err(RuntimeError::Conflict(
            "Goal ownership or revision is stale".to_owned(),
        ));
    }
    let evidence: Option<String> = connection
        .query_row(
            "SELECT evidence_json FROM goal_checkpoints WHERE id = ?1 AND goal_id = ?2",
            params![args.checkpoint_id, args.goal_id],
            |row| row.get(0),
        )
        .optional()?;
    drop(connection);
    let evidence = evidence.ok_or_else(|| {
        RuntimeError::NotFound("Checkpoint is missing or outside the selected workspace".to_owned())
    })?;
    let evidence: Value = serde_json::from_str(&evidence).unwrap_or_else(|_| json!([]));
    let checkpoint_ids: Vec<String> = evidence
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry["value"].as_str())
        .filter_map(|value| value.strip_prefix("file-checkpoint:"))
        .map(str::to_owned)
        .collect();
    let coverage_error = || {
        RuntimeError::Conflict(
            "Checkpoint has no verified Goal relationship or full current-hash coverage".to_owned(),
        )
    };
    if checkpoint_ids.is_empty() || checkpoint_ids.len() != args.expected_current_hashes.len() {
        return Err(coverage_error());
    }
    let files = crate::files::WorkspaceFiles::open(workspace)?;
    let path_key = |path: &std::path::Path| -> Result<String> {
        let relative = files.scoped_path(path)?;
        Ok(relative.to_string_lossy().replace('\\', "/"))
    };
    let mut expected = BTreeMap::new();
    for (path, hash) in &args.expected_current_hashes {
        if hash.len() != 64
            || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            || expected
                .insert(path_key(std::path::Path::new(path))?, hash)
                .is_some()
        {
            return Err(coverage_error());
        }
    }
    let mut seen = BTreeSet::new();
    for id in &checkpoint_ids {
        let (header, _) = crate::file_checkpoints::recover(store, &args.workspace_id, id)?;
        let key = path_key(&header.path)?;
        if !seen.insert(key.clone()) {
            return Err(coverage_error());
        }
        let hash = expected.get(&key).ok_or_else(&coverage_error)?;
        if !header.replacement_sha256.eq_ignore_ascii_case(hash)
            || !crate::file_edit::observed_sha256(&files, &header.path)?.eq_ignore_ascii_case(hash)
        {
            return Err(RuntimeError::Conflict(
                "Checkpoint restore conflict detected".to_owned(),
            ));
        }
    }
    let mut paths = Vec::new();
    let mut rollback = None;
    for id in checkpoint_ids {
        let written = crate::file_edit::restore_confirmed(
            store,
            &files,
            "desktop",
            args.workspace_id.clone(),
            id,
            true,
        )?;
        paths.push(written.path.to_string_lossy().into_owned());
        if rollback.is_none() {
            rollback = written.checkpoint_id.map(|id| id.to_string());
        }
    }
    Ok(json!({
        "restored": true,
        "paths": paths,
        "rollbackCheckpointId": rollback,
    }))
}

pub(crate) fn cancel_goal_task(store: &Store, args: CancelTaskArgs) -> Result<Value> {
    if !args.user_confirmed {
        return Err(RuntimeError::Input(
            "Cancellation requires explicit confirmation".to_owned(),
        ));
    }
    let connection = store.connection()?;
    let tracked: Option<String> = connection
        .query_row(
            "SELECT tracked_tasks_json FROM goals WHERE id = ?1 AND workspace_id = ?2",
            params![args.goal_id, args.workspace_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(tracked) = tracked else {
        return Err(RuntimeError::Denied(
            "Goal does not belong to selected workspace".to_owned(),
        ));
    };
    let tasks: Value = serde_json::from_str(&tracked).unwrap_or_else(|_| json!([]));
    let Some(task) = tasks.as_array().into_iter().flatten().find(|task| {
        task["taskId"].as_str() == Some(args.task_id.as_str())
            && task["provider"].as_str() == Some(args.provider.as_str())
    }) else {
        return Ok(json!({ "taskId": args.task_id, "status": "not_found" }));
    };
    if task["role"].as_str() != Some("blocking_job") || task["cancelWithGoal"] != true {
        return Ok(json!({ "taskId": args.task_id, "status": "skipped" }));
    }
    Ok(json!({
        "taskId": args.task_id,
        "status": "failed",
        "error": "The native runtime does not own a live cancellable provider for this tracked task",
    }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RecoverySummaryArgs {
    pub workspace_id: String,
}

fn recovery_metadata(
    profile: &cap_std::fs::Dir,
    path: &std::path::Path,
    workspace: &str,
    id: &str,
) -> Result<RecoveryMetadata> {
    use std::io::Read;
    if !valid_recovery_id(workspace)
        || !valid_recovery_id(id)
        || profile.canonicalize(path)? != path
    {
        return Err(RuntimeError::Denied(
            "Recovery directory is linked or invalid".to_owned(),
        ));
    }
    let item = profile.open_dir(path)?;
    let mut text = String::new();
    recovery_regular_file(&item, std::path::Path::new("metadata.json"))?
        .take(64 * 1024 + 1)
        .read_to_string(&mut text)?;
    if text.len() > 64 * 1024 {
        return Err(RuntimeError::Limit(
            "Recovery metadata exceeds its limit".to_owned(),
        ));
    }
    let metadata: RecoveryMetadata = serde_json::from_str(&text)
        .map_err(|_| RuntimeError::Conflict("Recovery metadata is invalid".to_owned()))?;
    if !matches!(metadata.version, 1 | 2)
        || metadata.workspace_id != workspace
        || metadata.recovery_id != id
        || metadata.deleted_at.is_empty()
        || !matches!(
            metadata.kind.as_deref(),
            None | Some("deleted" | "replacement_backup")
        )
        || (metadata.is_directory && metadata.kind.as_deref() == Some("replacement_backup"))
    {
        return Err(RuntimeError::Conflict(
            "Recovery metadata is invalid".to_owned(),
        ));
    }
    Ok(metadata)
}

fn recovery_directory_names(
    profile: &cap_std::fs::Dir,
    path: &std::path::Path,
) -> Result<Vec<String>> {
    let metadata = match profile.symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_dir() || profile.canonicalize(path)? != path {
        return Err(RuntimeError::Denied(
            "Recovery directory is linked or invalid".to_owned(),
        ));
    }
    let directory = profile.open_dir(path)?;
    let mut names = Vec::new();
    for entry in directory.entries()? {
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && let Ok(name) = entry.file_name().into_string()
            && valid_recovery_id(&name)
        {
            names.push(name);
        }
    }
    names.sort_unstable();
    Ok(names)
}

pub(crate) fn purge_recovery_trash(store: &Store) -> Result<u64> {
    use cap_std::{ambient_authority, fs::Dir};
    use std::path::Path;
    let _handoff = store.mcp_handoff.try_write().map_err(|_| {
        RuntimeError::Conflict("Wait for active MCP calls before deleting recovery data".to_owned())
    })?;
    let profile = Dir::open_ambient_dir(store.profile_dir(), ambient_authority())?;
    let root = Path::new("recovery-trash");
    let mut deleted = 0;
    for workspace in recovery_directory_names(&profile, root)? {
        let workspace_root = root.join(&workspace);
        for id in recovery_directory_names(&profile, &workspace_root)? {
            let item = workspace_root.join(&id);
            // Do not remove corrupt, foreign, or linked recovery records.
            if recovery_metadata(&profile, &item, &workspace, &id).is_ok() {
                profile.remove_dir_all(&item)?;
                deleted += 1;
            }
        }
    }
    Ok(deleted)
}

pub(crate) fn recovery_summary(store: &Store, args: RecoverySummaryArgs) -> Result<Value> {
    use cap_std::{ambient_authority, fs::Dir};
    use std::path::Path;
    if !valid_recovery_id(&args.workspace_id) {
        return Err(RuntimeError::Input(
            "Recovery workspace ID is invalid".to_owned(),
        ));
    }
    let profile = Dir::open_ambient_dir(store.profile_dir(), ambient_authority())?;
    let root = Path::new("recovery-trash");
    let workspace_root = root.join(&args.workspace_id);
    let mut trash = Vec::new();
    for id in recovery_directory_names(&profile, &workspace_root)? {
        let item = workspace_root.join(&id);
        let Ok(metadata) = recovery_metadata(&profile, &item, &args.workspace_id, &id) else {
            continue;
        };
        let payload = item.join("payload");
        let payload_available = profile.symlink_metadata(&payload).is_ok_and(|meta| {
            if metadata.is_directory {
                meta.is_dir()
            } else {
                meta.is_file()
            }
        }) && profile
            .canonicalize(&payload)
            .is_ok_and(|resolved| resolved == payload);
        trash.push(json!({
            "recoveryId": metadata.recovery_id,
            "workspaceId": metadata.workspace_id,
            "relativePath": metadata.relative_path,
            "deletedAt": metadata.deleted_at,
            "isDirectory": metadata.is_directory,
            "payloadAvailable": payload_available,
            "kind": metadata.kind.unwrap_or_else(|| "deleted".to_owned()),
        }));
    }
    let checkpoints = crate::file_checkpoints::desktop_list(store, &args.workspace_id)?;
    Ok(json!({
        "trashRoot": profile.symlink_metadata(root).is_ok_and(|meta| meta.is_dir())
            .then(|| store.profile_dir().join(root).to_string_lossy().into_owned()),
        "trashItems": trash,
        "checkpoints": checkpoints,
    }))
}

fn now() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_default()
}

#[cfg(test)]
mod task_restore_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn restore_requires_complete_current_hashes_before_any_write() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let root = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        crate::store::write_setting(&*store.connection()?, "permission_profile", "balanced")?;
        let workspace = store.register_workspace(root.path())?;
        let hash = |bytes: &[u8]| hex::encode(Sha256::digest(bytes));
        let current_hash = hash(b"after");
        let mut evidence = Vec::new();
        for name in ["a.txt", "b.txt"] {
            std::fs::write(root.path().join(name), b"after")?;
            let id = crate::file_checkpoints::stage(
                &store,
                &workspace.id,
                Path::new(name),
                b"before",
                &hash(b"before"),
                &current_hash,
            )?
            .retain();
            evidence.push(json!({"kind":"note","value":format!("file-checkpoint:{id}")}));
        }
        let goal = store.run_goal(&workspace.id, "fixture", serde_json::from_value(json!({
            "goalKey":"restore-fixture","objective":"Restore checkpoint safely","scheduledContinuation":"off"
        })).unwrap())?;
        let updated = store.checkpoint_goal(&workspace.id, "fixture", serde_json::from_value(json!({
            "goalId":goal["goalId"],"leaseToken":goal["leaseToken"],"expectedRevision":goal["revision"],
            "currentPhase":"fixture","summary":"fixture","nextAction":"restore","evidence":evidence,"releaseLease":true
        })).unwrap())?;
        let goal_id = goal["goalId"].as_str().unwrap().to_owned();
        let checkpoint_id: String = store.connection()?.query_row(
            "SELECT id FROM goal_checkpoints WHERE goal_id = ?1 ORDER BY revision DESC LIMIT 1",
            [&goal_id],
            |r| r.get(0),
        )?;
        let make_args = |hashes| RestoreTaskArgs {
            workspace_id: workspace.id.clone(),
            goal_id: goal_id.clone(),
            goal_revision: updated["revision"].as_i64().unwrap(),
            checkpoint_id: checkpoint_id.clone(),
            expected_current_hashes: hashes,
            user_confirmed: true,
        };
        let complete = BTreeMap::from([
            ("a.txt".to_owned(), current_hash.clone()),
            ("b.txt".to_owned(), current_hash.clone()),
        ]);
        assert!(
            restore_task_checkpoint(
                &store,
                make_args(BTreeMap::from([("a.txt".to_owned(), current_hash.clone())]))
            )
            .is_err()
        );
        std::fs::write(root.path().join("b.txt"), b"external")?;
        assert!(restore_task_checkpoint(&store, make_args(complete.clone())).is_err());
        assert_eq!(std::fs::read(root.path().join("a.txt"))?, b"after");
        assert_eq!(std::fs::read(root.path().join("b.txt"))?, b"external");
        std::fs::write(root.path().join("b.txt"), b"after")?;
        let other = Store::open(profile.path())?;
        let permit = other.mutation_gate.enter(&workspace.id)?;
        assert!(restore_task_checkpoint(&store, make_args(complete.clone())).is_err());
        drop(permit);
        let result = restore_task_checkpoint(&store, make_args(complete))?;
        assert_eq!(result["restored"], true);
        assert!(result["rollbackCheckpointId"].is_string());
        assert_eq!(std::fs::read(root.path().join("a.txt"))?, b"before");
        assert_eq!(std::fs::read(root.path().join("b.txt"))?, b"before");
        Ok(())
    }
}
