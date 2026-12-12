use std::collections::BTreeMap;

use rusqlite::params;
use serde_json::{Value, json};

use super::{Reader, rows};
use crate::Result;

#[derive(Default)]
struct Exit {
    code: Option<i32>,
    timed_out: Option<bool>,
}

impl Exit {
    fn state(&self, result_code: &Value) -> &'static str {
        if result_code != "SUCCESS" {
            "request_error"
        } else if self.timed_out == Some(true) {
            "timed_out"
        } else {
            match self.code {
                Some(0) => "passed",
                Some(_) => "failed",
                None => "unknown",
            }
        }
    }
}

// A completed MCP request may have returned a nonzero process exit. Read only
// the matching process outcomes for authorized activity IDs, never stdout,
// command lines or arbitrary archived events.
fn runs(reader: &Reader<'_>, action: &str, limit: usize) -> Result<(Vec<Value>, bool)> {
    let log = reader.read(
        "live_logs_query",
        json!({
            "phase":"completed","toolName":action,"limit":limit
        }),
    )?;
    let events = rows(&log["events"]);
    let truncated = log["truncatedByTailWindow"] == true;
    if events.is_empty() {
        return Ok((vec![], truncated));
    }
    let ids: Vec<_> = events
        .iter()
        .filter_map(|event| event["callId"].as_str())
        .collect();
    let db = reader.0.store.connection()?;
    let mut query = db.prepare(
        "WITH recent AS (
            SELECT timestamp, metadata_json FROM native_audit_events
            WHERE workspace_id = ?1 AND action = ?2 AND result_code IS NOT NULL
              AND json_valid(metadata_json)
            ORDER BY timestamp DESC LIMIT 500
         )
         SELECT json_extract(r.metadata_json,'$.callId'), json_extract(r.metadata_json,'$.sessionId'), i.value
         FROM recent r, json_each(r.metadata_json,'$.activityTargetDetail.items') i
         WHERE json_extract(r.metadata_json,'$.callId') IN (SELECT value FROM json_each(?3))
           AND (i.value LIKE 'result.exitCode=%' OR i.value LIKE 'result.timedOut=%')
           AND NOT EXISTS (
              SELECT 1 FROM native_work_log_cutoffs c
              WHERE c.workspace_id = ?1 AND c.session_id = json_extract(r.metadata_json,'$.sessionId')
                AND c.cleared_at >= r.timestamp
           )"
    )?;
    let mut results = query.query(params![
        reader.id(),
        format!("mcp_tool:{action}"),
        json!(ids).to_string()
    ])?;
    let mut exits = BTreeMap::<(String, String), Exit>::new();
    while let Some(row) = results.next()? {
        let exit = exits.entry((row.get(0)?, row.get(1)?)).or_default();
        let field: String = row.get(2)?;
        if let Some(value) = field.strip_prefix("result.exitCode=") {
            exit.code = value.parse().ok();
        } else if let Some(value) = field.strip_prefix("result.timedOut=") {
            exit.timed_out = value.parse().ok();
        }
    }
    let runs = events.iter().rev().map(|event| {
        let key = (event["callId"].as_str().unwrap_or_default().to_owned(),
            event["sessionId"].as_str().unwrap_or_default().to_owned());
        let exit = exits.remove(&key).unwrap_or_default();
        json!({"action":action, "callId":event["callId"],"timestamp":event["timestamp"],
            "durationMs":event["durationMs"],"resultCode":event["resultCode"],
            "state":exit.state(&event["resultCode"]),"exitCode":exit.code,"timedOut":exit.timed_out})
    }).collect();
    Ok((runs, truncated))
}

fn failure(state: &Value) -> bool {
    matches!(state.as_str(), Some("failed" | "timed_out"))
}

fn transition(before: &Value, after: &Value) -> &'static str {
    if before.is_null() {
        "no_baseline"
    } else if before == "passed" && failure(after) {
        "regressed"
    } else if failure(before) && after == "passed" {
        "recovered"
    } else if failure(before) && failure(after) {
        "still_failing"
    } else if before == "passed" && after == "passed" {
        "still_passing"
    } else {
        "inconclusive"
    }
}

pub(super) fn report(reader: &Reader<'_>, name: &str, limit: usize) -> Result<Value> {
    if name != "regression_report" {
        let (mut history, truncated) = runs(reader, "project_test", 100)?;
        let observed = history.len();
        let missing = history.iter().filter(|r| r["state"] == "unknown").count();
        if name == "test_failures" {
            history.retain(|r| failure(&r["state"]) || r["state"] == "request_error");
        }
        let cut = history.len() > limit;
        history.truncate(limit);
        return Ok(
            json!({"runs":history,"examined":observed,"unknownOutcomes":missing,
            "truncated":truncated || cut || observed == 100,"source":"retained native activity","order":"newest_first"}),
        );
    }
    let mut history = Vec::new();
    let mut comparisons = Vec::new();
    let mut regressions = Vec::new();
    let mut truncated = false;
    for action in [
        "project_test",
        "project_build",
        "project_lint",
        "project_typecheck",
    ] {
        let (recent, cut) = runs(reader, action, limit.max(2))?;
        truncated |= cut || recent.len() == limit.max(2);
        if let Some(last) = recent.first() {
            let before = recent.get(1).unwrap_or(&Value::Null);
            let state = transition(&before["state"], &last["state"]);
            let change = json!({"action":action,"state":state,"previous":before["callId"],"latest":last["callId"]});
            if state == "regressed" {
                regressions.push(change.clone());
            }
            comparisons.push(change);
        }
        history.extend(recent);
    }
    Ok(
        json!({"runs":history,"retainedRuns":history.len(),"comparisons":comparisons,"regressions":regressions,
        "source":"retained project commands","comparison":"latest two requests per action","truncated":truncated}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_status_is_distinct_from_transport_status() {
        let mut run = Exit::default();
        assert_eq!(run.state(&json!("SUCCESS")), "unknown");
        run.code = Some(2);
        assert_eq!(run.state(&json!("SUCCESS")), "failed");
        run.timed_out = Some(true);
        assert_eq!(run.state(&json!("SUCCESS")), "timed_out");
        assert_eq!(run.state(&json!("PERMISSION_DENIED")), "request_error");
        assert_eq!(transition(&json!("passed"), &json!("failed")), "regressed");
        assert_eq!(transition(&json!("failed"), &json!("passed")), "recovered");
        assert_eq!(
            transition(&json!("passed"), &json!("unknown")),
            "inconclusive"
        );
    }
}
