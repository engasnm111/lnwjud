use std::{
    path::{Component, Path},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListToolsResult, PaginatedRequestParams, ProtocolVersion, ServerCapabilities, ServerConfig,
        Tool,
    },
    service::RequestContext,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::{
    Result, RuntimeError, audit,
    engineering::{self, InspectDiff, PrepareTask, StartTask, TaskStatus, prepare_task},
    file_checkpoints::{self, ListCheckpoints, RestoreCheckpoint},
    file_edit::{self, EditFile, WriteFile},
    files::WorkspaceFiles,
    git::{self, GitDiffArgs, GitLogArgs},
    goals::{
        CancelContinuation, CheckpointGoal, ClaimContinuation, FinishGoal, FinishStatus, GetGoal,
        GetScheduledContinuation, ListGoals, PrepareContinuation, ReviseIntent, RunGoal,
        ScheduleReceipt, UpdateAcceptance,
    },
    optional_tools, profile_ipc,
    shell::{self, ShellRequest},
    store::{Store, Workspace},
};

mod availability;
mod dev;
pub(crate) use dev::Processes as ManagedMcpProcesses;
mod discovery;
mod git_tools;
mod logs;
mod policy;
mod workspace_files;
mod writer;

const MAX_ACTIVE_CALLS: u32 = 8;

struct CallAdmission {
    slots: Arc<Semaphore>,
    paused: AtomicBool,
}

impl CallAdmission {
    fn new() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(MAX_ACTIVE_CALLS as usize)),
            paused: AtomicBool::new(false),
        }
    }

    fn enter(&self) -> Result<OwnedSemaphorePermit> {
        if self.paused.load(Ordering::Acquire) {
            return Err(RuntimeError::Conflict(
                "MCP is paused while it drains active requests".to_owned(),
            ));
        }
        let slot = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| RuntimeError::Limit("The runtime is busy".to_owned()))?;
        if self.paused.load(Ordering::Acquire) {
            return Err(RuntimeError::Conflict(
                "MCP is paused while it drains active requests".to_owned(),
            ));
        }
        Ok(slot)
    }

    async fn drain(self: &Arc<Self>, deadline: Duration) -> Result<DrainedCalls> {
        self.paused
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| RuntimeError::Conflict("MCP is already draining".to_owned()))?;
        let resume = ResumeCalls(self.clone());
        let slots = tokio::time::timeout(
            deadline,
            self.slots.clone().acquire_many_owned(MAX_ACTIVE_CALLS),
        )
        .await
        .map_err(|_| {
            RuntimeError::Conflict(
                "Active MCP requests did not finish before the drain timeout".to_owned(),
            )
        })?
        .map_err(|_| RuntimeError::Unavailable)?;
        Ok(DrainedCalls {
            _slots: slots,
            _resume: resume,
        })
    }
}

struct ResumeCalls(Arc<CallAdmission>);

impl Drop for ResumeCalls {
    fn drop(&mut self) {
        self.0.paused.store(false, Ordering::Release);
    }
}

pub struct DrainedCalls {
    _slots: OwnedSemaphorePermit,
    _resume: ResumeCalls,
}

#[derive(Clone)]
pub struct McpHost {
    files: Arc<WorkspaceFiles>,
    store: Arc<Store>,
    actor: &'static str,
    active_calls: Arc<CallAdmission>,
    _profile_owner: Option<Arc<std::fs::File>>,
    scope: WorkspaceScope,
    session_id: Arc<str>,
    stateless_scope: Option<Arc<str>>,
    processes: Arc<dev::Processes>,
}

#[derive(Clone, Copy)]
enum WorkspaceScope {
    Fixed,
    FixedActiveProject,
    ActiveProjects,
}

impl McpHost {
    pub fn new(files: WorkspaceFiles, store: impl Into<Arc<Store>>, actor: &'static str) -> Self {
        let store = store.into();
        let processes = store.mcp_processes.clone();
        Self {
            files: Arc::new(files),
            store,
            actor,
            active_calls: Arc::new(CallAdmission::new()),
            _profile_owner: None,
            scope: WorkspaceScope::Fixed,
            session_id: uuid::Uuid::new_v4().to_string().into(),
            stateless_scope: None,
            processes,
        }
    }

    pub(crate) fn with_profile_owner(mut self, owner: Arc<std::fs::File>) -> Self {
        self._profile_owner = Some(owner);
        self
    }

    pub(crate) fn with_active_project_only(mut self) -> Self {
        self.scope = WorkspaceScope::FixedActiveProject;
        self
    }

    pub(crate) fn with_active_projects(mut self) -> Self {
        self.scope = WorkspaceScope::ActiveProjects;
        self
    }

    pub(crate) fn with_new_session(mut self) -> Self {
        self.session_id = uuid::Uuid::new_v4().to_string().into();
        self
    }

    pub(crate) fn with_stateless_scope(mut self) -> Self {
        self.stateless_scope = Some(uuid::Uuid::new_v4().to_string().into());
        self
    }

    fn check_active_project(&self) -> Result<()> {
        match self.scope {
            WorkspaceScope::Fixed => {}
            WorkspaceScope::FixedActiveProject => {
                profile_ipc::active_workspace(
                    &self.store,
                    Some(&self.files.workspace().real_root_path),
                )?;
            }
            WorkspaceScope::ActiveProjects => {
                profile_ipc::active_workspace(&self.store, None)?;
            }
        }
        self.check_stdio_scope()
    }

    fn check_stdio_scope(&self) -> Result<()> {
        if self.actor == profile_ipc::STDIO_ACTOR {
            profile_ipc::require_stdio_workspace_allowed(
                &self.store,
                &self.files.workspace().real_root_path,
            )?;
        }
        Ok(())
    }

    fn scoped_for_call(&self, name: &str, arguments: &Map<String, Value>) -> Result<Self> {
        if !matches!(self.scope, WorkspaceScope::ActiveProjects) {
            self.check_active_project()?;
            return Ok(self.clone());
        }
        let active = profile_ipc::active_workspaces(&self.store)?;
        let cursor_project = if matches!(
            name,
            "read_file_page_continue"
                | "workspace_context_continue"
                | "workspace_full_scan_continue"
        ) {
            arguments
                .get("continuationToken")
                .and_then(Value::as_str)
                .map(|token| {
                    workspace_files::continuation_workspace(&self.store, self.session_id(), token)
                })
                .transpose()?
        } else {
            None
        };
        let project = select_project(&active, arguments, cursor_project.as_deref())?;
        let mut host = self.clone();
        if project != self.files.workspace() {
            host.files = Arc::new(WorkspaceFiles::open(project.clone())?);
        }
        host.check_stdio_scope()?;
        Ok(host)
    }

    fn verify_idle_workspace(&self) -> Result<()> {
        let workspace = &self.files.workspace().id;
        if self
            .store
            .desktop_processes
            .blocks_workspace_mutation(workspace)
            || self
                .store
                .mcp_processes
                .has_active_in_workspace(workspace)?
            || self.store.legacy_writer_is_active(workspace)?
            || crate::jobs::active_in_workspace(&*self.store.connection()?, workspace)?
        {
            return Err(RuntimeError::Conflict(
                "Workspace has an active managed writer or engineering job".to_owned(),
            ));
        }
        Ok(())
    }

    fn verify_development_mutation(&self) -> Result<()> {
        crate::migration::verify_migrated_writes_settled(
            &*self.store.connection()?,
            &self.files.workspace().id,
        )?;
        if self
            .store
            .desktop_processes
            .blocks_workspace_mutation(&self.files.workspace().id)
        {
            return Err(RuntimeError::Conflict(
                "A Desktop managed process is still active in this workspace".to_owned(),
            ));
        }
        if self
            .store
            .legacy_writer_is_active(&self.files.workspace().id)?
        {
            return Err(RuntimeError::Conflict(
                "A writer from the previous profile still owns this workspace".to_owned(),
            ));
        }
        Ok(())
    }

    pub(crate) fn session_id(&self) -> &str {
        &self.session_id
    }

    pub async fn drain_calls(&self, deadline: Duration) -> Result<DrainedCalls> {
        self.active_calls.drain(deadline).await
    }

    pub(crate) async fn invoke(
        &self,
        name: String,
        mut arguments: Map<String, Value>,
    ) -> CallToolResult {
        if *self.store.update_shutdown.borrow() {
            return tool_error(RuntimeError::Conflict(
                "lnwjud is shutting down for an update".to_owned(),
            ));
        }
        let permit = match self.active_calls.enter() {
            Ok(permit) => permit,
            Err(error) => return tool_error(error),
        };
        let handoff = match self.store.mcp_handoff.clone().try_read_owned() {
            Ok(guard) => guard,
            Err(_) => {
                return tool_error(RuntimeError::Conflict(
                    "An exclusive Desktop operation is in progress".to_owned(),
                ));
            }
        };
        if *self.store.update_shutdown.borrow() {
            return tool_error(RuntimeError::Conflict(
                "lnwjud is shutting down for an update".to_owned(),
            ));
        }
        let host = self.clone();
        let call_id = uuid::Uuid::new_v4().to_string();
        let goal_id = arguments
            .get("goalId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Some(provider) = optional_tools::provider(&name).filter(|provider| {
            *provider != optional_tools::Provider::Office || name == "office_list_worksheets"
        }) {
            let _permit = permit;
            let _handoff = handoff;
            let scoped = tokio::task::spawn_blocking(move || {
                let (scoped, _) = host.admit(&name, &arguments)?;
                Ok((scoped, name, arguments))
            })
            .await
            .unwrap_or(Err(RuntimeError::Unavailable));
            let (scoped, name, arguments) = match scoped {
                Ok(request) => request,
                Err(error) => return tool_error(error),
            };
            let workspace = scoped.files.workspace().id.clone();
            let activity =
                scoped
                    .store
                    .activity
                    .begin(&workspace, &name, &call_id, scoped.session_id());
            let observation = audit::begin(
                &scoped.store,
                &workspace,
                &name,
                &call_id,
                goal_id.as_deref(),
                &arguments,
                scoped.session_id(),
                scoped.actor,
            )
            .ok();
            let result = optional_tools::invoke(
                &scoped.store,
                &scoped.files,
                scoped.actor,
                provider,
                &name,
                arguments,
            )
            .await;
            activity.finish(result.as_ref().err().map_or("SUCCESS", RuntimeError::code));
            if let Some(observation) = observation {
                let _ = audit::finish(
                    &scoped.store,
                    &observation,
                    &workspace,
                    &name,
                    &call_id,
                    goal_id.as_deref(),
                    &result,
                );
            }
            return match result {
                Ok(value) => tool_success(value, false),
                Err(error) => tool_error(error),
            };
        }
        let image_read = name == "read_file";
        let result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _handoff = handoff;
            let (scoped, policy) = host.admit(&name, &arguments)?;
            let workspace = scoped.files.workspace().id.clone();
            let proof = writer::file_proof(&name, &mut arguments)?;
            let _mutation = if policy::starts_workspace_mutation(&name, &arguments) {
                // Refresh locally completed managed processes before attempting
                // the cross-process lock, which those processes may still own.
                scoped.verify_idle_workspace()?;
                let guard = match proof.as_ref() {
                    Some(proof) => crate::writer_lease::enter_file_mutation(
                        &scoped.store,
                        &workspace,
                        scoped.actor,
                        scoped.session_id(),
                        proof,
                    )?,
                    None => scoped.store.enter_unleased_mutation(&workspace)?,
                };
                scoped.verify_idle_workspace()?;
                Some(guard)
            } else {
                None
            };
            let activity =
                scoped
                    .store
                    .activity
                    .begin(&workspace, &name, &call_id, scoped.session_id());
            let observation = audit::begin(
                &scoped.store,
                &workspace,
                &name,
                &call_id,
                goal_id.as_deref(),
                &arguments,
                scoped.session_id(),
                scoped.actor,
            )
            .ok();
            let result = scoped.call(&name, arguments, &policy);
            activity.finish(result.as_ref().err().map_or("SUCCESS", RuntimeError::code));
            if let Some(observation) = observation {
                let _ = audit::finish(
                    &scoped.store,
                    &observation,
                    &workspace,
                    &name,
                    &call_id,
                    goal_id.as_deref(),
                    &result,
                );
            }
            result
        })
        .await
        .unwrap_or(Err(RuntimeError::Unavailable));
        match result {
            Ok(value) => tool_success(value, image_read),
            Err(error) => tool_error(error),
        }
    }

    fn admit(&self, name: &str, arguments: &Map<String, Value>) -> Result<(Self, policy::Policy)> {
        let host = self.scoped_for_call(name, arguments)?;
        let database = host.store.connection()?;
        let policy = policy::Policy::read(&database, host.actor)?;
        policy.admit(name, arguments)?;
        availability::require_available(&database, name)?;
        drop(database);
        Ok((host, policy))
    }

    pub(crate) fn visible_tools(&self) -> Vec<Tool> {
        tools_for_profile(&self.store)
    }

    fn call(
        &self,
        name: &str,
        arguments: Map<String, Value>,
        policy: &policy::Policy,
    ) -> Result<Value> {
        let workspace = &self.files.workspace().id;
        if name == "workspace_list" && matches!(self.scope, WorkspaceScope::ActiveProjects) {
            let _: Empty = decode(arguments)?;
            let active = profile_ipc::active_workspaces(&self.store)?;
            let projects = active
                .iter()
                .map(workspace_files::workspace_info)
                .collect::<Result<Vec<_>>>()?;
            return Ok(Value::Array(projects));
        }
        if let Some(result) = workspace_files::invoke(
            name,
            &arguments,
            &self.files,
            &self.store,
            self.session_id(),
        ) {
            return result;
        }
        if discovery::handles(name) {
            return discovery::invoke(name, arguments, &self.visible_tools());
        }
        if git_tools::handles(name) {
            return git_tools::invoke(self, name, arguments);
        }
        if dev::handles(name) {
            return dev::invoke(self, name, arguments);
        }
        if logs::handles(name) {
            return logs::invoke(self, name, arguments);
        }
        match name {
            "workspace_writer_lease_acquire"
            | "workspace_writer_lease_status"
            | "workspace_writer_lease_renew"
            | "workspace_writer_lease_release" => writer::invoke(self, name, arguments),
            "permission_profile" => {
                let _: Empty = decode(arguments)?;
                Ok(policy.summary())
            }
            "permission_check" => self.permission_preview(decode(arguments)?, policy),
            "git_status" => {
                let request: WorkspaceInfoArgs = decode(arguments)?;
                self.check_workspace(Some(&request.workspace_id))?;
                output(git::status(&self.files)?)
            }
            "git_diff" => {
                let request: GitDiffArgs = decode(arguments)?;
                self.check_workspace(Some(&request.workspace_id))?;
                output(git::diff(&self.files, request)?)
            }
            "git_log" => {
                let request: GitLogArgs = decode(arguments)?;
                self.check_workspace(Some(&request.workspace_id))?;
                output(git::log(&self.files, request)?)
            }
            "shell" => {
                let request: ShellRequest = decode(arguments)?;
                self.check_workspace(request.workspace_id.as_deref())?;
                self.verify_development_mutation()?;
                output(shell::invoke(&self.files, request)?)
            }
            "write_file" => {
                let request: WriteFile = decode(arguments)?;
                self.check_workspace(request.workspace_id.as_deref())?;
                output(file_edit::write(
                    &self.store,
                    &self.files,
                    self.actor,
                    request,
                )?)
            }
            "edit_file" => {
                let request: EditFile = decode(arguments)?;
                self.check_workspace(request.workspace_id.as_deref())?;
                output(file_edit::edit(
                    &self.store,
                    &self.files,
                    self.actor,
                    request,
                )?)
            }
            "list_checkpoints" => {
                let request: ListCheckpoints = decode(arguments)?;
                self.check_workspace(request.workspace_id.as_deref())?;
                output(file_checkpoints::list(
                    &self.store,
                    &self.files.workspace().id,
                    request.limit,
                )?)
            }
            "restore_checkpoint" => {
                let request: RestoreCheckpoint = decode(arguments)?;
                self.check_workspace(request.workspace_id.as_deref())?;
                output(file_edit::restore(
                    &self.store,
                    &self.files,
                    self.actor,
                    request,
                )?)
            }
            "engineering_prepare_task" => {
                let request: PrepareTask = decode(arguments)?;
                self.check_workspace(Some(&request.workspace_id))?;
                prepare_task(&self.store, &self.files, request)
            }
            "engineering_start_task" => {
                let request: StartTask = decode(arguments)?;
                self.check_workspace(Some(&request.workspace_id))?;
                engineering::start_task(&self.store, &self.files, self.actor, request)
            }
            "engineering_get_status" => {
                let request: TaskStatus = decode(arguments)?;
                engineering::task_status(&self.store, &self.files, self.actor, request)
            }
            "engineering_inspect_diff" => {
                engineering::inspect_diff(&self.store, &self.files, self.actor, decode(arguments)?)
            }
            "run_goal" => {
                let request: RunGoal = decode(arguments)?;
                self.check_workspace(request.workspace_id.as_deref())?;
                self.store.run_goal(workspace, self.actor, request)
            }
            "get_goal" => {
                let request: GetGoal = decode(arguments)?;
                self.check_workspace(request.workspace_id.as_deref())?;
                self.store.get_goal(workspace, self.actor, request)
            }
            "list_goals" => {
                let request: ListGoals = decode(arguments)?;
                self.check_workspace(request.workspace_id.as_deref())?;
                self.store.list_goals(workspace, self.actor, request)
            }
            "get_scheduled_continuation" => {
                self.store
                    .get_scheduled_continuation(workspace, self.actor, decode(arguments)?)
            }
            "cancel_scheduled_continuation" => {
                self.store
                    .cancel_scheduled_continuation(workspace, self.actor, decode(arguments)?)
            }
            "prepare_scheduled_continuation" => {
                self.store
                    .prepare_scheduled_continuation(workspace, self.actor, decode(arguments)?)
            }
            "claim_scheduled_continuation" => {
                self.store
                    .claim_scheduled_continuation(workspace, self.actor, decode(arguments)?)
            }
            "record_scheduled_continuation_receipt" => {
                self.store
                    .record_schedule_receipt(workspace, self.actor, decode(arguments)?)
            }
            "checkpoint_goal" => {
                self.store
                    .checkpoint_goal(workspace, self.actor, decode(arguments)?)
            }
            "update_goal_acceptance" => {
                self.store
                    .update_goal_acceptance(workspace, self.actor, decode(arguments)?)
            }
            "revise_goal_intent" => {
                self.store
                    .revise_goal_intent(workspace, self.actor, decode(arguments)?)
            }
            "finish_goal" => {
                let request: FinishGoal = decode(arguments)?;
                let _mutation = if matches!(request.status, FinishStatus::Completed) {
                    self.verify_idle_workspace()?;
                    Some(self.store.enter_unleased_mutation(workspace)?)
                } else {
                    None
                };
                if matches!(request.status, FinishStatus::Completed) {
                    self.verify_idle_workspace()?;
                    engineering::verify_completion(
                        &self.store,
                        &self.files,
                        self.actor,
                        &request.goal_id,
                    )?;
                }
                self.store.finish_goal(workspace, self.actor, request)
            }
            _ => Err(RuntimeError::NotFound("Tool is not available".to_owned())),
        }
    }

    fn permission_preview(
        &self,
        request: PermissionCheck,
        policy: &policy::Policy,
    ) -> Result<Value> {
        let (Some(name), Some(input)) = (request.tool, request.input) else {
            return Ok(json!({
                "action": request.action.or(request.permission),
                "decision": "unknown", "advisory": true, "sideEffectsStarted": false,
                "reason": "An action class does not identify an exact tool invocation. Supply tool and input to observe host admission."
            }));
        };
        let known = self
            .visible_tools()
            .iter()
            .any(|tool| tool.name == name.as_str())
            || name == "read_many_files";
        if let Err(error) = self.scoped_for_call(&name, &input) {
            let mut preview = policy.preview(&name, &input, known);
            preview["decision"] = json!("deny");
            preview["reason"] = json!(error.to_string());
            return Ok(preview);
        }
        Ok(policy.preview(&name, &input, known))
    }

    fn check_workspace(&self, requested: Option<&str>) -> Result<()> {
        if requested.is_some_and(|id| id != self.files.workspace().id) {
            return Err(RuntimeError::Denied(
                "That workspace is outside this connection's scope".to_owned(),
            ));
        }
        Ok(())
    }
}

impl ServerHandler for McpHost {
    fn get_info(&self) -> ServerConfig {
        server_info()
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, ErrorData> {
        self.check_active_project()
            .map_err(|error| ErrorData::invalid_request(error.to_string(), None))?;
        Ok(ListToolsResult {
            tools: self.visible_tools(),
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, ErrorData> {
        let name = request.name.into_owned();
        let arguments = request.arguments.unwrap_or_default();
        if context.protocol_version() == Some(ProtocolVersion::V_2026_07_28)
            && let Some(scope) = &self.stateless_scope
        {
            // This transport revision uses one-request services. The listener's authenticated
            // scope plus the single-use opaque token carries authority across requests.
            let mut scoped = self.clone();
            scoped.session_id = scope.clone();
            return Ok(scoped.invoke(name, arguments).await.into());
        }
        Ok(self.invoke(name, arguments).await.into())
    }
}

fn select_project<'a>(
    active_projects: &'a [Workspace],
    arguments: &Map<String, Value>,
    cursor_workspace: Option<&str>,
) -> Result<&'a Workspace> {
    let requested = arguments
        .get("workspaceId")
        .map(|value| {
            value
                .as_str()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| RuntimeError::Input("Choose a valid workspaceId".to_owned()))
        })
        .transpose()?;
    if matches!((requested, cursor_workspace), (Some(requested), Some(cursor)) if requested != cursor)
    {
        return Err(outside_projects());
    }
    let explicit = requested
        .or(cursor_workspace)
        .map(|id| {
            active_projects
                .iter()
                .find(|project| project.id == id)
                .ok_or_else(|| {
                    RuntimeError::Denied(
                        "The requested workspace is not an Active Project".to_owned(),
                    )
                })
        })
        .transpose()?;
    let mut matched = explicit;
    for target in scope_targets(arguments) {
        if target.components().any(|part| part == Component::ParentDir) {
            return Err(outside_projects());
        }
        let project = active_projects
            .iter()
            .filter_map(|project| {
                [&project.root_path, &project.real_root_path]
                    .into_iter()
                    .filter(|root| target.starts_with(root))
                    .map(|root| root.components().count())
                    .max()
                    .map(|length| (project, length))
            })
            .max_by_key(|(_, length)| *length)
            .map(|(project, _)| project)
            .ok_or_else(outside_projects)?;
        if matched.is_some_and(|previous| previous.id != project.id) {
            return Err(RuntimeError::Denied(
                "This call targets more than one Active Project".to_owned(),
            ));
        }
        matched = Some(project);
    }
    matched
        .or_else(|| active_projects.first())
        .ok_or_else(outside_projects)
}

fn scope_targets(arguments: &Map<String, Value>) -> impl Iterator<Item = &Path> {
    let direct = [
        "path",
        "cwd",
        "sourcePath",
        "destinationPath",
        "repositoryPath",
    ]
    .into_iter()
    .filter_map(|field| arguments.get(field).and_then(Value::as_str));
    let arrays = ["paths", "files"].into_iter().flat_map(|field| {
        arguments
            .get(field)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|value| {
                value
                    .as_str()
                    .or_else(|| value.get("path").and_then(Value::as_str))
            })
    });
    direct
        .chain(arrays)
        .map(Path::new)
        .filter(|path| path.is_absolute())
}

fn outside_projects() -> RuntimeError {
    RuntimeError::WorkspaceRead {
        code: "PATH_OUTSIDE_WORKSPACE",
        message: "The target is outside the Active Projects",
    }
}

fn tool_success(mut value: Value, image_read: bool) -> CallToolResult {
    if image_read
        && let Value::Object(metadata) = &mut value
        && metadata.get("encoding").and_then(Value::as_str) == Some("base64")
        && let Some(mime) = metadata.get("mimeType").and_then(Value::as_str)
        && matches!(
            mime,
            "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/bmp"
        )
        && metadata.get("content").is_some_and(Value::is_string)
    {
        let mime = mime.to_owned();
        if let Some(Value::String(data)) = metadata.remove("content") {
            let mut result = CallToolResult::structured(value);
            result.content.insert(0, ContentBlock::image(data, mime));
            return result;
        }
    }
    if value.is_object() {
        return CallToolResult::structured(value);
    }
    let mut result = CallToolResult::success(vec![ContentBlock::text(value.to_string())]);
    result.structured_content = Some(json!({ "value": value }));
    result
}

pub(crate) fn server_info() -> ServerConfig {
    ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
        .with_server_info(Implementation::new("lnwjud", env!("CARGO_PKG_VERSION")))
        .with_instructions("Native lnwjud MCP host scoped to a registered workspace.")
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct PermissionCheck {
    #[schemars(length(max = 128))]
    tool: Option<String>,
    input: Option<Map<String, Value>>,
    action: Option<String>,
    permission: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WorkspaceInfoArgs {
    workspace_id: String,
}

fn decode<T: DeserializeOwned>(args: Map<String, Value>) -> Result<T> {
    serde_json::from_value(Value::Object(args))
        .map_err(|error| RuntimeError::Input(error.to_string()))
}

fn output<T: Serialize>(data: T) -> Result<Value> {
    serde_json::to_value(data).map_err(|_| RuntimeError::Unavailable)
}

pub(crate) fn tool_error(error: RuntimeError) -> CallToolResult {
    if let RuntimeError::ApprovalRequired(approval) = &error {
        return CallToolResult::structured_error(json!({ "error": {
            "code": error.code(), "message": error.to_string(), "approvalId": approval,
        }}));
    }
    let code = error.code();
    #[cfg(debug_assertions)]
    if let RuntimeError::Database(detail) = &error {
        eprintln!("lnwjud local database diagnosis: {detail}");
    }
    let message = if code == "INTERNAL_ERROR" {
        "The runtime could not complete the request".to_owned()
    } else {
        error.to_string()
    };
    CallToolResult::structured_error(json!({ "error": { "code": code, "message": message } }))
}

pub(crate) fn catalog() -> &'static Vec<Tool> {
    static TOOLS: OnceLock<Vec<Tool>> = OnceLock::new();
    TOOLS.get_or_init(|| {
        let mut tools = vec![
            schema_tool::<Empty>("permission_profile", "Read the active permission profile for this connection."),
            schema_tool::<PermissionCheck>("permission_check", "Observe permission for an exact tool call without starting it."),
            schema_tool::<WorkspaceInfoArgs>(
                "git_status",
                "Inspect Git changes in the authorized workspace.",
            ),
            schema_tool::<GitDiffArgs>(
                "git_diff",
                "Read a bounded staged or unstaged patch in the authorized workspace.",
            ),
            schema_tool::<GitLogArgs>(
                "git_log",
                "Read bounded Git commit history in the authorized workspace.",
            ),
            schema_tool::<ShellRequest>(
                "shell",
                "Run a bounded shell command inside the authorized workspace and return its exit status and output.",
            ),
            schema_tool::<WriteFile>(
                "write_file",
                "Write UTF-8 text in the authorized workspace and report its SHA-256.",
            ),
            schema_tool::<EditFile>(
                "edit_file",
                "Replace exact UTF-8 text only when the requested occurrence count and the original file contents still match.",
            ),
            schema_tool::<ListCheckpoints>(
                "list_checkpoints",
                "Find native file recovery points in this workspace without returning previous file contents.",
            ),
            schema_tool::<RestoreCheckpoint>(
                "restore_checkpoint",
                "Restore an authenticated recovery point if the current file still matches the recorded replacement.",
            ),
            schema_tool::<PrepareTask>(
                "engineering_prepare_task",
                "Prepare a scoped Engineering Harness task and its validation plan.",
            ),
            schema_tool::<StartTask>(
                "engineering_start_task",
                "Start or resume a prepared Engineering task and read its durable Goal.",
            ),
            schema_tool::<TaskStatus>(
                "engineering_get_status",
                "Read an Engineering task's persisted gates, steps and readiness.",
            ),
            schema_tool::<InspectDiff>("engineering_inspect_diff", "Record host-verified Git and source evidence against the current Engineering Goal revision."),
            schema_tool::<RunGoal>(
                "run_goal",
                "Create or reopen a durable Goal by its stable workspace key.",
            ),
            schema_tool::<GetGoal>(
                "get_goal",
                "Read an owned durable Goal and its latest checkpoint.",
            ),
            schema_tool::<ListGoals>(
                "list_goals",
                "List owned durable Goals in the authorized workspace.",
            ),
            schema_tool::<GetScheduledContinuation>(
                "get_scheduled_continuation",
                "Read the recorded state of a scheduled continuation owned by this client.",
            ),
            schema_tool::<CancelContinuation>(
                "cancel_scheduled_continuation",
                "Request cleanup of the exact registered Native ChatGPT task. The goal stays active and the host must verify that task is non-runnable.",
            ),
            schema_tool::<ClaimContinuation>(
                "claim_scheduled_continuation",
                "Observe an existing confirmed hourly Native ChatGPT wake for the exact Goal. Preserve the native task and its cadence.",
            ),
            schema_tool::<PrepareContinuation>(
                "prepare_scheduled_continuation",
                "Checkpoint a Goal and reserve or reuse its hourly Native ChatGPT task. Enable scheduled continuation on the Goal before requesting a new task. The current chat host creates the task and reports the exact receipt.",
            ),
            schema_tool::<ScheduleReceipt>(
                "record_scheduled_continuation_receipt",
                "Record the native task's creation or cleanup outcome. Creation requires the exact task ID and reserved due time. Cleanup can use host evidence or separately confirmed manual deletion.",
            ),
            schema_tool::<CheckpointGoal>(
                "checkpoint_goal",
                "Record a checkpoint for the authenticated owner using the current Goal revision.",
            ),
            schema_tool::<UpdateAcceptance>(
                "update_goal_acceptance",
                "Update acceptance criteria using the current Goal revision.",
            ),
            schema_tool::<ReviseIntent>(
                "revise_goal_intent",
                "Record accepted user steering and mark the affected Engineering gates stale using the current Goal revision.",
            ),
            schema_tool::<FinishGoal>(
                "finish_goal",
                "Close the durable Goal using the current revision and verified completion evidence.",
            ),
        ];
        tools.extend(workspace_files::tools());
        tools.extend(discovery::tools());
        tools.extend(git_tools::tools());
        tools.extend(dev::tools());
        tools.extend(logs::tools());
        tools.extend(optional_tools::tools());
        tools.extend(workspace_files::office_tools());
        tools.extend(writer::tools());
        for tool in &mut tools {
            writer::advertise_file_proof(tool);
        }
        tools
    })
}

pub(crate) fn tools_for_profile(store: &Store) -> Vec<Tool> {
    let Ok(database) = store.connection() else {
        return Vec::new();
    };
    availability::tools(&database).unwrap_or_default()
}

pub(crate) fn tool_allowed(store: &Store, name: &str) -> Result<()> {
    let database = store.connection()?;
    availability::require_available(&database, name)
}

pub(crate) fn desktop_tool_catalog(store: &Store) -> Result<Value> {
    availability::desktop_catalog(store)
}

pub(crate) fn set_tool_availability(
    store: &Store,
    name: &str,
    enabled: Option<bool>,
) -> Result<Value> {
    availability::set_preference(store, name, enabled)
}

fn tool(name: &'static str, description: &'static str, schema: Value) -> Tool {
    Tool::new(
        name,
        description,
        Arc::new(
            schema
                .as_object()
                .expect("tool schema is an object")
                .clone(),
        ),
    )
}

pub(crate) fn schema_tool<T: schemars::JsonSchema>(
    name: &'static str,
    description: &'static str,
) -> Tool {
    tool(name, description, schemars::schema_for!(T).to_value())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::write_setting;

    #[tokio::test]
    async fn desktop_routes_absolute_paths_and_continuations_to_the_approved_project() -> Result<()>
    {
        let profile = tempfile::tempdir()?;
        let primary = tempfile::tempdir()?;
        let secondary = tempfile::tempdir()?;
        let store = Arc::new(Store::open(profile.path())?);
        let first = store.register_workspace(primary.path())?;
        let second = store.register_workspace(secondary.path())?;
        let route = {
            let database = store.connection()?;
            let active = json!([first.id, second.id]);
            write_setting(
                &database,
                crate::host::ACTIVE_WORKSPACES,
                &active.to_string(),
            )?;
            write_setting(&database, crate::host::SELECTED_WORKSPACE, &first.id)?;
            McpHost::new(
                WorkspaceFiles::open(first.clone())?,
                store.clone(),
                "desktop-mcp-http",
            )
            .with_active_projects()
        };
        std::fs::write(primary.path().join("notes.txt"), "first project")?;
        let second_path = second.real_root_path.join("notes.txt");
        std::fs::write(&second_path, "second project\nnext line\n")?;
        let call = |name: &str, arguments: Value| {
            route.invoke(name.to_owned(), arguments.as_object().unwrap().clone())
        };
        let projects = call("workspace_list", json!({})).await;
        assert_eq!(
            projects.structured_content.unwrap()["value"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let first_file = call("read_file", json!({"path": "notes.txt"})).await;
        assert_eq!(
            first_file.structured_content.unwrap()["content"],
            "first project"
        );
        let second_file = call("read_file", json!({"path": second_path})).await;
        assert_eq!(
            second_file.structured_content.unwrap()["content"],
            "second project\nnext line\n"
        );
        let mismatch = call(
            "read_file",
            json!({"path": second_path, "workspaceId": first.id}),
        )
        .await;
        assert!(mismatch.is_error.unwrap_or_default());
        let batch = call(
            "read_files",
            json!({"files":[{"path": primary.path().join("notes.txt")},{"path": second_path}]}),
        )
        .await;
        assert!(batch.is_error.unwrap_or_default());

        let page = call(
            "read_file_page",
            json!({"path": second_path, "pageSize": 1}),
        )
        .await
        .structured_content
        .unwrap();
        let token = page["continuationToken"].as_str().unwrap();
        let unrelated = route
            .clone()
            .with_new_session()
            .invoke(
                "read_file_page_continue".to_owned(),
                json!({"continuationToken": token})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .await;
        assert!(unrelated.is_error.unwrap_or_default());
        let next = call(
            "read_file_page_continue",
            json!({"continuationToken": token}),
        )
        .await;
        assert_eq!(next.structured_content.unwrap()["content"], "next line\n");
        Ok(())
    }

    #[tokio::test]
    async fn development_mutations_need_no_worker_lease_and_process_handles_are_connection_scoped()
    -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let store = Arc::new(Store::open(profile.path())?);
        let workspace = store.register_workspace(project.path())?;
        let host = McpHost::new(
            WorkspaceFiles::open(workspace.clone())?,
            store.clone(),
            "desktop-mcp-http",
        );
        {
            let database = store.connection()?;
            write_setting(&database, "permission_profile", "full")?;
            write_setting(&database, "desktop_full_bypass_all", "true")?;
        }
        let call = |name: &str, arguments: Value| {
            host.invoke(name.to_owned(), arguments.as_object().unwrap().clone())
        };
        let executable = std::env::current_exe()?;
        let started = call(
            "process_start",
            json!({"executable": executable, "args":["--list"]}),
        )
        .await;
        assert!(!started.is_error.unwrap_or_default(), "{started:?}");
        let process_id = started.structured_content.unwrap()["processId"]
            .as_str()
            .unwrap()
            .to_owned();
        let other = host.clone().with_new_session();
        let response = other
            .invoke(
                "process_status".to_owned(),
                json!({"processId":process_id}).as_object().unwrap().clone(),
            )
            .await;
        assert_eq!(response.structured_content.unwrap()["state"], "missing");
        let response = other
            .invoke(
                "process_stop".to_owned(),
                json!({"processId":process_id}).as_object().unwrap().clone(),
            )
            .await;
        assert_eq!(response.structured_content.unwrap()["stopped"], false);
        let response = call("process_stop", json!({"processId":process_id})).await;
        assert_eq!(response.structured_content.unwrap()["stopped"], true);

        let goal = store.run_goal(
            &workspace.id,
            "desktop-mcp-http",
            serde_json::from_value(
                json!({"goalKey":"dev-fence","objective":"Verify development ownership"}),
            )
            .unwrap(),
        )?;
        {
            let database = store.connection()?;
            database.execute_batch("CREATE TABLE goal_scheduled_continuations (goal_id TEXT NOT NULL, status TEXT NOT NULL);")?;
            database.execute(
                "INSERT INTO goal_scheduled_continuations VALUES (?1, 'scheduled')",
                [goal["goalId"].as_str().unwrap()],
            )?;
        }
        let allowed = call("shell", json!({"command":"echo verified > marker.txt"})).await;
        assert!(!allowed.is_error.unwrap_or_default(), "{allowed:?}");
        assert_eq!(allowed.structured_content.unwrap()["exitCode"], 0);
        assert!(std::fs::read_to_string(project.path().join("marker.txt"))?.contains("verified"));
        Ok(())
    }

    #[tokio::test]
    async fn workspace_mutation_gate_blocks_other_sessions_and_managed_processes() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let independent = tempfile::tempdir()?;
        let store = Arc::new(Store::open(profile.path())?);
        let workspace = store.register_workspace(project.path())?;
        let other = store.register_workspace(independent.path())?;
        {
            let db = store.connection()?;
            write_setting(&db, "permission_profile", "full")?;
            write_setting(&db, "desktop_full_bypass_all", "true")?;
        }
        let host = McpHost::new(
            WorkspaceFiles::open(workspace.clone())?,
            store.clone(),
            "desktop-mcp-http",
        );
        let second = host.clone().with_new_session();
        let independent_host = McpHost::new(
            WorkspaceFiles::open(other)?,
            store.clone(),
            "desktop-mcp-http",
        );
        let independent_store = Store::open(profile.path())?;
        let guard = store.mutation_gate.enter(&workspace.id)?;
        assert!(
            independent_store
                .mutation_gate
                .try_enter(&workspace.id)?
                .is_none()
        );
        let args = json!({"path":"marker.txt","content":"marker"});
        let blocked = second
            .invoke("write_file".to_owned(), args.as_object().unwrap().clone())
            .await;
        assert_eq!(
            blocked.structured_content.unwrap()["error"]["code"],
            "CONFLICT"
        );
        assert!(!project.path().join("marker.txt").exists());
        let allowed = independent_host
            .invoke("write_file".to_owned(), args.as_object().unwrap().clone())
            .await;
        assert!(!allowed.is_error.unwrap_or_default(), "{allowed:?}");
        assert!(independent.path().join("marker.txt").exists());
        drop(guard);
        let started = host
            .invoke(
                "process_start".to_owned(),
                if cfg!(windows) {
                    json!({"executable":"ping.exe","args":["-n","30","127.0.0.1"]})
                } else {
                    json!({"executable":"/bin/sleep","args":["30"]})
                }
                .as_object()
                .unwrap()
                .clone(),
            )
            .await;
        assert!(!started.is_error.unwrap_or_default(), "{started:?}");
        assert!(
            independent_store
                .mutation_gate
                .try_enter(&workspace.id)?
                .is_none()
        );
        let id = started.structured_content.unwrap()["processId"]
            .as_str()
            .unwrap()
            .to_owned();
        let blocked = second
            .invoke("write_file".to_owned(), args.as_object().unwrap().clone())
            .await;
        let shell = second
            .invoke(
                "shell".to_owned(),
                json!({"command":"echo marker > shell.txt"})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .await;
        let stopped = host
            .invoke(
                "process_stop".to_owned(),
                json!({"processId":id}).as_object().unwrap().clone(),
            )
            .await;
        assert_eq!(stopped.structured_content.unwrap()["stopped"], true);
        assert!(
            independent_store
                .mutation_gate
                .try_enter(&workspace.id)?
                .is_some()
        );
        assert_eq!(
            blocked.structured_content.unwrap()["error"]["code"],
            "CONFLICT"
        );
        assert_eq!(
            shell.structured_content.unwrap()["error"]["code"],
            "CONFLICT"
        );
        assert!(!project.path().join("marker.txt").exists());
        assert!(!project.path().join("shell.txt").exists());
        let after = second
            .invoke("write_file".to_owned(), args.as_object().unwrap().clone())
            .await;
        assert!(!after.is_error.unwrap_or_default(), "{after:?}");
        assert_eq!(
            std::fs::read_to_string(project.path().join("marker.txt"))?,
            "marker"
        );
        Ok(())
    }

    #[tokio::test]
    async fn workspace_writer_mcp_release_requires_exact_owner_and_returns_receipt() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let store = Arc::new(Store::open(profile.path())?);
        let workspace = store.register_workspace(project.path())?;
        write_setting(&*store.connection()?, "stdio_permission_profile", "full")?;
        let host = McpHost::new(
            WorkspaceFiles::open(workspace.clone())?,
            store.clone(),
            crate::profile_ipc::STDIO_ACTOR,
        );
        let foreign = host.clone().with_new_session();
        let request = |args: Value| args.as_object().unwrap().clone();
        let call = |name: &str, args: Value| host.invoke(name.to_owned(), request(args));
        let scope = json!({"workspaceId": workspace.id});
        let acquire = call("workspace_writer_lease_acquire", scope.clone()).await;
        let lease = acquire.structured_content.unwrap();
        let proof = json!({"leaseId": lease["leaseId"], "leaseToken": lease["leaseToken"], "generation": lease["generation"]});
        let owned = json!({"workspaceId": workspace.id, "writerLease": proof});
        let status = call("workspace_writer_lease_status", scope.clone())
            .await
            .structured_content
            .unwrap();
        assert_eq!(status["state"], "active");
        assert!(status.get("leaseToken").is_none());
        assert!(status.get("ownerSessionId").is_none());
        let write = json!({"workspaceId": workspace.id, "path": "owner.txt", "content": "owner"});
        let result = call("write_file", write.clone())
            .await
            .structured_content
            .unwrap();
        assert_eq!(result["error"]["code"], "CONFLICT");
        let mut proven_write = request(write);
        proven_write.insert("writerLease".to_owned(), proof);
        let result = foreign
            .invoke("write_file".to_owned(), proven_write.clone())
            .await;
        assert_eq!(
            result.structured_content.unwrap()["error"]["code"],
            "CONFLICT"
        );
        assert!(!project.path().join("owner.txt").exists());
        let result = foreign
            .invoke(
                "workspace_writer_lease_release".to_owned(),
                request(owned.clone()),
            )
            .await;
        assert_eq!(
            result.structured_content.unwrap()["error"]["code"],
            "CONFLICT"
        );
        assert!(
            call("workspace_writer_lease_renew", owned.clone())
                .await
                .structured_content
                .unwrap()["expiresAt"]
                .is_string()
        );
        assert!(
            host.invoke("write_file".to_owned(), proven_write)
                .await
                .is_error
                != Some(true)
        );
        assert_eq!(
            std::fs::read_to_string(project.path().join("owner.txt"))?,
            "owner"
        );

        let lock = store.mutation_gate.enter(&workspace.id)?;
        let busy = call("workspace_writer_lease_release", owned.clone()).await;
        assert_eq!(
            busy.structured_content.unwrap()["error"]["code"],
            "CONFLICT"
        );
        drop(lock);
        let released = call("workspace_writer_lease_release", owned.clone()).await;
        assert_eq!(
            released.structured_content.unwrap(),
            json!({"workspaceId": workspace.id, "released": true, "generation": lease["generation"]})
        );
        assert_eq!(
            call("workspace_writer_lease_status", scope.clone())
                .await
                .structured_content
                .unwrap()["state"],
            "unleased"
        );
        let second = call("workspace_writer_lease_acquire", scope)
            .await
            .structured_content
            .unwrap();
        assert_eq!(second["generation"], 2);
        assert_eq!(
            call("workspace_writer_lease_release", owned)
                .await
                .structured_content
                .unwrap()["error"]["code"],
            "CONFLICT"
        );
        Ok(())
    }

    #[tokio::test]
    async fn persisted_writer_blocks_unowned_mutations_across_sessions_and_desktop() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let independent = tempfile::tempdir()?;
        let store = Arc::new(Store::open(profile.path())?);
        let other_store = Store::open(profile.path())?;
        let workspace = store.register_workspace(project.path())?;
        let other = store.register_workspace(independent.path())?;
        {
            let db = store.connection()?;
            write_setting(&db, "permission_profile", "full")?;
            write_setting(&db, "desktop_full_bypass_all", "true")?;
        }
        let host = McpHost::new(
            WorkspaceFiles::open(workspace.clone())?,
            store.clone(),
            "desktop-mcp-http",
        );
        let other_host = McpHost::new(
            WorkspaceFiles::open(other)?,
            store.clone(),
            "desktop-mcp-http",
        );
        let proof: crate::writer_lease::Proof =
            serde_json::from_value(crate::writer_lease::acquire(
                &other_store,
                &workspace.id,
                "owner",
                "session",
                60,
                false,
            )?)
            .unwrap();
        let call = |name: &str, args: Value| {
            host.invoke(name.to_owned(), args.as_object().unwrap().clone())
        };
        let write = json!({"path":"marker.txt","content":"marker"});
        for (name, args) in [
            ("write_file", write.clone()),
            ("shell", json!({"command":"echo marker > shell.txt"})),
            ("process_start", json!({"executable":"unused"})),
        ] {
            let denied = call(name, args).await;
            assert_eq!(
                denied.structured_content.unwrap()["error"]["code"],
                "CONFLICT",
                "{name}"
            );
        }
        assert!(other_store.enter_unleased_mutation(&workspace.id).is_err());
        assert!(
            store
                .desktop_processes
                .start(&store, &workspace.id, false)
                .await
                .is_err()
        );
        assert!(!project.path().join("marker.txt").exists());
        assert!(!project.path().join("shell.txt").exists());
        let independent_result = other_host
            .invoke("write_file".to_owned(), write.as_object().unwrap().clone())
            .await;
        assert!(!independent_result.is_error.unwrap_or_default());
        let invocation = uuid::Uuid::new_v4();
        let generation = crate::writer_lease::begin(
            &other_store,
            &workspace.id,
            "owner",
            "session",
            invocation,
            Some(&proof),
        )?;
        other_store
            .connection()?
            .execute("UPDATE native_writer_leases SET expires_ms=0", [])?;
        assert!(other_store.enter_unleased_mutation(&workspace.id).is_err());
        assert!(
            crate::writer_lease::release(&other_store, &workspace.id, "owner", "session", &proof)
                .is_err()
        );
        crate::writer_lease::settle(
            &other_store,
            &workspace.id,
            "owner",
            "session",
            invocation,
            generation,
        )?;
        // An expired credential must not be interpreted as unleased.
        assert!(other_store.enter_unleased_mutation(&workspace.id).is_err());
        crate::writer_lease::release(&other_store, &workspace.id, "owner", "session", &proof)?;
        let result = call("write_file", write).await;
        assert!(!result.is_error.unwrap_or_default(), "{result:?}");
        assert_eq!(
            std::fs::read_to_string(project.path().join("marker.txt"))?,
            "marker"
        );
        Ok(())
    }

    #[tokio::test]
    async fn migrated_writer_blocks_new_development_work_until_legacy_calls_are_reconciled()
    -> Result<()> {
        let generation = tempfile::tempdir()?;
        let legacy = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let data = generation.path().join("profile");
        let store = Arc::new(Store::open(&data)?);
        let workspace = store.register_workspace(project.path())?;
        let source = dunce::canonicalize(legacy.path())?;
        std::fs::write(
            generation.path().join("prepared.json"),
            serde_json::to_vec(&json!({
                "preparedDataPath": dunce::canonicalize(&data)?,
                "sourceDataPath": source,
            }))
            .unwrap(),
        )?;
        let database = rusqlite::Connection::open(source.join("workspace-writer-leases.sqlite"))?;
        database.execute_batch(
            "CREATE TABLE workspace_writer_calls (workspace_id TEXT NOT NULL);
             CREATE TABLE workspace_writer_leases (
               workspace_id TEXT NOT NULL, lease_id TEXT, expires_at INTEGER NOT NULL
             );",
        )?;
        database.execute(
            "INSERT INTO workspace_writer_leases VALUES (?1, 'legacy-owner', 4102444800000)",
            [&workspace.id],
        )?;
        {
            let db = store.connection()?;
            write_setting(&db, "permission_profile", "full")?;
            write_setting(&db, "desktop_full_bypass_all", "true")?;
        }
        let host = McpHost::new(
            WorkspaceFiles::open(workspace.clone())?,
            store.clone(),
            "desktop-mcp-http",
        );
        let call = |name: &str, arguments: Value| {
            host.invoke(name.to_owned(), arguments.as_object().unwrap().clone())
        };
        let command = json!({"command":"echo verified > marker.txt"});
        let blocked = call("shell", command.clone()).await;
        assert_eq!(
            blocked.structured_content.unwrap()["error"]["code"],
            "CONFLICT"
        );
        assert!(!project.path().join("marker.txt").exists());
        let start = call(
            "process_start",
            json!({"executable":std::env::current_exe()?, "args":["--list"]}),
        )
        .await;
        assert_eq!(
            start.structured_content.unwrap()["error"]["code"],
            "CONFLICT"
        );
        database.execute("UPDATE workspace_writer_leases SET expires_at = 0", [])?;
        database.execute(
            "INSERT INTO workspace_writer_calls VALUES (?1)",
            [&workspace.id],
        )?;
        let blocked = call("shell", command.clone()).await;
        assert_eq!(
            blocked.structured_content.unwrap()["error"]["code"],
            "CONFLICT"
        );
        assert!(!project.path().join("marker.txt").exists());

        // The fixture simulates reconciliation by the legacy owner. Native
        // admission is read-only and never clears those reservations itself.
        database.execute("DELETE FROM workspace_writer_calls", [])?;
        let allowed = call("shell", command).await;
        assert!(!allowed.is_error.unwrap_or_default(), "{allowed:?}");
        assert_eq!(allowed.structured_content.unwrap()["exitCode"], 0);
        assert!(project.path().join("marker.txt").exists());
        Ok(())
    }

    #[tokio::test]
    async fn migrated_permission_and_tool_settings_take_effect_before_dispatch() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let store = Arc::new(Store::open(profile.path())?);
        let workspace = store.register_workspace(project.path())?;
        let route = McpHost::new(
            WorkspaceFiles::open(workspace)?,
            store.clone(),
            "desktop-mcp-http",
        );
        std::fs::write(project.path().join("notes.txt"), "original")?;
        {
            let database = store.connection()?;
            write_setting(&database, "permission_profile", "custom")?;
            write_setting(
                &database,
                "custom_permission_profile",
                "{\"write\":\"DENY\"}",
            )?;
            write_setting(
                &database,
                "tool_availability_v1",
                "{\"version\":1,\"generation\":7,\"overrides\":{\"read_file\":\"disabled\",\"legacy_only\":\"enabled\"}}",
            )?;
        }
        let call = |name: &str, arguments: Value| {
            route.invoke(name.to_owned(), arguments.as_object().unwrap().clone())
        };
        {
            let database = store.connection()?;
            // Path expansion and a stale bypass flag must not override a custom deny.
            write_setting(&database, "unrestricted_mode", "true")?;
            write_setting(&database, "desktop_full_bypass_all", "true")?;
        }
        let permission = call("permission_profile", json!({})).await;
        let summary = permission.structured_content.unwrap();
        assert_eq!(summary["profile"], "custom");
        assert_eq!(summary["authorizationMode"], "standard");
        assert_eq!(summary["defaults"]["WRITE"], "DENY");
        let write = call(
            "write_file",
            json!({"path":"notes.txt","content":"changed","userConfirmed":true}),
        )
        .await;
        assert_eq!(
            write.structured_content.unwrap()["error"]["code"],
            "PERMISSION_DENIED"
        );
        assert_eq!(
            std::fs::read_to_string(project.path().join("notes.txt"))?,
            "original"
        );
        assert!(
            route
                .visible_tools()
                .iter()
                .all(|tool| tool.name != "read_file")
        );
        let read = call("read_file", json!({"path":"notes.txt"})).await;
        assert_eq!(
            read.structured_content.unwrap()["error"]["code"],
            "PERMISSION_DENIED"
        );
        set_tool_availability(&store, "read_file", None)?;
        let read = call("read_file", json!({"path":"notes.txt"})).await;
        assert_eq!(read.structured_content.unwrap()["content"], "original");
        let saved: Value =
            serde_json::from_str(&store.setting("tool_availability_v1")?.unwrap()).unwrap();
        assert_eq!(saved["generation"], 8);
        assert_eq!(saved["overrides"]["legacy_only"], "enabled");
        Ok(())
    }

    #[tokio::test]
    async fn draining_refuses_new_work_and_recovers_after_an_expired_wait() -> Result<()> {
        let calls = Arc::new(CallAdmission::new());
        let old_call = calls.enter()?;
        assert!(matches!(
            calls.drain(Duration::ZERO).await,
            Err(RuntimeError::Conflict(_))
        ));
        let next = calls.enter()?;
        drop(next);
        drop(old_call);

        let drained = calls.drain(Duration::from_secs(1)).await?;
        assert!(matches!(calls.enter(), Err(RuntimeError::Conflict(_))));
        assert!(matches!(
            calls.drain(Duration::ZERO).await,
            Err(RuntimeError::Conflict(_))
        ));
        drop(drained);
        assert!(calls.enter().is_ok());
        Ok(())
    }
}
