//! User-advanced, local read plans. One invocation runs one bounded step.
//! Nothing is scheduled or launched in the background. Cancellation or a pause
//! during a read invalidates its revision before results can be published.

mod state;
#[cfg(test)]
mod tests;

use super::{
    McpHost, ToolContract, catalog, decode_tool, policy::Permission, schema_tool,
    workspace_files::read_tool,
};
use crate::{Result, RuntimeError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use state::Status;
use std::collections::HashSet;
use std::sync::atomic::Ordering;

const MAX_STEPS: usize = 24;
const MAX_PLAN_BYTES: usize = 48 * 1024;
const MAX_OUTPUT_BYTES: usize = 64 * 1024;

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Plan {
    #[schemars(length(min = 1, max = 160))]
    name: String,
    #[schemars(length(min = 1, max = 24))]
    steps: Vec<Step>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Step {
    id: String,
    tool: Leaf,
    #[serde(default)]
    input: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expect: Option<Expectation>,
}

macro_rules! leaf_tools{
    ($($variant:ident => $name:literal),+ $(,)?)=>{
        #[derive(Deserialize,Serialize,JsonSchema)]
        enum Leaf {
            $(#[serde(rename=$name)] $variant,)+
        }
        impl Leaf {
            fn name(&self)->&'static str{
                match self { $(Self::$variant=>$name,)+ }
            }
        }
    }
}

leaf_tools! {
    WorkspaceInfo=>"workspace_info",
    WorkspaceTree=>"workspace_tree",
    WorkspaceIndexStatus=>"workspace_index_status",
    WorkspaceSnapshot=>"workspace_snapshot",
    SearchFiles=>"search_files",
    SearchText=>"search_text",
    GitStatus=>"git_status",
    GitDiff=>"git_diff",
    GitLog=>"git_log",
    TestContext=>"test_context",
    DependencyContext=>"dependency_context",
    DiscoverTests=>"discover_tests",
    SymbolContext=>"symbol_context",
    SymbolSearch=>"symbol_search",
    FindDefinition=>"find_definition",
    FindReferences=>"find_references",
    ModuleGraph=>"module_graph",
    ImportGraph=>"import_graph",
    DependencyGraph=>"dependency_graph",
    RepoMap=>"repo_map",
    AffectedModules=>"affected_modules",
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Expectation {
    /// JSON Pointer into the current step's result, such as /indexed.
    pointer: String,
    /// Required scalar value. No expressions are evaluated.
    equals: Value,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Create {
    workspace_id: Option<String>,
    goal_id: String,
    plan: Plan,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Lookup {
    workspace_id: Option<String>,
    run_id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Events {
    workspace_id: Option<String>,
    run_id: String,
    after_sequence: Option<u32>,
    #[schemars(range(min = 1, max = 100))]
    limit: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Advance {
    workspace_id: Option<String>,
    run_id: String,
    goal_id: String,
    expected_revision: u32,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Action {
    Pause,
    Resume,
    Cancel,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Control {
    workspace_id: Option<String>,
    run_id: String,
    goal_id: String,
    expected_revision: u32,
    action: Action,
    summary: Option<String>,
    #[serde(default)]
    user_confirmed: bool,
}

pub(super) fn tools() -> Vec<ToolContract> {
    vec![
        schema_tool::<Create>(
            "automation_create",
            "Save a named ordered plan of 1 to 24 local read steps for an active goal. Optional expect checks one JSON Pointer against a scalar. No step runs yet.",
        ),
        read_tool::<Lookup>(
            "automation_status",
            "Read a project automation's revision, status, next step and progress. This never advances the run.",
        ),
        read_tool::<Events>(
            "automation_events",
            "Read ordered, paginated automation transitions and result digests after an event sequence.",
        ),
        schema_tool::<Advance>(
            "automation_run",
            "Run one read step under current permissions. A failed expectation blocks advancement. Use the returned revision for the next operation.",
        ),
        schema_tool::<Control>(
            "automation_control",
            "Pause, resume or cancel a local run. Cancelling requires userConfirmed. A pause discards output still in flight.",
        ),
        schema_tool::<Advance>(
            "automation_finalize",
            "Close an automation after all read steps passed. The associated goal stays independent.",
        ),
    ]
}

pub(super) fn permission(name: &str) -> Option<Permission> {
    Some(match name {
        "automation_create" | "automation_finalize" => Permission::Write,
        "automation_run" => Permission::Execute,
        "automation_control" => Permission::Dangerous,
        "automation_events" | "automation_status" => Permission::Read,
        _ => return None,
    })
}

pub(super) fn invoke(host: &McpHost, name: &str, arguments: Map<String, Value>) -> Result<Value> {
    match name {
        "automation_create" => create(host, decode_tool(name, arguments)?),
        "automation_status" => {
            let input: Lookup = decode_tool(name, arguments)?;
            host.check_workspace(input.workspace_id.as_deref())?;
            Ok(state::load(host, &input.run_id)?.snapshot())
        }
        "automation_events" => {
            let input: Events = decode_tool(name, arguments)?;
            host.check_workspace(input.workspace_id.as_deref())?;
            state::events(host, input)
        }
        "automation_control" => control(host, decode_tool(name, arguments)?),
        "automation_run" | "automation_finalize" => advance(
            host,
            decode_tool(name, arguments)?,
            name == "automation_finalize",
        ),
        _ => Err(RuntimeError::NotFound("Unknown automation tool".into())),
    }
}

fn invalid(detail: &str) -> RuntimeError {
    RuntimeError::Input(detail.to_owned())
}
fn conflict(detail: &str) -> RuntimeError {
    RuntimeError::Conflict(detail.to_owned())
}
fn workspace(host: &McpHost) -> &str {
    &host.files.workspace().id
}

fn arguments(host: &McpHost, step: &Step) -> Result<Map<String, Value>> {
    let mut args = step.input.clone();
    if args
        .get("workspaceId")
        .is_some_and(|v| v != workspace(host))
    {
        return Err(RuntimeError::Denied(
            "An automation step cannot change projects".into(),
        ));
    }
    args.insert("workspaceId".into(), json!(workspace(host)));
    Ok(args)
}

fn validate_plan(host: &McpHost, plan: &Plan) -> Result<()> {
    if plan.name.trim().is_empty()
        || plan.name.len() > 160
        || !(1..=MAX_STEPS).contains(&plan.steps.len())
    {
        return Err(invalid(
            "Give the automation a short name and 1 to 24 ordered steps",
        ));
    }
    let encoded = serde_json::to_vec(plan).map_err(|_| RuntimeError::Unavailable)?;
    if encoded.len() > MAX_PLAN_BYTES {
        return Err(RuntimeError::Limit("Automation plan exceeds 48 KiB".into()));
    }
    if crate::files::contains_credentials(&encoded) {
        return Err(crate::files::secret_access_denied());
    }
    let mut seen = HashSet::new();
    for step in &plan.steps {
        if step.id.is_empty()
            || step.id.len() > 64
            || !step
                .id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            || !seen.insert(&step.id)
        {
            return Err(invalid(
                "Provide unique step IDs using letters, numbers, dots, hyphens or underscores",
            ));
        }
        if let Some(expect) = &step.expect
            && (expect.pointer.len() > 256
                || !expect.pointer.starts_with('/')
                || expect.equals.is_array()
                || expect.equals.is_object()
                || expect.equals.to_string().len() > 1024)
        {
            return Err(invalid(
                "An expectation needs a short JSON Pointer and a scalar value",
            ));
        }
        let name = step.tool.name();
        let args = arguments(host, step)?;
        let contract = catalog()
            .iter()
            .find(|entry| entry.name == name)
            .ok_or(RuntimeError::Unavailable)?;
        if !(contract.valid_input)(&args) {
            return Err(invalid(
                "Invalid step input. Check the selected tool schema",
            ));
        }
        let (project, _) = host.admit(name, &args)?;
        if project.files.workspace() != host.files.workspace()
            || super::policy::classification(name, &args) != Some(Permission::Read)
        {
            return Err(RuntimeError::Denied(
                "Every step must read from the same project".into(),
            ));
        }
    }
    Ok(())
}

fn live_goal(host: &McpHost, id: &str) -> Result<i64> {
    let goal = host.read_child(
        "get_goal",
        json!({"workspaceId":workspace(host),"goalId":id}),
    )?;
    if goal["status"] != "active" {
        return Err(conflict("An active goal is required"));
    }
    goal["userIntentRevision"]
        .as_i64()
        .ok_or(RuntimeError::Unavailable)
}

fn create(host: &McpHost, input: Create) -> Result<Value> {
    host.check_workspace(input.workspace_id.as_deref())?;
    let intent = live_goal(host, &input.goal_id)?;
    validate_plan(host, &input.plan)?;
    Ok(state::create(host, input, intent)?.snapshot())
}

fn control(host: &McpHost, input: Control) -> Result<Value> {
    host.check_workspace(input.workspace_id.as_deref())?;
    let mut run = state::load(host, &input.run_id)?;
    run.check(&input.goal_id, input.expected_revision)?;
    if let Some(text) = input.summary.as_deref()
        && (text.len() > 1024 || crate::desktop_ext::sensitive_diagnostic(text))
    {
        return Err(invalid(
            "Control summary is too long or contains sensitive data",
        ));
    }
    let (status, event) = match input.action {
        Action::Pause if matches!(run.status, Status::Active | Status::Running) => {
            (Status::Paused, "paused")
        }
        Action::Resume if matches!(run.status, Status::Paused | Status::Blocked) => {
            run.check_goal(host)?;
            (Status::Active, "resumed")
        }
        Action::Cancel if !matches!(run.status, Status::Completed | Status::Cancelled) => {
            if !input.user_confirmed {
                return Err(RuntimeError::Denied(
                    "Cancelling an automation requires explicit confirmation".into(),
                ));
            }
            (Status::Cancelled, "cancelled")
        }
        _ => {
            return Err(conflict(
                "This action is unavailable in the current automation state",
            ));
        }
    };
    run.transition(host, status, event, json!({"summary":input.summary}))?;
    Ok(run.snapshot())
}

fn advance(host: &McpHost, input: Advance, finalize: bool) -> Result<Value> {
    host.check_workspace(input.workspace_id.as_deref())?;
    let mut run = state::load(host, &input.run_id)?;
    run.check(&input.goal_id, input.expected_revision)?;
    run.check_goal(host)?;
    if finalize {
        if run.status != Status::Completing || run.next_step != run.plan.steps.len() {
            return Err(conflict("Complete every automation step before finalizing"));
        }
        run.transition(host, Status::Completed, "finalized", json!({}))?;
        return Ok(run.snapshot());
    }
    if run.status != Status::Active {
        return Err(conflict("Only active automations can run a step"));
    }
    let index = run.next_step;
    let step = run.plan.steps.get(index).ok_or(RuntimeError::Unavailable)?;
    let name = step.tool.name();
    let id = step.id.clone();
    let args = arguments(host, step)?;
    run.transition(
        host,
        Status::Running,
        "step_started",
        json!({"stepId":id,"tool":name}),
    )?;
    // Do not hold a SQLite transaction while invoking the read. A simultaneous
    // pause or cancellation wins the next revision and discards this output.
    let value = match host.read_child(name, Value::Object(args)) {
        Ok(value) if !host.cancelled.load(Ordering::Acquire) => value,
        result => {
            let error = result.err().unwrap_or(RuntimeError::Unavailable);
            run.transition(
                host,
                Status::Blocked,
                "step_blocked",
                json!({"stepId":id,"tool":name,"code":error.code()}),
            )?;
            return Err(error);
        }
    };
    let verified = run.plan.steps[index]
        .expect
        .as_ref()
        .is_none_or(|check| value.pointer(&check.pointer) == Some(&check.equals));
    let bytes = serde_json::to_vec(&value).map_err(|_| RuntimeError::Unavailable)?;
    let evidence = json!({"stepId":id,"tool":name,"verified":verified,"bytes":bytes.len(),
        "sha256":hex::encode(Sha256::digest(&bytes))});
    if verified {
        run.next_step += 1;
        let next = if run.next_step == run.plan.steps.len() {
            Status::Completing
        } else {
            Status::Active
        };
        run.transition(host, next, "step_completed", evidence.clone())?;
    } else {
        run.transition(
            host,
            Status::Blocked,
            "expectation_failed",
            evidence.clone(),
        )?;
    }
    let mut snapshot = run.snapshot();
    snapshot["observation"] = evidence;
    snapshot["outputOmitted"] = json!(bytes.len() > MAX_OUTPUT_BYTES);
    if bytes.len() <= MAX_OUTPUT_BYTES {
        snapshot["result"] = value;
    }
    Ok(snapshot)
}
