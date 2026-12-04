use std::net::{Ipv4Addr, TcpListener};

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;

use crate::{
    Result, RuntimeError, activity::Activity, files::WorkspaceFiles, git, mcp, store::Store,
};

const MAX_ROWS: usize = 80;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Page {
    Workflows,
    Tools,
    Git,
    WorkLog,
    Live,
    Doctor,
}

pub(crate) fn activity_summary(state: &Store) -> Result<Value> {
    let (active, recent) = state.activity.view()?;
    let database = state.connection()?;
    let mut work_log =
        crate::desktop_ext::native_work_log_rows(&database, None, None, MAX_ROWS as u16)?;
    let mut sessions = crate::desktop_ext::native_work_log_sessions(&database)?;
    let mut audit: Vec<Value> = recent
        .iter()
        .map(|entry| {
            json!({
                "id": entry.id,
                "timestamp": entry.timestamp.format(&Rfc3339).unwrap_or_default(),
                "action": entry.action,
                "resultCode": result_code(entry),
            })
        })
        .collect();
    let mut legacy_count = 0usize;
    if has_legacy_audit(&database)? {
        let count = database.query_row("SELECT count(*) FROM audit_events", [], |row| {
            row.get::<_, i64>(0)
        })?;
        legacy_count = usize::try_from(count).map_err(|_| RuntimeError::Unavailable)?;
        sessions.extend(legacy_sessions(&database)?);
        for entry in legacy_work_log(&database, None, None, MAX_ROWS as u16)? {
            audit.push(json!({
                "id": entry["id"],
                "timestamp": entry["timestamp"],
                "action": entry["toolName"],
                "resultCode": entry["resultCode"],
            }));
            work_log.push(entry);
        }
    }
    let in_flight: Vec<Value> = active
        .iter()
        .map(|entry| {
            let call_id = entry.id.to_string();
            let detail = work_log.iter().find(|row| row["callId"].as_str() == Some(call_id.as_str()));
            json!({
                "callId": entry.id,
                "toolName": entry.action,
                "startedAt": entry.timestamp.format(&Rfc3339).unwrap_or_default(),
                "targetSummary": detail.map(|row| row["targetSummary"].clone()).unwrap_or(Value::Null),
                "targetDetail": detail.map(|row| row["targetDetail"].clone()).unwrap_or_else(|| target_summary(None)),
                "workspaceId": entry.workspace,
                "sessionId": entry.session_id,
            })
        })
        .collect();
    // Active calls are already represented by inFlight, including their audit detail.
    // Keep historical incomplete calls, but avoid rendering a duplicate TASK row.
    work_log.retain(|row| {
        row["kind"] != "task"
            || !active
                .iter()
                .any(|entry| row["callId"].as_str() == Some(entry.id.to_string().as_str()))
    });
    work_log.sort_by(|a, b| b["timestamp"].as_str().cmp(&a["timestamp"].as_str()));
    work_log.truncate(MAX_ROWS);
    sessions.sort_by(|a, b| {
        b["lastActivityAt"]
            .as_str()
            .cmp(&a["lastActivityAt"].as_str())
    });
    sessions.truncate(MAX_ROWS);
    Ok(json!({
        "workLogSessions": sessions,
        "auditEventCount": legacy_count.saturating_add(recent.len()),
        "recentAuditEvents": audit,
        "workLog": work_log,
        "inFlight": in_flight,
    }))
}

fn has_legacy_audit(database: &Connection) -> Result<bool> {
    Ok(database.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'audit_events')",
        [],
        |row| row.get(0),
    )?)
}

fn has_legacy_sessions(database: &Connection) -> Result<bool> {
    Ok(database.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('audit_events') WHERE name = 'session_id')",
        [],
        |row| row.get(0),
    )?)
}

pub(crate) fn legacy_work_log_sessions(state: &Store) -> Result<Vec<Value>> {
    let database = state.connection()?;
    let mut sessions = crate::desktop_ext::native_work_log_sessions(&database)?;
    sessions.extend(legacy_sessions(&database)?);
    Ok(sessions)
}

fn legacy_sessions(database: &Connection) -> Result<Vec<Value>> {
    if !has_legacy_sessions(database)? {
        return Ok(Vec::new());
    }
    let mut query = database.prepare_cached(
        "SELECT session_id, workspace_id, min(timestamp), max(timestamp) FROM audit_events a
         WHERE length(session_id) BETWEEN 1 AND 128
         AND NOT EXISTS (SELECT 1 FROM native_work_log_cutoffs c
             WHERE (c.workspace_id = '' OR c.workspace_id = a.workspace_id)
               AND (c.session_id = '' OR c.session_id = a.session_id)
               AND julianday(a.timestamp) <= julianday(c.cleared_at))
         GROUP BY session_id, workspace_id ORDER BY max(timestamp) DESC LIMIT 80",
    )?;
    let rows = query.query_map([], |row| {
        Ok(json!({
            "sessionId": row.get::<_, String>(0)?,
            "workspaceId": row.get::<_, Option<String>>(1)?,
            "startedAt": row.get::<_, String>(2)?,
            "lastActivityAt": row.get::<_, String>(3)?,
        }))
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub(crate) fn legacy_work_log(
    database: &Connection,
    workspace: Option<&str>,
    requested_session: Option<&str>,
    limit: u16,
) -> Result<Vec<Value>> {
    if !has_legacy_audit(database)? {
        return Ok(Vec::new());
    }
    let session = if has_legacy_sessions(database)? {
        "a.session_id"
    } else {
        "NULL"
    };
    let mut query = database.prepare_cached(&format!(
        "SELECT substr(id,1,128), substr(timestamp,1,64), substr(action,1,128),
                substr(result_code,1,64), duration_ms, substr(workspace_id,1,128),
                substr({session},1,128), substr(target_summary,1,280)
         FROM audit_events a WHERE (?2 IS NULL OR workspace_id = ?2)
         AND (?3 IS NULL OR {session} = ?3)
         AND NOT EXISTS (SELECT 1 FROM native_work_log_cutoffs c
             WHERE (c.workspace_id = '' OR c.workspace_id = a.workspace_id)
               AND (c.session_id = '' OR c.session_id = {session})
               AND julianday(a.timestamp) <= julianday(c.cleared_at))
         ORDER BY timestamp DESC, id DESC LIMIT ?1"
    ))?;
    let rows = query.query_map(
        params![i64::from(limit), workspace, requested_session],
        |row| {
            let code: String = row.get(3)?;
            let target: Option<String> = row.get(7)?;
            Ok(json!({
                "id": row.get::<_, String>(0)?,
                "timestamp": row.get::<_, String>(1)?,
                "kind": work_log_kind(&code),
                "toolName": row.get::<_, String>(2)?,
                "resultCode": code,
                "errorMessage": null,
                "targetSummary": target,
                "targetDetail": target_summary(target.as_deref()),
                "durationMs": row.get::<_, i64>(4)?.max(0),
                "workspaceId": row.get::<_, Option<String>>(5)?,
                "sessionId": row.get::<_, Option<String>>(6)?,
            }))
        },
    )?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn work_log_kind(code: &str) -> &'static str {
    match code {
        "STARTED" | "RUNNING" => "task",
        "OK" | "SUCCESS" | "COMPLETED" => "result",
        _ => "error",
    }
}

fn result_code(entry: &Activity) -> &'static str {
    entry.result_code.unwrap_or("STARTED")
}

fn target_summary(target: Option<&str>) -> Value {
    json!({
        "detailRef": null,
        "itemCount": usize::from(target.is_some()),
        "preview": target.into_iter().collect::<Vec<_>>(),
        "legacyIncomplete": target.is_some(),
    })
}

pub(crate) fn native_work_log(entry: &Activity) -> Value {
    let code = result_code(entry);
    json!({
        "id": entry.id,
        "callId": entry.id,
        "timestamp": entry.timestamp.format(&Rfc3339).unwrap_or_default(),
        "kind": work_log_kind(code),
        "toolName": entry.action,
        "resultCode": code,
        "errorMessage": null,
        "targetSummary": null,
        "targetDetail": target_summary(None),
        "durationMs": u64::try_from(entry.elapsed_ms).unwrap_or(u64::MAX),
        "workspaceId": entry.workspace,
        "sessionId": entry.session_id,
    })
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct View {
    pub rows: Vec<Row>,
    pub truncated: bool,
}

#[derive(Serialize)]
pub(crate) struct Row {
    pub title: String,
    pub detail: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<&'static str>,
}

impl Row {
    pub fn new(
        title: impl Into<String>,
        detail: impl Into<String>,
        status: impl Into<String>,
    ) -> Self {
        Self {
            title: title.into(),
            detail: detail.into(),
            status: status.into(),
            id: None,
        }
    }

    fn check(id: &'static str, title: &str, detail: impl Into<String>, passed: bool) -> Self {
        Self {
            id: Some(id),
            ..Self::new(title, detail, if passed { "passed" } else { "failed" })
        }
    }
}

pub(crate) fn get(
    state: &Store,
    page: Page,
    workspace: Option<&str>,
    mcp_running: bool,
) -> Result<View> {
    let rows = match page {
        Page::Tools => mcp::tools_for_profile(state)
            .into_iter()
            .map(|tool| {
                Row::new(
                    tool.name.as_ref(),
                    tool.description.as_deref().unwrap_or_default(),
                    "available",
                )
            })
            .collect(),
        Page::Git => match workspace {
            Some(id) => {
                let workspace = state
                    .list_workspaces()?
                    .into_iter()
                    .find(|workspace| workspace.id == id)
                    .ok_or_else(|| RuntimeError::NotFound("Workspace was not found".to_owned()))?;
                let status = git::status(&WorkspaceFiles::open(workspace)?)?;
                return Ok(View {
                    truncated: status.truncated || status.entries.len() > MAX_ROWS,
                    rows: status
                        .entries
                        .into_iter()
                        .take(MAX_ROWS)
                        .map(|entry| {
                            Row::new(entry.path, entry.old_path.unwrap_or_default(), entry.kind)
                        })
                        .collect(),
                });
            }
            None => Vec::new(),
        },
        Page::Workflows => {
            let database = state.connection()?;
            let mut query = database.prepare_cached(
                "SELECT substr(objective, 1, 180), substr(next_action, 1, 360), status
                 FROM goals
                 WHERE workspace_id = coalesce(?1, workspace_id)
                 ORDER BY updated_at DESC, id LIMIT ?2",
            )?;
            query
                .query_map(params![workspace, MAX_ROWS as i64 + 1], |row| {
                    Ok(Row::new(
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        }
        Page::Live => state
            .activity
            .recent(workspace)?
            .into_iter()
            .map(|entry| {
                let date = entry
                    .timestamp
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap_or_default();
                Row::new(
                    entry.action,
                    format!("{date} · {} ms", entry.elapsed_ms),
                    if entry.outcome == Some(true) {
                        "passed"
                    } else {
                        "failed"
                    },
                )
            })
            .collect(),
        Page::WorkLog => {
            let database = state.connection()?;
            let exists: bool = database.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'audit_events')",
                [],
                |row| row.get(0),
            )?;
            if !exists {
                return Ok(View::default());
            }
            let mut query = database.prepare_cached(
                "SELECT substr(action, 1, 96), substr(coalesce(target_summary, ''), 1, 280), timestamp, substr(result_code, 1, 64)
                 FROM audit_events
                 WHERE ?1 IS NULL OR workspace_id = ?1
                 ORDER BY timestamp DESC, id DESC LIMIT ?2",
            )?;
            query
                .query_map(params![workspace, MAX_ROWS as i64 + 1], |row| {
                    let target: String = row.get(1)?;
                    let timestamp: String = row.get(2)?;
                    let detail = if target.is_empty() {
                        timestamp
                    } else {
                        format!("{timestamp} · {target}")
                    };
                    Ok(Row::new(
                        row.get::<_, String>(0)?,
                        detail,
                        row.get::<_, String>(3)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        }
        Page::Doctor => doctor_checks(state, mcp_running)?,
    };
    Ok(View {
        truncated: rows.len() > MAX_ROWS,
        rows: rows.into_iter().take(MAX_ROWS).collect(),
    })
}

pub(crate) fn configured_mcp_port(state: &Store) -> Result<u16> {
    let environment = std::env::var("LNWJUD_MCP_PORT").ok();
    let stored = state.setting("mcp_http_port")?;
    let value = environment.as_deref().or(stored.as_deref()).unwrap_or("");
    let port = crate::store::parse_integer(value, 0, u32::from(u16::MAX)).ok_or_else(|| {
        RuntimeError::Input("MCP port must be a number between 0 and 65535".to_owned())
    })?;
    let is_old_automatic_port = port == 18_765
        && environment.is_none()
        && state.setting("mcp_http_port_auto_migration_v1")?.as_deref() != Some("1");
    Ok(if port == 5_000 || is_old_automatic_port {
        0
    } else {
        port as u16
    })
}

fn doctor_checks(state: &Store, mcp_running: bool) -> Result<Vec<Row>> {
    let database: String = state
        .connection()?
        .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    let database_ok = database == "ok";
    let host_ok = cfg!(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux"
    )) && cfg!(any(target_arch = "x86_64", target_arch = "aarch64"));
    let search_ok =
        globset::Glob::new("**/lnwjud.sqlite").is_ok() && regex::Regex::new(r"^lnwjud$").is_ok();
    let (port_detail, port_ok) = if mcp_running {
        ("The app owns the local MCP listener".to_owned(), true)
    } else {
        match configured_mcp_port(state) {
            Ok(port) => match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
                Ok(_) => (
                    if port == 0 {
                        "An automatic loopback port is available".to_owned()
                    } else {
                        format!("Loopback port {port} is available")
                    },
                    true,
                ),
                Err(error) => (error.to_string(), false),
            },
            Err(error) => (error.to_string(), false),
        }
    };
    Ok(vec![
        Row::check(
            "os",
            "Operating system",
            format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
            host_ok,
        ),
        Row::check("database", "SQLite", database, database_ok),
        Row::check(
            "native_search",
            "Native search",
            "Rust glob and regex engines",
            search_ok,
        ),
        Row::check("mcp-port", "MCP port", port_detail, port_ok),
    ])
}
