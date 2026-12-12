use crate::mcp::ToolContract;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use super::{Empty, McpHost, decode_tool, schema_tool};
use crate::{Result, RuntimeError};

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Query {
    workspace_id: Option<String>,
    limit: Option<i64>,
    tool_name: Option<String>,
    tool: Option<String>,
    correlation_id: Option<String>,
    call_id: Option<String>,
    trace_id: Option<String>,
    phase: Option<String>,
    result_code: Option<String>,
}

pub(super) fn tools() -> [ToolContract; 2] {
    [
        schema_tool::<Empty>(
            "live_logs_status",
            "Read native MCP activity availability and retention.",
        ),
        schema_tool::<Query>(
            "live_logs_query",
            "Read recent MCP calls, filtered by workspace, action and result.",
        ),
    ]
}

pub(super) fn handles(name: &str) -> bool {
    matches!(name, "live_logs_status" | "live_logs_query")
}

pub(super) fn invoke(host: &McpHost, name: &str, arguments: Map<String, Value>) -> Result<Value> {
    let (active, recent, truncated) = host.store.activity.history(&host.files.workspace().id)?;
    let mut events = Vec::with_capacity(active.len() + recent.len() * 2);
    for entry in active.into_iter().chain(recent) {
        events.push((
            entry.started_at,
            json!({
                "timestamp": timestamp(entry.started_at)?, "workspaceId": entry.workspace,
                "toolName": entry.action, "callId": entry.id, "sessionId": entry.session_id, "phase": "started",
            }),
        ));
        if let Some(code) = entry.result_code {
            events.push((
                entry.timestamp,
                json!({
                    "timestamp": timestamp(entry.timestamp)?, "workspaceId": entry.workspace,
                    "toolName": entry.action, "callId": entry.id, "sessionId": entry.session_id, "phase": "completed",
                    "resultCode": code,
                    "durationMs": entry.elapsed_ms.min(u64::MAX as u128) as u64,
                }),
            ));
        }
    }
    events.sort_unstable_by_key(|(timestamp, _)| *timestamp);
    if name == "live_logs_status" {
        let _: Empty = decode_tool(name, arguments)?;
        let bytes = events
            .iter()
            .map(|(_, event)| event.to_string().len() + 1)
            .sum::<usize>();
        return Ok(json!({
            "tool": name, "status": "ready", "available": true, "ready": true, "executed": true,
            "source": "native-activity", "sourceState": if events.is_empty() { "idle" } else { "active" },
            "bytes": bytes, "updatedAt": events.last().map(|(_, event)| &event["timestamp"]),
            "boundedReadBytes": 4 * 1024 * 1024, "truncatedByTailWindow": truncated,
        }));
    }
    let input: Query = decode_tool(name, arguments)?;
    host.check_workspace(input.workspace_id.as_deref())?;
    let tool = input.tool_name.or(input.tool);
    let correlation = input.correlation_id.or(input.call_id).or(input.trace_id);
    let limit = input.limit.unwrap_or(100).clamp(1, 500) as usize;
    let mut selected: Vec<_> = events
        .into_iter()
        .rev()
        .map(|(_, event)| event)
        .filter(|event| {
            tool.as_deref().is_none_or(|name| event["toolName"] == name)
                && correlation
                    .as_deref()
                    .is_none_or(|id| event["callId"] == id)
                && input
                    .phase
                    .as_deref()
                    .is_none_or(|phase| event["phase"] == phase)
                && input
                    .result_code
                    .as_deref()
                    .is_none_or(|code| event["resultCode"] == code)
        })
        .take(limit)
        .collect();
    selected.reverse();
    Ok(json!({
        "tool": name, "status": "ready", "available": true, "ready": true, "executed": true,
        "events": selected, "returned": selected.len(), "limit": limit,
        "boundedReadBytes": 4 * 1024 * 1024, "truncatedByTailWindow": truncated,
        "filters": {
            "toolName": tool, "correlationId": correlation, "phase": input.phase,
            "resultCode": input.result_code, "workspaceId": input.workspace_id,
        },
    }))
}

fn timestamp(value: OffsetDateTime) -> Result<String> {
    value
        .format(&Rfc3339)
        .map_err(|_| RuntimeError::Unavailable)
}
