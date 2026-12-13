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

/// Projects one Work Log row from either audit source.
///
/// Native rows (`desktop_ext::native_work_log_rows`) and migrated rows
/// (`legacy_work_log`) share the same JSON field names, so the page can merge
/// both into a single newest-first timeline. The returned timestamp orders the
/// merge; both queries already apply the persisted cutoffs themselves.
fn work_log_page_row(entry: Value) -> (String, Row) {
    let text = |key: &str, max: usize| -> String {
        entry[key]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(max)
            .collect()
    };
    let timestamp = text("timestamp", 64);
    let target = text("targetSummary", 280);
    let detail = if target.is_empty() {
        timestamp.clone()
    } else {
        format!("{timestamp} · {target}")
    };
    (
        timestamp,
        Row::new(text("toolName", 96), detail, text("resultCode", 64)),
    )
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
#[serde(rename_all = "camelCase")]
pub(crate) struct Row {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<f64>,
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
            checked_at: None,
            duration_ms: None,
        }
    }

    fn check(
        id: &'static str,
        title: &str,
        detail: impl Into<String>,
        passed: bool,
        started: std::time::Instant,
    ) -> Self {
        Self {
            duration_ms: Some(started.elapsed().as_secs_f64() * 1000.0),
            checked_at: time::OffsetDateTime::now_utc().format(&Rfc3339).ok(),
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
            // A profile that has used the native runtime writes its calls to
            // native_audit_events only. Reading the migrated audit_events table
            // alone left the page permanently empty after first migration, so
            // both sources are merged into one newest-first timeline.
            let database = state.connection()?;
            let limit = MAX_ROWS as u16 + 1;
            let mut rows: Vec<(String, Row)> =
                crate::desktop_ext::native_work_log_rows(&database, workspace, None, limit)?
                    .into_iter()
                    .map(work_log_page_row)
                    .collect();
            rows.extend(
                legacy_work_log(&database, workspace, None, limit)?
                    .into_iter()
                    .map(work_log_page_row),
            );
            rows.sort_by(|left, right| right.0.cmp(&left.0));
            rows.truncate(MAX_ROWS + 1);
            rows.into_iter().map(|(_, row)| row).collect()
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
    configured_mcp_port_with(state, environment.as_deref())
}

/// Resolves the configured MCP port for an explicit environment value.
///
/// The environment is a parameter instead of a `std::env` read so the legacy
/// rewrite can be tested without mutating process state under edition 2024.
fn configured_mcp_port_with(state: &Store, environment: Option<&str>) -> Result<u16> {
    let stored = state.setting("mcp_http_port")?;
    let value = environment.or(stored.as_deref()).unwrap_or("");
    let port = crate::store::parse_integer(value, 0, u32::from(u16::MAX)).ok_or_else(|| {
        RuntimeError::Input("MCP port must be a number between 0 and 65535".to_owned())
    })?;
    // 5000 and the retired 18765 automatic port are stored markers for "pick a
    // free loopback port". An operator who sets LNWJUD_MCP_PORT=5000 chose the
    // port explicitly, so the rewrite must only apply to the stored value.
    let legacy_automatic = environment.is_none()
        && (port == 5_000
            || (port == 18_765
                && state.setting("mcp_http_port_auto_migration_v1")?.as_deref() != Some("1")));
    Ok(if legacy_automatic { 0 } else { port as u16 })
}

fn doctor_checks(state: &Store, mcp_running: bool) -> Result<Vec<Row>> {
    use std::time::Instant;
    let started = Instant::now();
    let result = state.connection().and_then(|connection| {
        Ok(connection.query_row("PRAGMA quick_check(1)", [], |row| row.get::<_, String>(0))?)
    });
    let database = match result {
        Ok(detail) => Row::check("database", "SQLite", &detail, detail == "ok", started),
        Err(_) => Row::check(
            "database",
            "SQLite",
            "Cannot verify database integrity",
            false,
            started,
        ),
    };
    let started = Instant::now();
    let host_ok = cfg!(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux"
    )) && cfg!(any(target_arch = "x86_64", target_arch = "aarch64"));
    let host = Row::check(
        "os",
        "Operating system",
        format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        host_ok,
        started,
    );
    let started = Instant::now();
    let search_ok =
        globset::Glob::new("**/lnwjud.sqlite").is_ok() && regex::Regex::new(r"^lnwjud$").is_ok();
    let search = Row::check(
        "native_search",
        "Native search",
        "Rust glob and regex engines",
        search_ok,
        started,
    );
    let started = Instant::now();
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
        host,
        database,
        search,
        Row::check("mcp-port", "MCP port", port_detail, port_ok, started),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn native_row(
        connection: &Connection,
        id: &str,
        timestamp: &str,
        workspace: &str,
        tool: &str,
        target: Option<&str>,
        session: &str,
    ) -> Result<()> {
        let metadata = json!({
            "toolName": tool,
            "callId": id,
            "phase": "completed",
            "sessionId": session,
            "transport": "local_stdio",
            "activityTargetDetail": target.map(|target| json!({
                "kind": "files",
                "items": [target],
            })),
        });
        connection.execute(
            "INSERT INTO native_audit_events
                (id, timestamp, actor_id, actor_name, workspace_id, action, target_summary,
                 permission_decision, result_code, duration_ms, metadata_json)
             VALUES (?1, ?2, 'desktop', '@lnwjud', ?3, ?4, NULL, 'allow', 'SUCCESS', 12, ?5)",
            rusqlite::params![
                id,
                timestamp,
                workspace,
                format!("mcp_tool:{tool}"),
                metadata.to_string()
            ],
        )?;
        Ok(())
    }

    fn legacy_rows(
        connection: &Connection,
        rows: &[(&str, &str, &str, Option<&str>)],
    ) -> Result<()> {
        connection.execute_batch(
            "CREATE TABLE audit_events (
                id TEXT PRIMARY KEY, timestamp TEXT NOT NULL, action TEXT NOT NULL,
                result_code TEXT NOT NULL, duration_ms INTEGER NOT NULL,
                workspace_id TEXT, session_id TEXT, target_summary TEXT
            );",
        )?;
        for (id, timestamp, action, target) in rows {
            connection.execute(
                "INSERT INTO audit_events VALUES (?1, ?2, ?3, 'SUCCESS', 7,
                    'profile-workspace', 'legacy-session', ?4)",
                rusqlite::params![id, timestamp, action, target],
            )?;
        }
        Ok(())
    }

    #[test]
    fn work_log_shows_native_calls_without_a_migrated_audit_table() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let store = Store::open(fixture.path())?;
        {
            let connection = store.connection()?;
            native_row(
                &connection,
                "native-1",
                "2026-02-01T10:00:00Z",
                "profile-workspace",
                "read_file",
                Some("native.txt"),
                "native-session",
            )?;
        }

        // A profile that only ever ran the native runtime has no audit_events
        // table. The page used to return an empty view because it queried the
        // migrated table alone.
        let view = get(&store, Page::WorkLog, None, false)?;
        assert_eq!(view.rows.len(), 1);
        assert_eq!(view.rows[0].title, "read_file");
        assert_eq!(view.rows[0].status, "SUCCESS");
        assert!(
            view.rows[0].detail.contains("2026-02-01T10:00:00Z")
                && view.rows[0].detail.contains("native.txt")
        );
        Ok(())
    }

    #[test]
    fn work_log_merges_both_sources_newest_first_and_applies_cutoffs() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let store = Store::open(fixture.path())?;
        {
            let connection = store.connection()?;
            legacy_rows(
                &connection,
                &[(
                    "legacy-1",
                    "2026-01-01T00:00:00Z",
                    "git_status",
                    Some("legacy.txt"),
                )],
            )?;
            native_row(
                &connection,
                "native-new",
                "2026-03-01T00:00:00Z",
                "profile-workspace",
                "write_file",
                None,
                "cleared-session",
            )?;
            native_row(
                &connection,
                "native-old",
                "2026-02-01T00:00:00Z",
                "profile-workspace",
                "read_file",
                None,
                "kept-session",
            )?;
            connection.execute(
                "INSERT INTO native_work_log_cutoffs (workspace_id, session_id, cleared_at)
                 VALUES ('profile-workspace', 'cleared-session', '2026-04-01T00:00:00Z')",
                [],
            )?;
        }

        let view = get(&store, Page::WorkLog, None, false)?;
        let titles: Vec<_> = view.rows.iter().map(|row| row.title.as_str()).collect();
        // Newest first across both sources, and the cleared native session is
        // hidden by the cutoff that the query applies itself.
        assert_eq!(titles, ["read_file", "git_status"]);
        Ok(())
    }

    #[test]
    fn work_log_truncates_the_merged_timeline() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let store = Store::open(fixture.path())?;
        {
            let connection = store.connection()?;
            legacy_rows(
                &connection,
                &[("legacy-1", "2026-01-01T00:00:00Z", "git_status", None)],
            )?;
            for index in 0..MAX_ROWS as u32 {
                native_row(
                    &connection,
                    &format!("native-{index:03}"),
                    &format!("2026-02-01T00:00:{:02}Z", index % 60),
                    "profile-workspace",
                    "read_file",
                    None,
                    "native-session",
                )?;
            }
        }

        let view = get(&store, Page::WorkLog, None, false)?;
        assert_eq!(view.rows.len(), MAX_ROWS);
        assert!(view.truncated);
        Ok(())
    }

    #[test]
    fn an_explicit_environment_port_is_never_rewritten_as_the_automatic_marker() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let store = Store::open(fixture.path())?;
        {
            let connection = store.connection()?;
            crate::store::write_setting(&connection, "mcp_http_port", "5000")?;
        }

        // Stored 5000 is the legacy marker for "choose a free loopback port".
        assert_eq!(configured_mcp_port_with(&store, None)?, 0);
        // An operator who exports LNWJUD_MCP_PORT=5000 asked for port 5000, and
        // the doctor must probe that exact port instead of reporting automatic.
        assert_eq!(configured_mcp_port_with(&store, Some("5000"))?, 5_000);
        Ok(())
    }

    #[test]
    fn the_retired_automatic_port_stays_automatic_until_the_migration_marker() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let store = Store::open(fixture.path())?;
        {
            let connection = store.connection()?;
            crate::store::write_setting(&connection, "mcp_http_port", "18765")?;
        }

        assert_eq!(configured_mcp_port_with(&store, None)?, 0);
        assert_eq!(configured_mcp_port_with(&store, Some("18765"))?, 18_765);
        {
            let connection = store.connection()?;
            crate::store::write_setting(&connection, "mcp_http_port_auto_migration_v1", "1")?;
        }
        assert_eq!(configured_mcp_port_with(&store, None)?, 18_765);
        Ok(())
    }

    #[test]
    fn doctor_records_each_live_probe_at_the_source() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let store = Store::open(fixture.path())?;
        let rows = doctor_checks(&store, true)?;
        assert_eq!(rows.len(), 4);
        for row in rows {
            let wire = serde_json::to_value(row).expect("serialize Doctor probe");
            assert!(
                wire["durationMs"]
                    .as_f64()
                    .is_some_and(|value| value >= 0.0)
            );
            assert!(
                time::OffsetDateTime::parse(wire["checkedAt"].as_str().unwrap(), &Rfc3339).is_ok()
            );
            assert_eq!(wire["status"], "passed");
        }
        Ok(())
    }

    #[test]
    fn an_invalid_stored_port_is_reported_instead_of_silently_defaulting() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let store = Store::open(fixture.path())?;
        {
            let connection = store.connection()?;
            crate::store::write_setting(&connection, "mcp_http_port", "not-a-port")?;
        }
        assert!(matches!(
            configured_mcp_port_with(&store, None),
            Err(RuntimeError::Input(_))
        ));
        Ok(())
    }
}
