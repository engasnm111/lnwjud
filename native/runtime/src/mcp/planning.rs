//! Durable planning, session handoff and managed task tools for both native transports.

mod goals;
mod records;
mod sessions;
mod tasks;
#[cfg(test)]
mod tests;
mod workflow;

use super::{
    McpHost, ToolContract, decode_tool, policy::Permission, schema_tool, tool_allowed,
    workspace_files::read_tool,
};
use crate::{Result, RuntimeError, goals::CheckpointGoal, store::Store};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Scope {
    workspace_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Goal {
    workspace_id: Option<String>,
    goal_id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GoalPage {
    workspace_id: Option<String>,
    goal_id: String,
    #[schemars(range(min = 1, max = 50))]
    limit: Option<usize>,
}

// One declaration binds the published schema, admission class and decoded handler.
// The host resolves active projects before calling us. Recheck optional IDs even
// on fixed-workspace transports where the project router need not run.
macro_rules! planning_tools {
    ($($name:literal, $kind:ident, $input:ty, $handler:path, $description:literal;)+) => {
        pub(super) fn tools() -> Vec<ToolContract> {
            vec![$(
                if Permission::$kind == Permission::Read {
                    read_tool::<$input>($name, $description)
                } else {
                    schema_tool::<$input>($name, $description)
                },
            )+]
        }

        pub(super) fn permission(name: &str) -> Option<Permission> {
            match name {
                $($name => Some(Permission::$kind),)+
                _ => None,
            }
        }

        pub(super) fn invoke(host: &McpHost, name: &str, arguments: Map<String, Value>) -> Result<Value> {
            match name {
                $($name => {
                    let input = decode_tool::<$input>(name, arguments)?;
                    host.check_workspace(input.workspace_id.as_deref())?;
                    $handler(host, input)
                },)+
                _ => Err(RuntimeError::NotFound("Unknown planning tool".into())),
            }
        }
    };
}

planning_tools! {
    "workflow_templates", Read, Scope, workflow::templates, "List versioned workflow templates, fields and capability requirements for a project.";
    "workflow_prepare", Read, workflow::Prepare, workflow::prepare, "Validate inputs against a workflow template and prepare a digest-bound draft without starting work.";
    "workflow_start", Write, workflow::Start, workflow::start, "Revalidate a ready draft and open its durable goal once per idempotency key. No commands or schedules are started.";
    "get_goal_plan", Read, Goal, goals::plan, "Read ordered goal steps, progress, acceptance and current revisions.";
    "goal_result", Read, Goal, goals::result, "Summarize a goal's observed outcome, verification and remaining work.";
    "update_goal_plan", Write, goals::PlanUpdate, goals::update_plan, "Revise a manual goal plan with an atomic revision check and retain completed work.";
    "context_pressure", Read, Goal, goals::pressure, "Measure serialized goal, resume and evidence sizes and recommend when to create a context capsule.";
    "checkpoint_goal_engineering", Write, goals::EngineeringCheckpoint, goals::engineering, "Checkpoint a native engineering goal and return its gate readiness. Reported notes cannot satisfy verification gates.";
    "advance_goal_iteration", Write, goals::Advance, goals::advance, "Advance one bounded iteration or stop when no new evidence is available.";
    "cancel_goal", Write, goals::Cancel, goals::cancel, "Cancel one revision-checked goal after active jobs, tracked tasks and live schedules have been resolved.";
    "recover_blocked_goal", Write, goals::Recover, goals::recover, "Explicitly reopen a blocked goal while preserving its history, acceptance and blockers.";
    "reconcile_goals", Write, goals::Reconcile, goals::reconcile, "Preview selected stale goals or atomically cancel the same confirmed revisions after a liveness check.";
    "create_context_capsule", Write, records::Create, records::create, "Publish a bounded handoff snapshot linked to the current goal revision and previous capsule.";
    "get_context_capsule", Read, records::Lookup, records::get, "Read one owned context capsule by ID in this workspace.";
    "list_context_capsules", Read, GoalPage, records::capsules, "List recent handoff capsules for an owned goal, newest first.";
    "record_delivery_receipt", Write, records::Receipt, records::record, "Record a caller-observed delivery state transition for one goal and user-intent revision. Does not send messages.";
    "list_delivery_receipts", Read, GoalPage, records::receipts, "List recent delivery observations for one owned goal.";
    "session_checkpoint", Write, sessions::Save, sessions::save, "Save a bounded summary and resume context for this client and workspace.";
    "session_history", Read, sessions::Page, sessions::history, "Page through saved handoffs for this client and workspace.";
    "session_resume", Read, sessions::Resume, sessions::resume, "Recover a saved checkpoint by ID or the latest checkpoint, including its resume context.";
    "session_context", Read, Scope, sessions::context, "Inspect checkpoints and recent activity for this connection.";
    "session_handoff", Read, sessions::Handoff, sessions::handoff, "Assemble a portable handoff with goal progress, blockers and the latest saved checkpoint.";
    "handoff_context", Read, sessions::Handoff, sessions::search, "Search owned goal summaries and checkpoint text for a handoff topic.";
    "call_history", Read, sessions::History, sessions::calls, "Page through completed native tool calls in this session by tool, goal or timestamp.";
    "telemetry_dashboard", Read, Scope, sessions::telemetry, "Summarize observed tool outcomes and latency for this connection.";
    "context_economy_stats", Read, Scope, sessions::economy, "Compare measured sizes of bounded handoff summaries with full saved session payloads.";
    "resource_snapshot", Read, sessions::Resources, sessions::resources, "List tasks tracked by owned goals and report observed task roles and providers.";
    "task_create", Execute, tasks::Create, tasks::create, "Start a managed executable with arguments and a connection-scoped task handle.";
    "task_list", Read, Scope, tasks::list, "List managed task handles and their observed states for this connection.";
    "task_status", Read, tasks::Task, tasks::status, "Return the state of an owned task and a bounded output tail.";
    "task_result", Read, tasks::Task, tasks::result, "Read captured task output and completion status. Includes truncation information.";
    "task_cancel", Execute, tasks::Cancel, tasks::cancel, "Stop a confirmed managed task owned by this connection.";
}

fn workspace(host: &McpHost) -> &str {
    &host.files.workspace().id
}

fn invalid(reason: &str) -> RuntimeError {
    RuntimeError::Input(reason.to_owned())
}

fn conflict(reason: &str) -> RuntimeError {
    RuntimeError::Conflict(reason.to_owned())
}

fn checked(text: &str, max: usize) -> Result<&str> {
    if text.trim().is_empty() || text.len() > max || text.contains('\0') {
        return Err(invalid(
            "A required field is empty, too long or contains a NUL character",
        ));
    }
    Ok(text.trim())
}

fn limit(value: Option<usize>) -> Result<usize> {
    let limit = value.unwrap_or(10);
    if !(1..=50).contains(&limit) {
        return Err(invalid("Choose a limit between 1 and 50"));
    }
    Ok(limit)
}

fn digest(input: &str) -> String {
    hex::encode(Sha256::digest(input.as_bytes()))
}

fn table_exists(db: &Connection, name: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name = ?1)",
        [name],
        |row| row.get(0),
    )?)
}

fn now() -> Result<String> {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|_| RuntimeError::Unavailable)
}

fn stored_json(input: &str) -> Result<Value> {
    serde_json::from_str(input).map_err(|_| RuntimeError::Unavailable)
}

fn goal(host: &McpHost, id: &str) -> Result<Value> {
    host.read_child(
        "get_goal",
        json!({"workspaceId":workspace(host), "goalId":checked(id,128)?}),
    )
}

// Aggregate tools must re-enter admission for the underlying provider. In particular,
// a disabled process tool may never be reached via its task counterpart.
fn child(host: &McpHost, name: &str, args: Value) -> Result<Value> {
    if !matches!(
        name,
        "workflow_prepare"
            | "run_goal"
            | "process_start"
            | "process_stop"
            | "process_list"
            | "process_status"
            | "process_logs"
    ) {
        return Err(RuntimeError::Denied(
            "Unsupported planning operation".into(),
        ));
    }
    let Value::Object(mut map) = args else {
        return Err(invalid("A tool input must be an object"));
    };
    map.insert("workspaceId".into(), json!(workspace(host)));
    let (scoped, policy) = host.admit(name, &map)?;
    scoped.check_workspace(Some(workspace(host)))?;
    if scoped.files.workspace() != host.files.workspace()
        || host.cancelled.load(std::sync::atomic::Ordering::Acquire)
    {
        return Err(RuntimeError::Unavailable);
    }
    scoped.call(name, map, &policy)
}
