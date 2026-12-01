//! Persistent local audit events shared by the Desktop activity views.

use rusqlite::params;
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use crate::{Result, RuntimeError, store::Store};

pub(crate) fn prepare_schema(connection: &rusqlite::Connection) -> Result<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS native_audit_events (
            id TEXT PRIMARY KEY NOT NULL,
            timestamp TEXT NOT NULL,
            actor_id TEXT NOT NULL,
            actor_name TEXT NOT NULL,
            workspace_id TEXT,
            action TEXT NOT NULL,
            target_summary TEXT,
            permission_decision TEXT,
            result_code TEXT,
            duration_ms INTEGER,
            metadata_json TEXT
         );
         CREATE INDEX IF NOT EXISTS native_audit_events_workspace_time
            ON native_audit_events(workspace_id, timestamp DESC, id DESC);
         CREATE INDEX IF NOT EXISTS native_audit_events_action_time
            ON native_audit_events(action, timestamp DESC, id DESC);
         CREATE TABLE IF NOT EXISTS native_work_log_cutoffs (
            workspace_id TEXT NOT NULL,
            session_id TEXT NOT NULL,
            cleared_at TEXT NOT NULL,
            PRIMARY KEY(workspace_id, session_id)
         );",
    )?;
    Ok(())
}

pub(crate) struct CallObservation {
    started: std::time::Instant,
    target_detail: Option<Value>,
    session_id: String,
    transport: &'static str,
}

pub(crate) fn begin(
    store: &Store,
    workspace_id: &str,
    tool_name: &str,
    call_id: &str,
    goal_id: Option<&str>,
    arguments: &serde_json::Map<String, Value>,
    session_id: &str,
    actor: &str,
) -> Result<CallObservation> {
    let transport = if actor == crate::profile_ipc::STDIO_ACTOR {
        "local_stdio"
    } else {
        "unknown"
    };
    let mut metadata = json!({
        "toolName": tool_name,
        "callId": call_id,
        "phase": "started",
        "transport": transport,
        "sessionId": session_id,
    });
    if let Some(goal_id) = goal_id {
        metadata["goalId"] = Value::String(goal_id.to_owned());
    }
    let target_detail = crate::desktop_ext::audit_payload(tool_name, arguments);
    if let Some(detail) = &target_detail {
        metadata["activityTargetDetail"] = detail.clone();
    }
    insert(store, workspace_id, tool_name, None, None, &metadata)?;
    Ok(CallObservation {
        started: std::time::Instant::now(),
        target_detail,
        session_id: session_id.to_owned(),
        transport,
    })
}

pub(crate) fn finish(
    store: &Store,
    observation: &CallObservation,
    workspace_id: &str,
    tool_name: &str,
    call_id: &str,
    goal_id: Option<&str>,
    result: &Result<Value>,
) -> Result<()> {
    let duration_ms = observation
        .started
        .elapsed()
        .as_millis()
        .min(i64::MAX as u128) as i64;
    let (result_code, error) = match result {
        Ok(_) => ("SUCCESS", None),
        Err(error) => (error.code(), Some(error.to_string())),
    };
    let mut metadata = json!({
        "toolName": tool_name,
        "callId": call_id,
        "phase": "completed",
        "transport": observation.transport,
        "sessionId": observation.session_id,
        "durationMs": duration_ms,
    });
    if let Some(goal_id) = goal_id {
        metadata["goalId"] = Value::String(goal_id.to_owned());
    }
    if let Some(detail) = &observation.target_detail {
        metadata["activityTargetDetail"] = detail.clone();
    }
    if let Ok(value) = result {
        let mut items: Vec<String> = observation
            .target_detail
            .as_ref()
            .and_then(|detail| detail["items"].as_array())
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        // Git returns a nested execution result; shell and project runners return
        // the same diagnostics directly. Do not persist arbitrary response objects.
        let execution = if tool_name == "git" {
            value.get("result").unwrap_or(value)
        } else {
            value
        };
        let execution_tool = matches!(
            tool_name,
            "shell"
                | "git"
                | "project_test"
                | "project_build"
                | "project_lint"
                | "project_typecheck"
                | "process_start"
                | "process_status"
                | "process_logs"
                | "process_stop"
        );
        if execution_tool {
            let mut sensitive = items
                .iter()
                .any(|item| item.contains("[sensitive detail omitted;"));
            for key in ["command", "executable", "cwd", "args"] {
                if let Some(field) = value.get(key).or_else(|| execution.get(key)) {
                    let rendered = if let Some(text) = field.as_str() {
                        Some(text.to_owned())
                    } else if key == "args" && field.is_array() {
                        Some(field.to_string())
                    } else {
                        None
                    };
                    if let Some(rendered) = rendered {
                        sensitive |= crate::desktop_ext::sensitive_diagnostic(&rendered);
                        let detail = crate::desktop_ext::diagnostic_item(key, &rendered, 4096);
                        if !items.contains(&detail) {
                            items.push(detail);
                        }
                    }
                }
            }
            for key in ["stdout", "stderr", "logSummary", "lines"] {
                if let Some(field) = execution.get(key) {
                    let rendered = field.as_str().map(str::to_owned).or_else(|| {
                        field.as_array().map(|rows| {
                            rows.iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                    });
                    if let Some(rendered) = rendered {
                        items.push(if sensitive {
                            format!(
                                "result.{key}: [output omitted for sensitive command; {} bytes]",
                                rendered.len()
                            )
                        } else {
                            crate::desktop_ext::diagnostic_item(
                                &format!("result.{key}"),
                                &rendered,
                                3072,
                            )
                        });
                    }
                }
            }
            for key in ["processId", "state"] {
                if let Some(field) = value.get(key).and_then(Value::as_str) {
                    items.push(crate::desktop_ext::diagnostic_item(key, field, 128));
                }
            }
        }
        for key in [
            "startLine",
            "endLine",
            "byteLength",
            "bytesWritten",
            "replacements",
            "exitCode",
            "durationMs",
            "timedOut",
            "stdoutTruncated",
            "stderrTruncated",
            "truncated",
            "changedFiles",
            "stagedFiles",
            "indexed",
            "available",
            "ready",
            "executed",
        ] {
            if let Some(value) = execution
                .get(key)
                .or_else(|| value.get(key))
                .filter(|v| v.is_number() || v.is_boolean() || (key == "exitCode" && v.is_null()))
            {
                items.push(format!("result.{key}={value}"));
            }
        }
        for key in ["matches", "paths", "files", "entries", "schemas", "tools"] {
            if let Some(rows) = value[key].as_array() {
                items.push(format!("result.{key}: {} items", rows.len()));
                for row in rows.iter().take(180) {
                    let path = row
                        .as_str()
                        .filter(|_| key == "paths")
                        .or_else(|| row["path"].as_str())
                        .or_else(|| row["relativePath"].as_str());
                    if let Some(path) =
                        path.filter(|path| crate::desktop_ext::safe_audit_path(path))
                    {
                        let detail = row["line"]
                            .as_u64()
                            .map(|line| format!("{path}:{line}"))
                            .unwrap_or_else(|| path.to_owned());
                        if !items.iter().any(|existing| existing == &detail) {
                            items.push(detail);
                        }
                    } else if matches!(key, "schemas" | "tools") {
                        if let Some(name) = row["id"]
                            .as_str()
                            .or_else(|| row["name"].as_str())
                            .filter(|name| {
                                !name.is_empty()
                                    && name.len() <= 128
                                    && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                            })
                        {
                            items.push(format!("tool: {name}"));
                        }
                    }
                    if items.len() >= 199 {
                        break;
                    }
                }
            }
            if items.len() >= 199 {
                break;
            }
        }
        if items.len() >= 199 {
            items.truncate(199);
            items.push("Additional diagnostic items omitted (bounded log detail)".to_owned());
        }
        if !items.is_empty() {
            metadata["activityTargetDetail"] = json!({"kind": "details", "items": items});
        }
    }
    if let Some(error) = error {
        metadata["errorMessage"] =
            Value::String(if crate::desktop_ext::sensitive_diagnostic(&error) {
                "Sensitive error detail omitted".to_owned()
            } else {
                error.chars().take(2048).collect()
            });
    }
    insert(
        store,
        workspace_id,
        tool_name,
        Some(result_code),
        Some(duration_ms),
        &metadata,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_ext::{self, ActivityCandidate, ActivitySearchArgs, DetailRefArgs};

    #[test]
    fn work_log_preserves_execution_details_without_retaining_recognized_secrets() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path())?;
        let run = |tool: &str, args: Value, result: Value| -> Result<String> {
            let id = Uuid::new_v4().to_string();
            let observation = begin(
                &store,
                "fixture-workspace",
                tool,
                &id,
                None,
                args.as_object().unwrap(),
                "fixture-session",
                "desktop",
            )?;
            finish(
                &store,
                &observation,
                "fixture-workspace",
                tool,
                &id,
                None,
                &Ok(result),
            )?;
            Ok(id)
        };
        let command = "echo WorkLogFixture";
        let call = run(
            "shell",
            json!({"command": command, "timeoutMs": 1000}),
            json!({
                "command": command, "cwd": "fixture", "exitCode": 7, "durationMs": 13,
                "stdout": "first line\nsecond line", "stderr": "fixture error",
                "stdoutTruncated": false, "stderrTruncated": false, "timedOut": false
            }),
        )?;
        let resolved = desktop_ext::resolve_activity_detail(
            &store,
            DetailRefArgs {
                detail_ref: call.clone(),
            },
        )?;
        let items = resolved["detail"]["items"].as_array().unwrap();
        for expected in [
            "command: echo WorkLogFixture",
            "cwd: fixture",
            "result.stdout: first line\nsecond line",
            "result.stderr: fixture error",
            "result.exitCode=7",
            "result.timedOut=false",
        ] {
            assert!(
                items.iter().any(|item| item.as_str() == Some(expected)),
                "missing {expected}"
            );
        }
        let search = desktop_ext::search_activity_details(
            &store,
            ActivitySearchArgs {
                query: "second line".into(),
                candidates: vec![ActivityCandidate {
                    id: "row".into(),
                    detail_ref: Some(call.clone()),
                }],
            },
        )?;
        assert_eq!(search["matchingIds"], json!(["row"]));
        let exported = desktop_ext::export_work_log(&store, &[call.clone()], "en")?;
        assert!(exported.contains(command) && exported.contains("second line"));

        let edit = run(
            "edit_file",
            json!({"path":"src/example.rs","oldText":"let value = 1;","newText":"let value = 2;"}),
            json!({"bytesWritten": 14,"replacements":1}),
        )?;
        let detail =
            desktop_ext::resolve_activity_detail(&store, DetailRefArgs { detail_ref: edit })?
                .to_string();
        assert!(detail.contains("oldText: let value = 1;"));
        assert!(detail.contains("newText: let value = 2;"));
        let secret = "fixture-sensitive-value-DO-NOT-PERSIST";
        run(
            "shell",
            json!({"command":format!("curl --password {secret}")}),
            json!({
                "command":format!("curl --password {secret}"), "stdout":secret, "exitCode":0
            }),
        )?;
        run(
            "edit_file",
            json!({"path":"src/config.rs", "oldText":"password", "newText":secret}),
            json!({"replacements":1}),
        )?;
        let connection = store.connection()?;
        let count: i64 = connection.query_row(
            "SELECT count(*) FROM native_audit_events WHERE instr(metadata_json, ?1) > 0",
            [secret],
            |r| r.get(0),
        )?;
        assert_eq!(count, 0);
        let rows = desktop_ext::native_work_log_rows(&connection, None, None, 20)?;
        let row = rows.iter().find(|row| row["callId"] == call).unwrap();
        assert_eq!(row["targetSummary"], "command: echo WorkLogFixture");
        assert_eq!(row["targetDetail"]["hasAdditionalDetail"], true);
        assert!(
            desktop_ext::diagnostic_item("stdout", &"ก".repeat(2000), 3072)
                .contains("[preview limited;")
        );
        Ok(())
    }
}

fn insert(
    store: &Store,
    workspace_id: &str,
    tool_name: &str,
    result_code: Option<&str>,
    duration_ms: Option<i64>,
    metadata: &Value,
) -> Result<()> {
    let connection = store.connection()?;
    connection.execute(
        "INSERT INTO native_audit_events
            (id, timestamp, actor_id, actor_name, workspace_id, action, target_summary,
             permission_decision, result_code, duration_ms, metadata_json)
         VALUES (?1, ?2, 'desktop', '@lnwjud', ?3, ?4, NULL, 'allow', ?5, ?6, ?7)",
        params![
            Uuid::new_v4().to_string(),
            OffsetDateTime::now_utc()
                .format(&Rfc3339)
                .map_err(|_| RuntimeError::Unavailable)?,
            workspace_id,
            format!("mcp_tool:{tool_name}"),
            result_code,
            duration_ms,
            metadata.to_string()
        ],
    )?;
    Ok(())
}
