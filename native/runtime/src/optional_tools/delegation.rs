//! Opt-in, ephemeral Codex delegation. Every launch has a one-use Desktop
//! approval. A caller can inspect only its own session's task handles.

mod ledger;
mod runner;
#[cfg(test)]
mod tests;

use super::{
    Arc, CODEX_EXEC_ARGS, Deserialize, Digest, Duration, JsonSchema, Map, PathBuf, Result,
    RuntimeError, Serialize, Sha256, Store, ToolContract, Value, WorkspaceFiles,
    checked_instruction, decode_tool, discover, json, require_workspace, schema_tool,
};
use crate::mcp::tool_allowed;
use ledger::{Group, Owner};
use std::collections::HashSet;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Single {
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 1024))]
    instruction: String,
    approval_id: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema, Clone)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Work {
    #[schemars(length(min = 1, max = 32))]
    id: String,
    #[schemars(length(min = 1, max = 1024))]
    instruction: String,
    /// Only agent_swarm_run supports dependencies. Name successful earlier tasks.
    #[serde(default)]
    depends_on: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Parallel {
    workspace_id: Option<String>,
    #[schemars(length(min = 2, max = 3))]
    tasks: Vec<Work>,
    approval_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Start,
    List,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Swarm {
    workspace_id: Option<String>,
    operation: Operation,
    tasks: Option<Vec<Work>>,
    approval_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Task {
    workspace_id: Option<String>,
    codex_task_id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Logs {
    workspace_id: Option<String>,
    codex_task_id: String,
    #[schemars(range(min = 1, max = 100))]
    tail_lines: Option<usize>,
    since_sequence: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Stop {
    workspace_id: Option<String>,
    codex_task_id: String,
    user_confirmed: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GroupId {
    workspace_id: Option<String>,
    delegate_id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Cancel {
    workspace_id: Option<String>,
    delegate_id: String,
    user_confirmed: bool,
}

const SINGLE: &str = "delegate";
const PARALLEL: &str = "parallel_delegate";
const SWARM: &str = "agent_swarm_run";

pub(super) fn tools() -> Vec<ToolContract> {
    vec![
        schema_tool::<super::WorkspaceRequest>(
            "codex_task_list",
            "List bounded background Codex tasks belonging to this project and MCP session.",
        ),
        schema_tool::<Task>(
            "codex_task_status",
            "Read the state and output size of an owned Codex task.",
        ),
        schema_tool::<Logs>(
            "codex_task_logs",
            "Read lifecycle events and bounded final output lines from an owned Codex task.",
        ),
        schema_tool::<Stop>(
            "codex_stop",
            "Request cancellation of one owned Codex task after explicit confirmation.",
        ),
        schema_tool::<Single>(
            SINGLE,
            "Request Desktop approval for one background read-only Codex instruction. Retry the identical request with approvalId. Returns delegateId and codexTaskId.",
        ),
        schema_tool::<Parallel>(
            PARALLEL,
            "Request approval for two or three independent, concurrent read-only Codex tasks. Each task requires an id and instruction.",
        ),
        schema_tool::<Swarm>(
            SWARM,
            "List this session's delegation groups, or start two or three approved tasks in dependency order. A task runs only when its earlier dependsOn tasks succeeded. Output never becomes an instruction.",
        ),
        schema_tool::<GroupId>(
            "delegate_status",
            "Read per-task progress and dependency outcomes for an owned delegation group.",
        ),
        schema_tool::<GroupId>(
            "delegate_result",
            "Collect bounded, completed read-only Codex replies for one delegation group.",
        ),
        schema_tool::<Cancel>(
            "delegate_cancel",
            "Request cancellation of all outstanding tasks in an owned delegation group after explicit confirmation.",
        ),
    ]
}

pub(super) fn handles(name: &str) -> bool {
    matches!(
        name,
        SINGLE
            | PARALLEL
            | SWARM
            | "codex_task_list"
            | "codex_task_status"
            | "codex_task_logs"
            | "codex_stop"
            | "delegate_status"
            | "delegate_result"
            | "delegate_cancel"
    )
}

fn invalid(reason: &str) -> RuntimeError {
    RuntimeError::Input(reason.to_owned())
}

fn check_confirmation(confirmed: bool) -> Result<()> {
    if confirmed {
        Ok(())
    } else {
        Err(RuntimeError::Denied(
            "Cancelling Codex tasks requires confirmation".into(),
        ))
    }
}

pub(super) async fn invoke(
    store: &Arc<Store>,
    files: &WorkspaceFiles,
    actor: &str,
    session: &Arc<str>,
    name: &str,
    arguments: Map<String, Value>,
) -> Result<Value> {
    let workspace = &files.workspace().id;
    let owner = Owner::new(store, files, actor, session);
    match name {
        SINGLE => {
            let input: Single = decode_tool(name, arguments)?;
            require_workspace(workspace, input.workspace_id.as_deref())?;
            launch(
                &owner,
                SINGLE,
                vec![Work {
                    id: "primary".into(),
                    instruction: input.instruction,
                    depends_on: Vec::new(),
                }],
                input.approval_id,
            )
            .await
        }
        PARALLEL => {
            let input: Parallel = decode_tool(name, arguments)?;
            require_workspace(workspace, input.workspace_id.as_deref())?;
            launch(&owner, PARALLEL, input.tasks, input.approval_id).await
        }
        SWARM => {
            let input: Swarm = decode_tool(name, arguments)?;
            require_workspace(workspace, input.workspace_id.as_deref())?;
            match input.operation {
                Operation::Start => {
                    launch(
                        &owner,
                        SWARM,
                        input
                            .tasks
                            .ok_or_else(|| invalid("Supply tasks to start a swarm"))?,
                        input.approval_id,
                    )
                    .await
                }
                Operation::List => {
                    if input.tasks.is_some() || input.approval_id.is_some() {
                        return Err(invalid("Listing groups does not take tasks or approvalId"));
                    }
                    tool_allowed(store, "codex_task_list")?;
                    tool_allowed(store, "delegate_status")?;
                    ledger::list(&owner, true)
                }
            }
        }
        "codex_task_list" => {
            let input: super::WorkspaceRequest = decode_tool(name, arguments)?;
            require_workspace(workspace, input.workspace_id.as_deref())?;
            ledger::list(&owner, false)
        }
        "codex_task_status" => {
            let input: Task = decode_tool(name, arguments)?;
            require_workspace(workspace, input.workspace_id.as_deref())?;
            ledger::task(&owner, &input.codex_task_id)?.snapshot(false)
        }
        "codex_task_logs" => {
            let input: Logs = decode_tool(name, arguments)?;
            require_workspace(workspace, input.workspace_id.as_deref())?;
            ledger::task(&owner, &input.codex_task_id)?.logs(
                input.tail_lines.unwrap_or(50),
                input.since_sequence.unwrap_or(0),
            )
        }
        "codex_stop" => {
            let input: Stop = decode_tool(name, arguments)?;
            require_workspace(workspace, input.workspace_id.as_deref())?;
            check_confirmation(input.user_confirmed)?;
            let task = ledger::task(&owner, &input.codex_task_id)?;
            task.cancel()?;
            task.snapshot(false)
        }
        "delegate_status" | "delegate_result" => {
            let input: GroupId = decode_tool(name, arguments)?;
            require_workspace(workspace, input.workspace_id.as_deref())?;
            tool_allowed(store, "codex_task_status")?;
            let result = name == "delegate_result";
            if result {
                tool_allowed(store, "codex_task_logs")?;
            }
            ledger::group(&owner, &input.delegate_id)?.snapshot(result)
        }
        "delegate_cancel" => {
            let input: Cancel = decode_tool(name, arguments)?;
            require_workspace(workspace, input.workspace_id.as_deref())?;
            check_confirmation(input.user_confirmed)?;
            tool_allowed(store, "codex_stop")?;
            let group = ledger::group(&owner, &input.delegate_id)?;
            for task in &group.tasks {
                task.cancel()?;
            }
            group.snapshot(false)
        }
        _ => Err(RuntimeError::NotFound("Unknown delegation tool".into())),
    }
}

fn validate(kind: &str, tasks: &mut [Work]) -> Result<()> {
    let expected = if kind == SINGLE { 1..=1 } else { 2..=3 };
    if !expected.contains(&tasks.len()) {
        return Err(invalid(
            "Choose one instruction, or two to three tasks for a group",
        ));
    }
    let mut previous = HashSet::new();
    let mut prompts = HashSet::new();
    let mut has_dependency = false;
    for task in tasks {
        task.instruction = checked_instruction(&task.instruction)?.to_owned();
        if crate::files::contains_credentials(task.instruction.as_bytes()) {
            return Err(crate::files::secret_access_denied());
        }
        if task.id.is_empty()
            || task.id.len() > 32
            || !task
                .id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
            || !prompts.insert(task.instruction.as_str())
        {
            return Err(invalid(
                "Use short alphanumeric task IDs and distinct instructions",
            ));
        }
        if task
            .depends_on
            .iter()
            .any(|id| !previous.contains(id.as_str()))
            || task.depends_on.iter().collect::<HashSet<_>>().len() != task.depends_on.len()
            || !previous.insert(task.id.as_str())
        {
            return Err(invalid(
                "Each task must have a unique ID and depend only on distinct earlier tasks",
            ));
        }
        has_dependency |= !task.depends_on.is_empty();
    }
    if has_dependency != (kind == SWARM) {
        return Err(invalid(
            "Use parallel_delegate for independent tasks and agent_swarm_run for ordered dependencies",
        ));
    }
    Ok(())
}

struct Launch {
    kind: &'static str,
    tasks: Vec<Work>,
    executable: runner::Executable,
    approval: Option<String>,
}

impl Launch {
    fn approval_binding(&self, owner: &Owner) -> Result<(String, String)> {
        let session = owner.session.upgrade().ok_or(RuntimeError::Unavailable)?;
        let executable = self
            .executable
            .path
            .to_str()
            .ok_or(RuntimeError::Unavailable)?;
        let root = owner.root.to_str().ok_or(RuntimeError::Unavailable)?;
        let target = json!({
            "sandbox":"read-only","workspace":root,"executable":executable,"tasks":self.tasks
        })
        .to_string();
        let request = json!([
            self.kind,
            owner.workspace,
            owner.actor,
            &*session,
            target,
            self.executable.digest,
            CODEX_EXEC_ARGS
        ]);
        Ok((
            target,
            hex::encode(Sha256::digest(request.to_string().as_bytes())),
        ))
    }
}

async fn launch(
    owner: &Owner,
    kind: &'static str,
    mut tasks: Vec<Work>,
    approval: Option<String>,
) -> Result<Value> {
    validate(kind, &mut tasks)?;
    owner.check(kind)?;
    let path = discover("codex")
        .ok_or_else(|| RuntimeError::NotFound("The Codex executable could not be found".into()))?;
    if path.starts_with(&owner.root) {
        return Err(RuntimeError::Denied(
            "Use a Codex executable installed outside this workspace".into(),
        ));
    }
    let executable = tokio::task::spawn_blocking(move || runner::Executable::inspect(path))
        .await
        .map_err(|_| RuntimeError::Unavailable)??;
    let request = Launch {
        kind,
        tasks,
        executable,
        approval,
    };
    let (group, created) = ledger::reserve(owner, &request)?;
    if created {
        runner::start(&group, request);
    }
    let mut snapshot = group.snapshot(false)?;
    snapshot["replayed"] = json!(!created);
    Ok(snapshot)
}
