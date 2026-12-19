//! Process, Git, and project-runner MCP tools.

use crate::mcp::ToolContract;
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Component, Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{McpHost, decode_tool, schema_tool, workspace_files::read_tool};
use crate::{
    Result, RuntimeError,
    process_logs::{LineBuffer, LogRing, MAX_ACTIVE, MAX_TERMINAL},
    shell::{self, ShellRequest},
};

const MAX_LOGS: usize = 500;
const DEFAULT_TIMEOUT_MS: u64 = 300_000;
const MAX_TIMEOUT_MS: u64 = 1_800_000;
const MAX_OUTPUT_BYTES: usize = 1_048_576;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProcessStart {
    #[schemars(length(min = 1, max = 128))]
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 4096))]
    executable: String,
    #[serde(default)]
    #[schemars(length(max = 512))]
    args: Vec<String>,
    #[schemars(length(max = 4096))]
    cwd: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProcessList {
    #[schemars(length(min = 1, max = 128))]
    workspace_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProcessId {
    #[schemars(length(min = 1, max = 128))]
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 128))]
    process_id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProcessLogs {
    #[schemars(length(min = 1, max = 128))]
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 128))]
    process_id: String,
    #[schemars(range(min = 1, max = 500))]
    max_lines: Option<usize>,
    #[schemars(range(min = 1, max = 500))]
    tail_lines: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GitRequest {
    #[schemars(length(min = 1, max = 128))]
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 32))]
    operation: String,
    #[serde(default)]
    #[schemars(length(max = 256))]
    paths: Vec<String>,
    #[schemars(length(max = 65536))]
    message: Option<String>,
    #[schemars(length(max = 256))]
    branch: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProjectTask {
    #[schemars(length(min = 1, max = 128))]
    workspace_id: Option<String>,
    #[schemars(range(min = 1, max = 1800000))]
    timeout_ms: Option<u64>,
    #[schemars(range(min = 1024, max = 1048576))]
    max_output_bytes: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Benchmark {
    workspace_id: Option<String>,
    #[schemars(range(min = 1, max = 5))]
    iterations: Option<u8>,
    #[schemars(range(min = 1, max = 300000))]
    timeout_ms: Option<u64>,
}

struct Managed {
    workspace_id: String,
    session_id: String,
    executable: String,
    args: Vec<String>,
    cwd: String,
    activity: Arc<crate::process_activity::Activity>,
    child: Child,
    #[cfg(windows)]
    tree: crate::windows_process_tree::ProcessTree,
    logs: Arc<Mutex<LogRing>>,
    started: Instant,
    state: &'static str,
    exit_code: Option<i32>,
    mutation: Option<crate::mutation_gate::MutationPermit>,
}

#[derive(Default)]
pub(crate) struct Processes {
    entries: Mutex<BTreeMap<String, Managed>>,
    pub(crate) events: crate::process_activity::Events,
}

pub(super) fn tools() -> Vec<ToolContract> {
    vec![
        schema_tool::<ProcessStart>(
            "process_start",
            "Start one executable with a separate argument list inside the authorized workspace and return its process handle immediately.",
        ),
        read_tool::<ProcessList>(
            "process_list",
            "List managed processes owned by this MCP connection with bounded log summaries.",
        ),
        read_tool::<ProcessId>(
            "process_status",
            "Read the current state of one managed process handle.",
        ),
        read_tool::<ProcessLogs>(
            "process_logs",
            "Read bounded recent stdout and stderr lines from one managed process.",
        ),
        schema_tool::<ProcessId>(
            "process_stop",
            "Stop one managed process owned by this MCP connection.",
        ),
        schema_tool::<GitRequest>(
            "git",
            "Run a bounded Git mutation (add, commit, switch or create a branch) inside the authorized workspace.",
        ),
        schema_tool::<ProjectTask>(
            "project_test",
            "Run the workspace test script behind its real package or Cargo project.",
        ),
        schema_tool::<ProjectTask>(
            "project_build",
            "Run the workspace build script behind its real package or Cargo project.",
        ),
        schema_tool::<ProjectTask>(
            "project_lint",
            "Run the workspace lint script behind its real package or Cargo project.",
        ),
        schema_tool::<ProjectTask>(
            "project_typecheck",
            "Run the workspace typecheck script behind its real package or Cargo project.",
        ),
        schema_tool::<ProcessList>(
            "project_dev",
            "Start the package dev script or locked Cargo project as a managed process. Use process_logs and process_stop with its handle.",
        ),
        schema_tool::<Benchmark>(
            "benchmark_run",
            "Measure the project's benchmark script or locked Cargo bench, with bounded repetitions and median wall time.",
        ),
        schema_tool::<ProjectTask>(
            "run_affected_tests",
            "Find tests linked to Git changes, run supported Node tests directly and use the full suite when coverage is uncertain.",
        ),
        schema_tool::<ProjectTask>(
            "verify_incremental",
            "Inspect Git changes, then check types and run tests when the worktree changed. Stop on a failed stage.",
        ),
    ]
}

pub(super) fn handles(name: &str) -> bool {
    matches!(
        name,
        "process_start"
            | "process_list"
            | "process_status"
            | "process_logs"
            | "process_stop"
            | "git"
            | "project_test"
            | "project_build"
            | "project_lint"
            | "project_typecheck"
            | "project_dev"
            | "benchmark_run"
            | "run_affected_tests"
            | "verify_incremental"
    )
}

fn log_line_limit(max_lines: Option<usize>, tail_lines: Option<usize>) -> Result<usize> {
    if max_lines.is_some() && tail_lines.is_some() && max_lines != tail_lines {
        return Err(RuntimeError::Input(
            "Use either maxLines or tailLines, or provide the same value in both".into(),
        ));
    }
    Ok(max_lines.or(tail_lines).unwrap_or(100))
}

pub(super) fn invoke(host: &McpHost, name: &str, arguments: Map<String, Value>) -> Result<Value> {
    match name {
        "process_start" => {
            let input: ProcessStart = decode_tool(name, arguments)?;
            host.check_workspace(input.workspace_id.as_deref())?;
            host.verify_idle_workspace()?;
            let mutation = host.store.enter_mutation(&host.files.workspace().id)?;
            host.verify_idle_workspace()?;
            host.verify_development_mutation()?;
            host.processes.start(
                mutation,
                &host.files.workspace().id,
                host.session_id(),
                &host.files.workspace().real_root_path,
                &input.executable,
                &input.args,
                input.cwd.as_deref().map(Path::new),
            )
        }
        "process_list" => {
            let input: ProcessList = decode_tool(name, arguments)?;
            host.check_workspace(input.workspace_id.as_deref())?;
            Ok(json!(
                host.processes
                    .list(&host.files.workspace().id, host.session_id())
            ))
        }
        "process_status" => {
            let input: ProcessId = decode_tool(name, arguments)?;
            host.check_workspace(input.workspace_id.as_deref())?;
            Ok(host.processes.status(
                &host.files.workspace().id,
                host.session_id(),
                &input.process_id,
            ))
        }
        "process_logs" => {
            let input: ProcessLogs = decode_tool(name, arguments)?;
            host.check_workspace(input.workspace_id.as_deref())?;
            Ok(host.processes.logs(
                &host.files.workspace().id,
                host.session_id(),
                &input.process_id,
                log_line_limit(input.max_lines, input.tail_lines)?,
            ))
        }
        "process_stop" => {
            let input: ProcessId = decode_tool(name, arguments)?;
            host.check_workspace(input.workspace_id.as_deref())?;
            // Stopping an owned native process must remain possible while a
            // legacy writer is being reconciled; it does not start new work.
            host.processes.stop(
                &host.files.workspace().id,
                host.session_id(),
                &input.process_id,
            )
        }
        "git" => git(host, decode_tool(name, arguments)?),
        "project_dev" => start_dev(host, decode_tool(name, arguments)?),
        "benchmark_run" => benchmark(host, decode_tool(name, arguments)?),
        "run_affected_tests" | "verify_incremental" => {
            check_changes(host, name, decode_tool(name, arguments)?)
        }
        "project_test" | "project_build" | "project_lint" | "project_typecheck" => {
            project_task(host, name, decode_tool(name, arguments)?)
        }
        _ => Err(RuntimeError::NotFound("Tool is not available".to_owned())),
    }
}

impl Processes {
    pub(crate) fn refresh_all(&self) {
        if let Ok(mut entries) = self.entries.try_lock() {
            retain_processes(&mut entries);
        }
    }

    pub(crate) fn has_active_in_workspace(&self, workspace: &str) -> Result<bool> {
        let mut entries = self.entries.lock().map_err(|_| RuntimeError::Unavailable)?;
        retain_processes(&mut entries);
        Ok(entries
            .values()
            .any(|entry| entry.workspace_id == workspace && !terminal(entry.state)))
    }

    fn start(
        &self,
        mutation: crate::mutation_gate::MutationPermit,
        workspace_id: &str,
        session_id: &str,
        root: &Path,
        executable: &str,
        args: &[String],
        cwd: Option<&Path>,
    ) -> Result<Value> {
        let executable = executable.trim();
        if executable.is_empty() || executable.len() > 4096 {
            return Err(RuntimeError::Input(
                "Enter an executable within the size limit".to_owned(),
            ));
        }
        let name = Path::new(executable)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "cmd" | "powershell" | "pwsh" | "sh" | "bash" | "zsh" | "cscript" | "wscript"
        ) {
            return Err(RuntimeError::Denied(
                "Start a real executable with separate arguments instead of a command interpreter"
                    .to_owned(),
            ));
        }
        if args.len() > 512 || args.iter().any(|argument| argument.len() > 32_768) {
            return Err(RuntimeError::Input(
                "The process arguments exceed the size limit".to_owned(),
            ));
        }
        let directory = match cwd {
            Some(value) => resolve_cwd(root, value)?,
            None => root.to_path_buf(),
        };
        let mut command = Command::new(executable);
        command
            .args(args)
            .current_dir(&directory)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let mut entries = self.entries.lock().map_err(lock_error)?;
        retain_processes(&mut entries);
        if entries
            .values()
            .filter(|entry| !terminal(entry.state))
            .count()
            >= MAX_ACTIVE
        {
            return Err(RuntimeError::Limit(
                "Too many active managed processes".to_owned(),
            ));
        }
        #[cfg(windows)]
        let (mut child, tree) =
            crate::windows_process_tree::spawn(&mut command).map_err(|error| {
                RuntimeError::Input(format!("Contained process could not be started: {error}"))
            })?;
        #[cfg(unix)]
        shell::isolate_process_group(&mut command);
        #[cfg(not(windows))]
        let mut child = command.spawn().map_err(|error| {
            RuntimeError::Input(format!("Process could not be started: {error}"))
        })?;
        let id = Uuid::new_v4().to_string();
        let label = Path::new(executable)
            .file_name()
            .and_then(|v| v.to_str())
            .unwrap_or("process");
        let label: String = label.chars().filter(|c| !c.is_control()).take(96).collect();
        let activity = self
            .events
            .start(&id, workspace_id, Some(session_id), &label);
        let logs = Arc::new(Mutex::new(LogRing::default()));
        if let Some(stdout) = child.stdout.take() {
            capture(stdout, Arc::clone(&logs), activity.clone(), false);
        }
        if let Some(stderr) = child.stderr.take() {
            capture(stderr, Arc::clone(&logs), activity.clone(), true);
        }
        let summary = json!({
            "id": id,
            "processId": id,
            "workspaceId": workspace_id,
            "sessionId": session_id,
            "executable": executable,
            "args": args,
            "cwd": directory.to_string_lossy(),
            "state": "running",
            "exitCode": null,
            "logSummary": "",
        });
        entries.insert(
            id,
            Managed {
                workspace_id: workspace_id.to_owned(),
                session_id: session_id.to_owned(),
                executable: executable.to_owned(),
                args: args.to_vec(),
                cwd: directory.to_string_lossy().into_owned(),
                activity,
                child,
                #[cfg(windows)]
                tree,
                logs,
                started: Instant::now(),
                state: "running",
                exit_code: None,
                mutation: Some(mutation),
            },
        );
        Ok(summary)
    }

    pub(crate) fn bind(&self, workspace: &str, session: &str, goal: &str, task: &str) {
        if let Ok(entries) = self.entries.lock()
            && let Some(entry) = entries.get(task)
        {
            entry.activity.bind(workspace, session, goal);
        }
    }

    pub(crate) fn goal_process(
        &self,
        workspace: &str,
        goal: &str,
        task: &str,
    ) -> Result<Option<Value>> {
        let mut entries = self.entries.lock().map_err(lock_error)?;
        let Some(entry) = entries
            .get_mut(task)
            .filter(|e| e.activity.belongs_to(workspace, goal))
        else {
            return Ok(None);
        };
        refresh(entry);
        let mut state =
            json!({"ownership":"owned","canCancel":entry.state=="running","state":entry.state});
        if entry.state == "running"
            && entry.child.try_wait()?.is_none()
            && let Some(sample) = crate::process_metrics::sample(Some(&entry.child))
        {
            state["workingSetBytes"] = json!(sample.bytes);
            if let Some(cpu) = sample.cpu {
                state["cpuPercent"] = json!(cpu)
            }
        }
        Ok(Some(state))
    }

    pub(crate) fn stop_goal_process(
        &self,
        workspace: &str,
        goal: &str,
        task: &str,
    ) -> Result<bool> {
        let session = self
            .entries
            .lock()
            .map_err(lock_error)?
            .get(task)
            .filter(|e| e.activity.belongs_to(workspace, goal))
            .map(|e| e.session_id.clone());
        let Some(session) = session else {
            return Ok(false);
        };
        let result = self.stop(workspace, &session, task)?;
        Ok(result["stopped"] == true
            && self
                .goal_process(workspace, goal, task)?
                .is_some_and(|p| p["state"] == "stopped"))
    }

    pub(crate) fn desktop_list(&self) -> Result<Vec<Value>> {
        let mut entries = self.entries.lock().map_err(lock_error)?;
        retain_processes(&mut entries);
        Ok(entries.iter().map(|(id,entry)| json!({
            "id":id,"processId":id,"workspaceId":entry.workspace_id,"sessionId":entry.session_id,
            "executable":entry.activity.label,"args":[],"state":entry.state,"exitCode":entry.exit_code,"logSummary":""
        })).collect())
    }

    pub(crate) fn desktop_stop(&self, id: &str) -> Result<Option<Value>> {
        let owner = self
            .entries
            .lock()
            .map_err(lock_error)?
            .get(id)
            .map(|e| (e.workspace_id.clone(), e.session_id.clone()));
        match owner {
            Some((workspace, session)) => self.stop(&workspace, &session, id).map(Some),
            None => Ok(None),
        }
    }

    fn list(&self, workspace: &str, session: &str) -> Vec<Value> {
        let Ok(mut entries) = self.entries.lock() else {
            return Vec::new();
        };
        retain_processes(&mut entries);
        entries
            .iter_mut()
            .filter(|(_, entry)| entry.workspace_id == workspace && entry.session_id == session)
            .map(|(id, entry)| {
                refresh(entry);
                let log_summary = entry
                    .logs
                    .lock()
                    .map(|logs| {
                        logs.lines()
                            .iter()
                            .rev()
                            .take(20)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                json!({
                    "id": id,
                    "processId": id,
                    "workspaceId": entry.workspace_id,
                    "sessionId": entry.session_id,
                    "executable": entry.executable,
                    "args": entry.args,
                    "cwd": entry.cwd,
                    "state": entry.state,
                    "exitCode": entry.exit_code,
                    "logSummary": log_summary,
                })
            })
            .collect()
    }

    fn status(&self, workspace: &str, session: &str, process_id: &str) -> Value {
        let Ok(mut entries) = self.entries.lock() else {
            return json!({ "processId": process_id, "state": "missing" });
        };
        let Some(entry) = entries
            .get_mut(process_id)
            .filter(|entry| entry.workspace_id == workspace && entry.session_id == session)
        else {
            return json!({ "processId": process_id, "state": "missing" });
        };
        refresh(entry);
        json!({
            "processId": process_id,
            "workspaceId": entry.workspace_id,
            "executable": entry.executable,
            "args": entry.args,
            "cwd": entry.cwd,
            "state": entry.state,
            "exitCode": entry.exit_code,
        })
    }

    fn logs(&self, workspace: &str, session: &str, process_id: &str, max_lines: usize) -> Value {
        let Ok(mut entries) = self.entries.lock() else {
            return json!({ "processId": process_id, "state": "missing", "lines": [] });
        };
        let Some(entry) = entries
            .get_mut(process_id)
            .filter(|entry| entry.workspace_id == workspace && entry.session_id == session)
        else {
            return json!({ "processId": process_id, "state": "missing", "lines": [] });
        };
        refresh(entry);
        let Ok(logs) = entry.logs.lock() else {
            return json!({
                "processId": process_id,
                "state": entry.state,
                "exitCode": entry.exit_code,
                "lines": [],
            });
        };
        let total = logs.lines().len();
        let requested = max_lines.clamp(1, MAX_LOGS);
        let lines: Vec<_> = logs
            .lines()
            .iter()
            .skip(total.saturating_sub(requested))
            .cloned()
            .collect();
        json!({
            "processId": process_id,
            "state": entry.state,
            "exitCode": entry.exit_code,
            "lines": lines,
            "totalLines": total,
            "truncated": total > requested,
        })
    }

    fn stop(&self, workspace: &str, session: &str, process_id: &str) -> Result<Value> {
        let mut entries = self.entries.lock().map_err(lock_error)?;
        let Some(entry) = entries
            .get_mut(process_id)
            .filter(|entry| entry.workspace_id == workspace && entry.session_id == session)
        else {
            return Ok(json!({ "stopped": false }));
        };
        refresh(entry);
        if terminal(entry.state) {
            return Ok(json!({"stopped":false}));
        }
        {
            #[cfg(windows)]
            let termination = entry.tree.terminate();
            #[cfg(unix)]
            let termination = shell::signal_process_group(entry.child.id())
                .or_else(|error| shell::check_signal_error(&mut entry.child, error));
            #[cfg(not(any(windows, unix)))]
            let termination = entry.child.kill();
            if let Err(error) = termination {
                if entry.state != "termination_unverified" {
                    entry.activity.record("termination_unverified", None);
                }
                entry.state = "termination_unverified";
                return Err(error.into());
            }
            entry.child.wait()?;
            entry.state = "stopped";
            entry.activity.record("stopped", None);
            entry.mutation.take();
        }
        Ok(json!({ "stopped": true }))
    }
}

fn git(host: &McpHost, request: GitRequest) -> Result<Value> {
    host.check_workspace(request.workspace_id.as_deref())?;
    let root = host.files.workspace().real_root_path.clone();
    let operation = request.operation.trim().to_ascii_lowercase();
    if operation != "status" {
        host.verify_development_mutation()?;
    }
    let mut args: Vec<String> = Vec::new();
    match operation.as_str() {
        "status" => {
            args.extend(["-c", "core.quotepath=false", "status", "--short"].map(str::to_owned))
        }
        "add" => {
            args.extend(["-c", "core.quotepath=false", "add", "--"].map(str::to_owned));
            if request.paths.is_empty() {
                args.push(".".to_owned());
            } else {
                args.extend(request.paths.iter().cloned());
            }
        }
        "commit" => {
            let message = request
                .message
                .as_deref()
                .map(str::trim)
                .filter(|message| !message.is_empty())
                .ok_or_else(|| RuntimeError::Input("A commit message is required".to_owned()))?;
            if message.len() > 65_536 {
                return Err(RuntimeError::Input(
                    "The commit message exceeds the size limit".to_owned(),
                ));
            }
            args.extend(["commit", "-m", message].map(str::to_owned));
        }
        "create_branch" => {
            let branch = checked_branch(request.branch.as_deref())?;
            args.extend(["switch", "-c", &branch].map(str::to_owned));
        }
        "switch_branch" => {
            let branch = checked_branch(request.branch.as_deref())?;
            args.extend(["switch", &branch].map(str::to_owned));
        }
        _ => {
            return Err(RuntimeError::Input(
                "Use status, add, commit, create_branch or switch_branch for the native Git tool"
                    .to_owned(),
            ));
        }
    }
    let git_args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = run_program(
        &root,
        "git",
        &git_args,
        DEFAULT_TIMEOUT_MS,
        MAX_OUTPUT_BYTES,
    )?;
    Ok(json!({
        "tool": "git",
        "operation": operation,
        "executable": "git",
        "args": args,
        "result": result,
    }))
}

fn checked_branch(value: Option<&str>) -> Result<String> {
    let branch = value
        .map(str::trim)
        .filter(|branch| !branch.is_empty())
        .ok_or_else(|| RuntimeError::Input("A branch name is required".to_owned()))?;
    if branch.len() > 256
        || branch.starts_with('-')
        || branch
            .chars()
            .any(|character| character.is_whitespace() || "\"'`$&|;<>()\\".contains(character))
    {
        return Err(RuntimeError::Input("Invalid branch name".to_owned()));
    }
    Ok(branch.to_owned())
}

fn start_dev(host: &McpHost, input: ProcessList) -> Result<Value> {
    host.check_workspace(input.workspace_id.as_deref())?;
    let script = project_command(&host.files.workspace().real_root_path, "project_dev")?;
    // All tokens are fixed runner names or literal arguments from project_command.
    let mut parts = script.split_ascii_whitespace();
    let runner = parts.next().ok_or(RuntimeError::Unavailable)?;
    let executable = if cfg!(windows) && matches!(runner, "npm" | "corepack" | "yarn") {
        format!("{runner}.cmd")
    } else {
        runner.to_owned()
    };
    let args = json!({"workspaceId":host.files.workspace().id,"executable":executable,"args":parts.collect::<Vec<_>>()});
    let arguments = args.as_object().cloned().ok_or(RuntimeError::Unavailable)?;
    let (scoped, policy) = host.admit("process_start", &arguments)?;
    if scoped.files.workspace() != host.files.workspace() {
        return Err(RuntimeError::Denied("Project changed".into()));
    }
    let mut result = scoped.call("process_start", arguments, &policy)?;
    result["projectCommand"] = json!(script);
    Ok(result)
}

fn benchmark(host: &McpHost, input: Benchmark) -> Result<Value> {
    host.check_workspace(input.workspace_id.as_deref())?;
    let iterations = input.iterations.unwrap_or(3);
    let timeout = input.timeout_ms.unwrap_or(60_000);
    if !(1..=5).contains(&iterations) || !(1..=300_000).contains(&timeout) {
        return Err(RuntimeError::Input(
            "Choose 1–5 iterations and 1–300000 ms per run".into(),
        ));
    }
    let mut samples = Vec::new();
    let mut last = Value::Null;
    for _ in 0..iterations {
        if host.cancelled.load(std::sync::atomic::Ordering::Acquire) {
            return Err(RuntimeError::Unavailable);
        }
        let start = Instant::now();
        last = project_task(
            host,
            "benchmark_run",
            ProjectTask {
                workspace_id: input.workspace_id.clone(),
                timeout_ms: Some(timeout),
                max_output_bytes: Some(65536),
            },
        )?;
        if last["exitCode"] != 0 || last["timedOut"] == true {
            break;
        }
        samples.push(start.elapsed().as_millis() as u64);
    }
    let mut sorted = samples.clone();
    sorted.sort_unstable();
    let n = sorted.len();
    let median = (n != 0).then(|| (sorted[(n - 1) / 2] + sorted[n / 2]) as f64 / 2.0);
    Ok(
        json!({"samplesMs":samples,"medianMs":median,"completed":n,"passed":n==iterations as usize,"last":last}),
    )
}

fn check_changes(host: &McpHost, name: &str, request: ProjectTask) -> Result<Value> {
    host.check_workspace(request.workspace_id.as_deref())?;
    let id = &host.files.workspace().id;
    let status = host.read_child("git_status", json!({"workspaceId":id}))?;
    let changed = status["entries"]
        .as_array()
        .ok_or(RuntimeError::Unavailable)?;
    if changed.is_empty() && status["truncated"] != true {
        return Ok(json!({"executed":false,"reason":"clean_worktree","checks":[]}));
    }
    let root = &host.files.workspace().real_root_path;
    let mut steps = Vec::new();
    if name == "verify_incremental" && project_command(root, "project_typecheck").is_ok() {
        steps.push("project_typecheck");
    }
    steps.push("project_test");
    let mut checks = Vec::new();
    let mut passed = true;
    for step in steps {
        let args = json!({"workspaceId":id,"timeoutMs":request.timeout_ms,"maxOutputBytes":request.max_output_bytes});
        let arguments = args.as_object().cloned().ok_or(RuntimeError::Unavailable)?;
        let (scoped, policy) = host.admit(step, &arguments)?;
        if scoped.files.workspace() != host.files.workspace() {
            return Err(RuntimeError::Denied("Project changed".into()));
        }
        if host.cancelled.load(std::sync::atomic::Ordering::Acquire) {
            return Err(RuntimeError::Unavailable);
        }
        let mut targets = std::collections::BTreeSet::new();
        let targeted = step == "project_test"
            && name == "run_affected_tests"
            && status["truncated"] != true
            && changed.len() <= 12
            && node_test_runner(host)?
            && host.read_child("workspace_index_status", json!({"workspaceId":id}))?["indexed"]
                == true;
        if targeted {
            for entry in changed {
                let path = entry["path"].as_str().ok_or(RuntimeError::Unavailable)?;
                if entry["oldPath"].is_string() || !path.ends_with(".js") {
                    targets.clear();
                    break;
                }
                let related = host.read_child(
                    "test_context",
                    json!({"workspaceId":id,"path":path,"depth":8,"limit":50}),
                )?;
                let tests = related["tests"]
                    .as_array()
                    .ok_or(RuntimeError::Unavailable)?;
                if tests.is_empty() || related["truncated"] == true || related["hasMore"] == true {
                    targets.clear();
                    break;
                }
                for test in tests {
                    let p = test["path"].as_str().unwrap_or("");
                    if !p.ends_with(".js")
                        || p.starts_with('-')
                        || !p
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"_./-".contains(&c))
                    {
                        return Err(RuntimeError::Input(
                            "Run the full project tests for nonstandard test paths".into(),
                        ));
                    }
                    let relative = host.files.scoped_path(Path::new(p))?;
                    host.files.canonical_read_path(relative)?;
                    targets.insert(p.to_owned());
                }
            }
        }
        let result = if !targets.is_empty() && targets.len() <= 50 {
            let command = format!(
                "node --test {}",
                targets.iter().cloned().collect::<Vec<_>>().join(" ")
            );
            host.verify_development_mutation()?;
            let mut result = shell::invoke(
                &host.files,
                ShellRequest {
                    workspace_id: Some(id.clone()),
                    command,
                    cwd: None,
                    timeout_ms: request.timeout_ms,
                    max_output_bytes: request.max_output_bytes,
                },
                host.store.shell_jobs.start(id, host.session_id(), name),
            )?;
            result["selectedTests"] = json!(targets);
            result
        } else {
            scoped.call(step, arguments, &policy)?
        };
        passed = result["exitCode"] == 0 && result["timedOut"] != true;
        checks.push(json!({"tool":step,"result":result}));
        if !passed {
            break;
        }
    }
    Ok(json!({"executed":true,"changedFiles":changed.len(),"checks":checks,"passed":passed}))
}

fn node_test_runner(host: &McpHost) -> Result<bool> {
    let mut bytes = Vec::new();
    let file = match host.files.open_guarded_read(Path::new("package.json")) {
        Ok(file) => file,
        Err(_) => return Ok(false),
    };
    file.take(1_048_576).read_to_end(&mut bytes)?;
    Ok(serde_json::from_slice::<Value>(&bytes)
        .is_ok_and(|pkg| pkg["scripts"]["test"] == "node --test"))
}

fn project_task(host: &McpHost, name: &str, request: ProjectTask) -> Result<Value> {
    host.check_workspace(request.workspace_id.as_deref())?;
    let root = &host.files.workspace().real_root_path;
    let command = project_command(root, name)?;
    host.verify_development_mutation()?;
    let mut response = shell::invoke(
        &host.files,
        ShellRequest {
            workspace_id: request.workspace_id,
            command: command.clone(),
            cwd: None,
            timeout_ms: Some(request.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS)),
            max_output_bytes: Some(request.max_output_bytes.unwrap_or(MAX_OUTPUT_BYTES)),
        },
        host.store
            .shell_jobs
            .start(&host.files.workspace().id, host.session_id(), name),
    )?;
    response["tool"] = json!(name);
    response["projectCommand"] = json!(command);
    Ok(response)
}

fn project_command(root: &Path, name: &str) -> Result<String> {
    let script = match name {
        "project_test" => "test",
        "project_build" => "build",
        "project_lint" => "lint",
        "project_typecheck" => "typecheck",
        "project_dev" => "dev",
        "benchmark_run" => "benchmark",
        _ => {
            return Err(RuntimeError::NotFound(
                "Project task is not available".to_owned(),
            ));
        }
    };
    if let Ok(package) = std::fs::read_to_string(root.join("package.json"))
        && let Ok(package) = serde_json::from_str::<Value>(&package)
        && package["scripts"][script].as_str().is_some()
    {
        let manager = if root.join("pnpm-lock.yaml").is_file() {
            "corepack pnpm@10.15.0"
        } else if root.join("yarn.lock").is_file() {
            "yarn"
        } else {
            "npm"
        };
        return Ok(format!("{manager} run {script}"));
    }
    if root.join("Cargo.toml").is_file() {
        return Ok(match script {
            "test" => "cargo test --locked".to_owned(),
            "build" => "cargo build --locked".to_owned(),
            "lint" => "cargo clippy --locked --all-targets -- -D warnings".to_owned(),
            "typecheck" => "cargo check --locked".to_owned(),
            "dev" => "cargo run --locked".to_owned(),
            "benchmark" => "cargo bench --locked".to_owned(),
            _ => unreachable!(),
        });
    }
    Err(RuntimeError::Input(format!(
        "No supported {script} runner was found in this workspace"
    )))
}

fn run_program(
    root: &Path,
    program: &str,
    args: &[&str],
    timeout_ms: u64,
    max_output: usize,
) -> Result<Value> {
    let started = Instant::now();
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    #[cfg(windows)]
    let (mut child, tree) = crate::windows_process_tree::spawn(&mut command).map_err(|error| {
        RuntimeError::Input(format!(
            "{program} could not be started in a process tree: {error}"
        ))
    })?;
    #[cfg(not(windows))]
    let mut child = command
        .spawn()
        .map_err(|error| RuntimeError::Input(format!("{program} could not be started: {error}")))?;
    let stdout = child.stdout.take().ok_or(RuntimeError::Unavailable)?;
    let stderr = child.stderr.take().ok_or(RuntimeError::Unavailable)?;
    let out = thread::spawn(move || read_bounded(stdout, max_output));
    let err = thread::spawn(move || read_bounded(stderr, max_output));
    let timeout = Duration::from_millis(timeout_ms.clamp(1, MAX_TIMEOUT_MS));
    #[cfg(windows)]
    let (status, timed_out) = tree.wait(&mut child, started, timeout)?;
    #[cfg(not(windows))]
    let (status, timed_out) = loop {
        match child.try_wait() {
            Ok(Some(status)) => break (Some(status), false),
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                break (None, true);
            }
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error.into());
            }
        }
    };
    let (stdout, stdout_truncated) = out.join().unwrap_or_default();
    let (stderr, stderr_truncated) = err.join().unwrap_or_default();
    Ok(json!({
        "exitCode": status.and_then(|status| status.code()),
        "timedOut": timed_out,
        "durationMs": started.elapsed().as_millis().min(i64::MAX as u128) as i64,
        "stdout": String::from_utf8_lossy(&stdout),
        "stderr": String::from_utf8_lossy(&stderr),
        "stdoutTruncated": stdout_truncated,
        "stderrTruncated": stderr_truncated,
    }))
}

fn read_bounded(mut reader: impl Read, limit: usize) -> (Vec<u8>, bool) {
    let mut output = Vec::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut truncated = false;
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                let remaining = limit.saturating_sub(output.len());
                if read <= remaining {
                    output.extend_from_slice(&buffer[..read]);
                } else {
                    output.extend_from_slice(&buffer[..remaining]);
                    truncated = true;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    (output, truncated)
}

fn capture<R>(
    mut reader: R,
    logs: Arc<Mutex<LogRing>>,
    activity: Arc<crate::process_activity::Activity>,
    stderr: bool,
) where
    R: Read + Send + 'static,
{
    thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        let mut lines = LineBuffer::default();
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    activity.output(stderr);
                    let Ok(mut logs) = logs.lock() else { return };
                    lines.push(&buffer[..count], |line| logs.push(line));
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        if let Some(line) = lines.finish()
            && let Ok(mut logs) = logs.lock()
        {
            logs.push(line);
        }
    });
}

fn terminal(state: &str) -> bool {
    matches!(state, "exited" | "failed" | "stopped")
}

fn retain_processes(entries: &mut BTreeMap<String, Managed>) {
    for entry in entries.values_mut() {
        refresh(entry);
    }
    let mut completed: Vec<_> = entries
        .iter()
        .filter(|(_, entry)| terminal(entry.state))
        .map(|(id, entry)| (entry.started, id.clone()))
        .collect();
    completed.sort_unstable();
    let excess = completed.len().saturating_sub(MAX_TERMINAL);
    for (_, id) in completed.into_iter().take(excess) {
        entries.remove(&id);
    }
}

fn refresh(entry: &mut Managed) {
    if terminal(entry.state) {
        return;
    }
    match entry.child.try_wait() {
        Ok(Some(status)) => {
            #[cfg(windows)]
            match entry.tree.active() {
                Ok(false) => (),
                Ok(true) => {
                    if entry.state != "termination_unverified" {
                        entry.state = "running";
                    }
                    return;
                }
                Err(_) => {
                    if entry.state != "termination_unverified" {
                        entry.activity.record("termination_unverified", None);
                    }
                    entry.state = "termination_unverified";
                    return;
                }
            }
            entry.exit_code = status.code();
            entry.state = if status.success() { "exited" } else { "failed" };
            entry.activity.record(entry.state, status.code());
            entry.mutation.take();
        }
        Ok(None) => entry.state = "running",
        Err(_) => entry.state = "termination_unverified",
    }
}

fn resolve_cwd(root: &Path, value: &Path) -> Result<PathBuf> {
    if value
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(RuntimeError::Denied(
            "The process working directory must stay inside the workspace".to_owned(),
        ));
    }
    let candidate = if value.is_absolute() {
        value.to_path_buf()
    } else {
        root.join(value)
    };
    let canonical = dunce::canonicalize(&candidate)
        .map_err(|_| RuntimeError::Input("The process directory was not found".to_owned()))?;
    if !canonical.starts_with(root) || !canonical.is_dir() {
        return Err(RuntimeError::Denied(
            "The process working directory must stay inside the workspace".to_owned(),
        ));
    }
    Ok(canonical)
}

fn lock_error<T>(_: T) -> RuntimeError {
    RuntimeError::Unavailable
}

#[cfg(test)]
mod compatibility_schema_tests {
    use super::*;

    #[test]
    fn process_logs_accepts_both_native_and_legacy_line_limit_names() {
        let schema = tools()
            .into_iter()
            .find(|tool| tool.name == "process_logs")
            .expect("process_logs contract");
        let properties = &schema.input_schema["properties"];
        assert!(properties.get("maxLines").is_some());
        assert!(properties.get("tailLines").is_some());
        assert!(
            serde_json::from_value::<ProcessLogs>(json!({"processId":"p-1","tailLines":20}))
                .is_ok()
        );
        assert!(
            serde_json::from_value::<ProcessLogs>(json!({"processId":"p-1","maxLines":20})).is_ok()
        );
        assert_eq!(log_line_limit(Some(10), None).expect("native limit"), 10);
        assert_eq!(log_line_limit(None, Some(20)).expect("legacy limit"), 20);
        assert_eq!(log_line_limit(None, None).expect("default limit"), 100);
        assert!(log_line_limit(Some(10), Some(20)).is_err());
        assert!(
            serde_json::from_value::<ProcessId>(json!({"processId":"p-1","tailLines":20})).is_err()
        );
    }
}
