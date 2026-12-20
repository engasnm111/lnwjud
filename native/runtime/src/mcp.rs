use std::{
    any::TypeId,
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
        SubscriptionFilter, Tool, ToolAnnotations,
    },
    service::{NotificationContext, RequestContext, SubscriptionContext},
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
mod desktop;
mod desktop_bridge;
mod dev;
pub(crate) use dev::Processes as ManagedMcpProcesses;
mod discovery;
mod git_tools;
pub(crate) use documents::git_preview;
mod logs;
mod policy;
mod publication;
pub(crate) use publication::{CatalogPublication, PublicationSnapshot};
mod workspace_files;

type Handler = fn(&McpHost, &str, Map<String, Value>) -> Result<Value>;

// Keep the published tools, permission lookup and dispatch in the same set.
macro_rules! native_families {
    ($($module:ident),+ $(,)?) => {
        $(mod $module;)+
        fn family(name: &str) -> Option<(policy::Permission, Handler)> {
            $(if let Some(permission) = $module::permission(name) {
                return Some((permission, $module::invoke));
            })+
            None
        }
        fn extend_families(tools:&mut Vec<ToolContract>){
            $(tools.extend($module::tools());)+
        }
    };
}
native_families!(
    insights,
    planning,
    workbench,
    extensions,
    documents,
    database,
    diagnostics,
    automation,
    ecc,
    registration,
    hub,
    web,
    wsl,
    repositories,
    scheduler,
    index_watch
);

const MAX_ACTIVE_CALLS: u32 = 8;

// A dropped HTTP/STDIO invocation must stop the provider it started, even
// though the blocking worker itself cannot be aborted by Tokio.
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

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
    cancelled: Arc<AtomicBool>,
    files: Arc<WorkspaceFiles>,
    store: Arc<Store>,
    actor: &'static str,
    transport: &'static str,
    protocol_version: Option<Arc<str>>,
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

pub(crate) fn require_workflow_review(db: &rusqlite::Connection) -> Result<()> {
    let policy = policy::Policy::read(db, "desktop-workflow")?;
    for name in [
        "delegate",
        "codex_run",
        "delegate_result",
        "codex_task_status",
        "codex_task_logs",
    ] {
        availability::require_available(db, name)?;
        policy.admit(name, &Map::new())?;
    }
    Ok(())
}

pub(crate) fn workflow_permissions(db: &rusqlite::Connection) -> Result<Value> {
    Ok(policy::Policy::read(db, "desktop-workflow")?.summary())
}

impl McpHost {
    pub fn new(files: WorkspaceFiles, store: impl Into<Arc<Store>>, actor: &'static str) -> Self {
        let store = store.into();
        let processes = store.mcp_processes.clone();
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            files: Arc::new(files),
            store,
            actor,
            transport: if actor == profile_ipc::STDIO_ACTOR {
                "local_stdio"
            } else {
                "unknown"
            },
            protocol_version: None,
            active_calls: Arc::new(CallAdmission::new()),
            _profile_owner: None,
            scope: WorkspaceScope::Fixed,
            session_id: uuid::Uuid::new_v4().to_string().into(),
            stateless_scope: None,
            processes,
        }
    }

    pub(crate) fn with_transport(mut self, transport: &'static str) -> Self {
        self.transport = transport;
        self
    }

    fn begin_activity(
        &self,
        name: &str,
        call_id: &str,
    ) -> Result<crate::activity::ActivityCall<'_>> {
        // Serialize the last scope check and publication with Desktop removal.
        // A call admitted just before a removal must not start after commit.
        let db = self.store.connection()?;
        let workspace = self.files.workspace();
        let registration = crate::store::workspace_registration(&db, &workspace.id)?;
        if registration.archived_at.is_some() || registration.workspace != *workspace {
            return Err(RuntimeError::Denied("Project registration changed".into()));
        }
        Ok(self
            .store
            .activity
            .begin(&workspace.id, name, call_id, self.session_id()))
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
        if !matches!(self.scope, WorkspaceScope::ActiveProjects) {
            let registered = crate::store::workspace_registration(
                &*self.store.connection()?,
                &self.files.workspace().id,
            )?;
            if registered.archived_at.is_some() || registered.workspace != *self.files.workspace() {
                return Err(RuntimeError::Denied(
                    "Project registration is no longer available".into(),
                ));
            }
        }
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

    fn scoped_for_call(
        &self,
        name: &str,
        arguments: &Map<String, Value>,
        parent_workspace: Option<&str>,
    ) -> Result<Self> {
        if !matches!(self.scope, WorkspaceScope::ActiveProjects) {
            self.check_active_project()?;
            return Ok(self.clone());
        }
        let active = profile_ipc::active_workspaces(&self.store)?;
        let linked_project = if matches!(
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
        } else if matches!(
            name,
            "checkpoint_goal"
                | "update_goal_acceptance"
                | "revise_goal_intent"
                | "finish_goal"
                | "get_goal"
        ) && parent_workspace.is_none()
            && arguments.get("workspaceId").is_none_or(Value::is_null)
            && let Some(id) = arguments.get("goalId").and_then(Value::as_str)
        {
            // Older clients send only the globally unique goal ID. Keep the owning
            // project subject to the same active-project checks as an explicit ID.
            self.store.owned_goal_workspace(self.actor, id)?
        } else {
            None
        };
        let project = select_project(
            &active,
            arguments,
            linked_project.as_deref().or(parent_workspace),
        )?;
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
            || crate::jobs::active_in_workspace(&*self.store.connection()?, workspace)?
        {
            return Err(RuntimeError::Conflict(
                "Workspace has an active managed writer or engineering job".to_owned(),
            ));
        }
        Ok(())
    }

    fn verify_development_mutation(&self) -> Result<()> {
        if self
            .store
            .desktop_processes
            .blocks_workspace_mutation(&self.files.workspace().id)
        {
            return Err(RuntimeError::Conflict(
                "A Desktop managed process is still active in this workspace".to_owned(),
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
        arguments: Map<String, Value>,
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
        let mut host = self.clone();
        host.cancelled = Arc::new(AtomicBool::new(false));
        let _cancel = CancelOnDrop(host.cancelled.clone());
        let call_id = uuid::Uuid::new_v4().to_string();
        let goal_id = arguments
            .get("goalId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Some(provider) = optional_tools::async_provider(&name) {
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
            let activity = match scoped.begin_activity(&name, &call_id) {
                Ok(activity) => activity,
                Err(error) => return tool_error(error),
            };
            let observation = audit::begin(
                &scoped.store,
                &workspace,
                &name,
                &call_id,
                goal_id.as_deref(),
                &arguments,
                scoped.session_id(),
                scoped.transport,
            )
            .ok();
            let result = optional_tools::invoke(
                &scoped.store,
                &scoped.files,
                scoped.actor,
                provider,
                &name,
                arguments,
                &scoped.session_id,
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
        let image_read = name == "read_file" || desktop::handles(&name);
        let result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _handoff = handoff;
            let (scoped, policy) = host.admit(&name, &arguments)?;
            let workspace = scoped.files.workspace().id.clone();
            let _mutation = if policy::starts_workspace_mutation(&name, &arguments) {
                // Refresh locally completed managed processes before attempting
                // the cross-process lock, which those processes may still own.
                scoped.verify_idle_workspace()?;
                let guard = scoped.store.enter_mutation(&workspace)?;
                scoped.verify_idle_workspace()?;
                Some(guard)
            } else {
                None
            };
            let activity = scoped.begin_activity(&name, &call_id)?;
            let observation = audit::begin(
                &scoped.store,
                &workspace,
                &name,
                &call_id,
                goal_id.as_deref(),
                &arguments,
                scoped.session_id(),
                scoped.transport,
            )
            .ok();
            let mut result = scoped.call(&name, arguments, &policy);
            if name == "write_file"
                && let Ok(value) = &mut result
            {
                value["operationId"] = json!(call_id);
            }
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
        self.admit_in_workspace(name, arguments, None)
    }

    fn admit_in_workspace(
        &self,
        name: &str,
        arguments: &Map<String, Value>,
        parent_workspace: Option<&str>,
    ) -> Result<(Self, policy::Policy)> {
        let host = self.scoped_for_call(name, arguments, parent_workspace)?;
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

    pub(crate) fn record_catalog_served(&self, tools: &[Tool], protocol_version: Option<String>) {
        let _ = self
            .store
            .mcp_catalog
            .record_list_tools(tools, self.transport, protocol_version);
    }

    // Aggregations stay in the caller's project. Only leaf reads may be nested:
    // a READ label alone does not rule out a provider prompt or recursive routing.
    fn read_child(&self, name: &str, arguments: Value) -> Result<Value> {
        let Value::Object(args) = arguments else {
            return Err(RuntimeError::Input("Expected a tool input object".into()));
        };
        if !matches!(
            name,
            "workspace_list"
                | "workspace_snapshot"
                | "workspace_index_status"
                | "workspace_info"
                | "workspace_tree"
                | "search_files"
                | "search_text"
                | "read_file"
                | "read_files"
                | "git_status"
                | "git_diff"
                | "git_log"
                | "test_context"
                | "live_logs_query"
                | "process_list"
                | "dependency_context"
                | "discover_tests"
                | "symbol_context"
                | "symbol_search"
                | "find_definition"
                | "find_references"
                | "module_graph"
                | "import_graph"
                | "dependency_graph"
                | "repo_map"
                | "affected_modules"
                | "context_ranking"
                | "health"
                | "system_info"
                | "permission_profile"
                | "tool_describe"
                | "tool_search"
                | "workspace_context"
                | "list_checkpoints"
                | "get_goal"
                | "list_goals"
        ) || policy::classification(name, &args) != Some(policy::Permission::Read)
        {
            return Err(RuntimeError::Denied(
                "Only supported leaf reads may run inside another tool".into(),
            ));
        }
        self.check_workspace(args.get("workspaceId").and_then(Value::as_str))?;
        let (child, policy) =
            self.admit_in_workspace(name, &args, Some(&self.files.workspace().id))?;
        if child.files.workspace() != self.files.workspace() {
            return Err(RuntimeError::Denied("The selected project changed".into()));
        }
        if self.cancelled.load(Ordering::Acquire) {
            return Err(RuntimeError::Unavailable);
        }
        child.call(name, args, &policy)
    }

    fn call(
        &self,
        name: &str,
        arguments: Map<String, Value>,
        policy: &policy::Policy,
    ) -> Result<Value> {
        let workspace = &self.files.workspace().id;
        if name == "workspace_list" && matches!(self.scope, WorkspaceScope::ActiveProjects) {
            let _: Empty = decode_tool(name, arguments)?;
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
            if name == "workspace_index_status"
                && let Some(watcher) = index_watch::current(self)?
            {
                let mut value = result?;
                if watcher["changed"] == true {
                    value["stale"] = json!(true);
                    value["freshness"] = json!("changed");
                }
                value["watcherError"] = watcher["error"].clone();
                value["watcher"] = watcher;
                return Ok(value);
            }
            return result;
        }
        if discovery::handles(name) {
            let publication = self.store.mcp_catalog.snapshot();
            let ctx = discovery::DiscoveryContext {
                transport: Some(self.transport),
                protocol_version: self.protocol_version.as_deref(),
                publication: Some(&publication),
            };
            let mut result = discovery::invoke(name, arguments, &self.visible_tools(), &ctx)?;
            if name == "tool_schema_list" && result["compact"] != true {
                result["registeredDataSchemas"] = workbench::registered(self)?;
            }
            return Ok(result);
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
        if let Some((_, invoke)) = family(name) {
            return invoke(self, name, arguments);
        }
        if desktop::handles(name) {
            return desktop::invoke(self, name, arguments, policy);
        }
        if file_edit::operations::handles(name) {
            return file_edit::operations::invoke(
                &self.store,
                &self.files,
                self.actor,
                self.session_id(),
                name,
                arguments,
            );
        }
        match name {
            "permission_profile" => {
                let _: Empty = decode_tool(name, arguments)?;
                Ok(policy.summary())
            }
            "permission_check" => self.permission_preview(decode_tool(name, arguments)?, policy),
            "dry_run" => {
                let preview: Preview = decode_tool(name, arguments)?;
                if let Some(tool) = preview.tool {
                    return self.preview_call(tool, preview.input.unwrap_or_default(), policy);
                }
                let query = preview
                    .prompt
                    .or(preview.query)
                    .filter(|q| !q.trim().is_empty())
                    .ok_or_else(|| {
                        RuntimeError::Input("Supply a tool and input or a prompt".into())
                    })?;
                let mut plan = discovery::invoke(
                    "tool_search",
                    Map::from_iter([("query".into(), json!(query)), ("limit".into(), json!(8))]),
                    &self.visible_tools(),
                    &discovery::DiscoveryContext::default(),
                )?;
                plan["sideEffectsStarted"] = json!(false);
                plan["advisory"] = json!(true);
                plan["sideEffects"] =
                    json!({"writes":[],"shell":[],"gitMutations":[],"network":[]});
                Ok(plan)
            }
            "git_status" => {
                let request: WorkspaceInfoArgs = decode_tool(name, arguments)?;
                self.check_workspace(Some(&request.workspace_id))?;
                output(git::status(&self.files)?)
            }
            "git_diff" => {
                let request: GitDiffArgs = decode_tool(name, arguments)?;
                self.check_workspace(Some(&request.workspace_id))?;
                output(git::diff(&self.files, request)?)
            }
            "git_log" => {
                let request: GitLogArgs = decode_tool(name, arguments)?;
                self.check_workspace(Some(&request.workspace_id))?;
                output(git::log(&self.files, request)?)
            }
            "shell" => {
                let request: ShellRequest = decode_tool(name, arguments)?;
                self.check_workspace(request.workspace_id.as_deref())?;
                self.verify_development_mutation()?;
                output(shell::invoke(
                    &self.files,
                    request,
                    self.store.shell_jobs.start(
                        &self.files.workspace().id,
                        self.session_id(),
                        "shell",
                    ),
                )?)
            }
            "write_file" => {
                let request: WriteFile = decode_tool(name, arguments)?;
                self.check_workspace(request.workspace_id.as_deref())?;
                output(file_edit::write(
                    &self.store,
                    &self.files,
                    self.actor,
                    request,
                )?)
            }
            "edit_file" => {
                let request: EditFile = decode_tool(name, arguments)?;
                self.check_workspace(request.workspace_id.as_deref())?;
                output(file_edit::edit(
                    &self.store,
                    &self.files,
                    self.actor,
                    request,
                )?)
            }
            "list_checkpoints" => {
                let request: ListCheckpoints = decode_tool(name, arguments)?;
                self.check_workspace(request.workspace_id.as_deref())?;
                output(file_checkpoints::list(
                    &self.store,
                    &self.files.workspace().id,
                    request.limit,
                )?)
            }
            "restore_checkpoint" => {
                let request: RestoreCheckpoint = decode_tool(name, arguments)?;
                self.check_workspace(request.workspace_id.as_deref())?;
                output(file_edit::restore(
                    &self.store,
                    &self.files,
                    self.actor,
                    request,
                )?)
            }
            "engineering_prepare_task" => {
                let request: PrepareTask = decode_tool(name, arguments)?;
                self.check_workspace(Some(&request.workspace_id))?;
                prepare_task(&self.store, &self.files, request)
            }
            "engineering_start_task" => {
                let request: StartTask = decode_tool(name, arguments)?;
                self.check_workspace(Some(&request.workspace_id))?;
                engineering::start_task(&self.store, &self.files, self.actor, request)
            }
            "engineering_get_status" => {
                let request: TaskStatus = decode_tool(name, arguments)?;
                engineering::task_status(&self.store, &self.files, self.actor, request)
            }
            "engineering_inspect_diff" => engineering::inspect_diff(
                &self.store,
                &self.files,
                self.actor,
                decode_tool(name, arguments)?,
            ),
            "run_goal" => {
                let request: RunGoal = decode_tool(name, arguments)?;
                self.check_workspace(request.workspace_id.as_deref())?;
                self.store.run_goal(workspace, self.actor, request)
            }
            "get_goal" => {
                let request: GetGoal = decode_tool(name, arguments)?;
                self.check_workspace(request.workspace_id.as_deref())?;
                self.store.get_goal(workspace, self.actor, request)
            }
            "list_goals" => {
                let request: ListGoals = decode_tool(name, arguments)?;
                self.check_workspace(request.workspace_id.as_deref())?;
                self.store.list_goals(workspace, self.actor, request)
            }
            "get_scheduled_continuation" => self.store.get_scheduled_continuation(
                workspace,
                self.actor,
                decode_tool(name, arguments)?,
            ),
            "cancel_scheduled_continuation" => self.store.cancel_scheduled_continuation(
                workspace,
                self.actor,
                decode_tool(name, arguments)?,
            ),
            "prepare_scheduled_continuation" => self.store.prepare_scheduled_continuation(
                workspace,
                self.actor,
                decode_tool(name, arguments)?,
            ),
            "claim_scheduled_continuation" => self.store.claim_scheduled_continuation(
                workspace,
                self.actor,
                decode_tool(name, arguments)?,
            ),
            "record_scheduled_continuation_receipt" => self.store.record_schedule_receipt(
                workspace,
                self.actor,
                decode_tool(name, arguments)?,
            ),
            "checkpoint_goal" => {
                let request: CheckpointGoal = decode_tool(name, arguments)?;
                self.check_workspace(request.workspace_id.as_deref())?;
                let saved = self.store.checkpoint_goal(workspace, self.actor, request)?;
                if let Some(goal) = saved["goalId"].as_str() {
                    for task in saved["trackedTasks"].as_array().into_iter().flatten() {
                        let Some(id) = task["taskId"].as_str() else {
                            continue;
                        };
                        match task["provider"].as_str() {
                            Some("process") => self.store.mcp_processes.bind(
                                workspace,
                                self.session_id(),
                                goal,
                                id,
                            ),
                            Some("shell") => {
                                self.store
                                    .shell_jobs
                                    .bind(workspace, self.session_id(), goal, id)
                            }
                            _ => (),
                        }
                    }
                }
                Ok(saved)
            }
            "update_goal_acceptance" => {
                let request: UpdateAcceptance = decode_tool(name, arguments)?;
                self.check_workspace(request.workspace_id.as_deref())?;
                self.store
                    .update_goal_acceptance(workspace, self.actor, request)
            }
            "revise_goal_intent" => {
                let request: ReviseIntent = decode_tool(name, arguments)?;
                self.check_workspace(request.workspace_id.as_deref())?;
                self.store
                    .revise_goal_intent(workspace, self.actor, request)
            }
            "finish_goal" => {
                let request: FinishGoal = decode_tool(name, arguments)?;
                self.check_workspace(request.workspace_id.as_deref())?;
                let _mutation = if matches!(request.status, FinishStatus::Completed) {
                    self.verify_idle_workspace()?;
                    Some(self.store.enter_mutation(workspace)?)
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
        self.preview_call(name, input, policy)
    }

    fn preview_call(
        &self,
        name: String,
        input: Map<String, Value>,
        policy: &policy::Policy,
    ) -> Result<Value> {
        let canonical = name.as_str();
        let known = self
            .visible_tools()
            .iter()
            .any(|tool| tool.name == canonical);
        let mut preview = policy.preview(&name, &input, known);
        if !known {
            return Ok(preview);
        }
        let contract = catalog()
            .iter()
            .find(|tool| tool.name == canonical)
            .ok_or(RuntimeError::Unavailable)?;
        let valid = (contract.valid_input)(&input)
            && (!desktop::handles(&name)
                || desktop::validate(&name, &Value::Object(input.clone())).is_ok());
        preview["validInput"] = json!(valid);
        preview["validation"] = json!("requestTypeAndWorkspace");
        let scope = self
            .scoped_for_call(&name, &input, None)
            .and_then(|scoped| {
                scoped.check_workspace(input.get("workspaceId").and_then(Value::as_str))?;
                if valid && desktop::handles(&name) {
                    desktop::check_dependencies(&scoped, &name, &Value::Object(input.clone()))?;
                }
                Ok(())
            });
        if !valid {
            preview["decision"] = json!("deny");
            preview["hostApprovalRequired"] = json!(false);
            preview["reason"] =
                json!("Invalid input. Inspect tool_describe for the active schema.");
            preview["required"] = contract
                .input_schema
                .get("required")
                .cloned()
                .unwrap_or(json!([]));
        } else if let Err(error) = scope {
            preview["decision"] = json!("deny");
            preview["hostApprovalRequired"] = json!(false);
            preview["reason"] = json!(error.to_string());
        }
        Ok(preview)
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

    async fn on_initialized(&self, context: NotificationContext<RoleServer>) {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            self.store.mcp_catalog.register_peer(context.peer, handle);
        }
    }

    fn accepted_subscription_filter(
        &self,
        _requested: &SubscriptionFilter,
    ) -> Option<SubscriptionFilter> {
        Some(SubscriptionFilter::builder().tools_list_changed().build())
    }

    async fn listen(&self, context: SubscriptionContext) -> std::result::Result<(), ErrorData> {
        if context.accepted().tools_list_changed != Some(true) {
            context.cancelled().await;
            return Ok(());
        }
        let mut updates = self.store.mcp_catalog.subscribe();
        loop {
            tokio::select! {
                _ = context.cancelled() => return Ok(()),
                changed = updates.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                    if context.sink().notify_tool_list_changed().await.is_err() {
                        return Ok(());
                    }
                }
            }
        }
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, ErrorData> {
        self.check_active_project()
            .map_err(|error| ErrorData::invalid_request(error.to_string(), None))?;
        let tools = self.visible_tools();
        let _ = self.store.mcp_catalog.record_list_tools(
            &tools,
            self.transport,
            context
                .protocol_version()
                .map(|version| version.as_str().to_owned()),
        );
        Ok(ListToolsResult {
            tools,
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
        let protocol_version = context.protocol_version();
        let mut scoped = self.clone();
        scoped.protocol_version = protocol_version
            .as_ref()
            .map(|version| Arc::from(version.as_str()));
        if protocol_version == Some(ProtocolVersion::V_2026_07_28)
            && let Some(scope) = &self.stateless_scope
        {
            // This transport revision uses one-request services. The listener's authenticated
            // scope plus the single-use opaque token carries authority across requests.
            scoped.session_id = scope.clone();
        }
        Ok(scoped.invoke(name, arguments).await.into())
    }
}

fn select_project<'a>(
    active_projects: &'a [Workspace],
    arguments: &Map<String, Value>,
    bound_workspace: Option<&str>,
) -> Result<&'a Workspace> {
    let requested = arguments
        .get("workspaceId")
        .filter(|value| !value.is_null())
        .map(|value| {
            value
                .as_str()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| RuntimeError::Input("Choose a valid workspaceId".to_owned()))
        })
        .transpose()?;
    if matches!((requested, bound_workspace), (Some(requested), Some(bound)) if requested != bound)
    {
        return Err(outside_projects());
    }
    let explicit = requested
        .or(bound_workspace)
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
        && let Some(metadata) = value.as_object_mut()
        && let Some(mime) = metadata.get("mime_type").and_then(Value::as_str)
        && matches!(mime, "image/png" | "image/jpeg" | "image/webp")
        && metadata.get("data_base64").is_some_and(Value::is_string)
    {
        let mime = mime.to_owned();
        if let Some(Value::String(data)) = metadata.remove("data_base64") {
            let mut result = CallToolResult::structured(value);
            result.content.insert(0, ContentBlock::image(data, mime));
            return result;
        }
    }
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
    ServerConfig::new(
        ServerCapabilities::builder()
            .enable_tools()
            .enable_tool_list_changed()
            .build(),
    )
    .with_server_info(Implementation::new("lnwjud", env!("CARGO_PKG_VERSION")))
    .with_instructions(concat!(
        "Native lnwjud MCP host v",
        env!("CARGO_PKG_VERSION"),
        " scoped to a registered workspace. Use the current tools/list inputSchema; the native contract is distinct from the pre-v6 compatibility runtime. Compare tool_describe or tool_schema_list when a client advertises incompatible arguments; refresh or reconnect the client and start a new chat if it caches old actions. Use the following continuation guidance only for authorized work.\n\n",
        include_str!("../../../.agents/skills/lnwjud-scheduled-continuation/SKILL.md")
    ))
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Preview {
    tool: Option<String>,
    input: Option<Map<String, Value>>,
    prompt: Option<String>,
    query: Option<String>,
}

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

pub(crate) fn catalog() -> &'static Vec<ToolContract> {
    static TOOLS: OnceLock<Vec<ToolContract>> = OnceLock::new();
    TOOLS.get_or_init(|| {
        let mut tools = vec![
            schema_tool::<Empty>("permission_profile", "Read the active permission profile for this connection."),
            schema_tool::<PermissionCheck>("permission_check", "Observe permission for an exact tool call without starting it."),
            schema_tool::<Preview>("dry_run", "Check a tool and its input against the native decoder, workspace and policy without running it. A prompt alone returns suggestions."),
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
        extend_families(&mut tools);
        tools.extend(desktop::tools());
        tools.extend(file_edit::operations::tools());
        tools.extend(optional_tools::tools());
        tools.extend(workspace_files::office_tools());
        let mut names = std::collections::BTreeSet::new();
        assert!(tools.iter().all(|entry| names.insert(entry.name.to_string())), "duplicate native MCP tool");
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

/// One native contract binds the published schema to the request type used at dispatch.
pub(crate) struct ToolContract {
    published: Tool,
    input_type: TypeId,
    valid_input: fn(&Map<String, Value>) -> bool,
}

impl std::ops::Deref for ToolContract {
    type Target = Tool;

    fn deref(&self) -> &Tool {
        &self.published
    }
}

impl ToolContract {
    fn with_annotations(mut self, annotations: ToolAnnotations) -> Self {
        self.published = self.published.with_annotations(annotations);
        self
    }
}

fn published_input_schema<T: schemars::JsonSchema>() -> Value {
    let mut replace_bool = schemars::transform::ReplaceBoolSchemas::default();
    replace_bool.skip_additional_properties = true;
    let settings = schemars::generate::SchemaSettings::draft2020_12()
        .with(|settings| {
            settings.inline_subschemas = true;
            settings.meta_schema = None;
        })
        .with_transform(replace_bool);
    let mut schema = settings
        .into_generator()
        .into_root_schema_for::<T>()
        .to_value();
    normalize_schema(&mut schema);
    schema
}

fn is_non_standard_numeric_format(format: &str) -> bool {
    matches!(
        format,
        "uint"
            | "uint8"
            | "uint16"
            | "uint32"
            | "uint64"
            | "int8"
            | "int16"
            | "int32"
            | "int64"
            | "float"
            | "double"
    )
}

fn is_primitive_type(ty: &str) -> bool {
    matches!(
        ty,
        "string" | "integer" | "number" | "boolean" | "object" | "array"
    )
}

fn is_null_branch(value: &Value) -> bool {
    value.as_object().is_some_and(|map| {
        map.len() == 1 && map.get("type").and_then(Value::as_str) == Some("null")
    })
}

fn normalize_schema(value: &mut Value) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    for key in ["properties", "patternProperties", "$defs", "definitions"] {
        if let Some(entries) = object.get_mut(key).and_then(Value::as_object_mut) {
            for subschema in entries.values_mut() {
                normalize_schema(subschema);
            }
        }
    }
    if let Some(items) = object.get_mut("items") {
        if let Some(list) = items.as_array_mut() {
            for subschema in list {
                normalize_schema(subschema);
            }
        } else {
            normalize_schema(items);
        }
    }
    for key in ["prefixItems", "anyOf", "oneOf", "allOf"] {
        if let Some(list) = object.get_mut(key).and_then(Value::as_array_mut) {
            for subschema in list {
                normalize_schema(subschema);
            }
        }
    }
    for key in [
        "additionalProperties",
        "propertyNames",
        "contains",
        "not",
        "if",
        "then",
        "else",
    ] {
        if let Some(subschema) = object.get_mut(key)
            && subschema.is_object()
        {
            normalize_schema(subschema);
        }
    }
    object.remove("title");
    object.remove("writeOnly");
    object.remove("readOnly");
    if object
        .get("format")
        .and_then(Value::as_str)
        .is_some_and(is_non_standard_numeric_format)
    {
        object.remove("format");
    }
    for combinator in ["anyOf", "oneOf"] {
        let non_null = object
            .get(combinator)
            .and_then(Value::as_array)
            .filter(|branches| branches.len() == 2)
            .and_then(|branches| match (&branches[0], &branches[1]) {
                (a, b) if is_null_branch(b) && a.is_object() => Some(a.clone()),
                (a, b) if is_null_branch(a) && b.is_object() => Some(b.clone()),
                _ => None,
            });
        if let Some(Value::Object(inner)) = non_null {
            object.remove(combinator);
            if object.get("default") == Some(&Value::Null) {
                object.remove("default");
            }
            for (key, value) in inner {
                object.entry(key).or_insert(value);
            }
        }
    }
    let single_type = object
        .get("type")
        .and_then(Value::as_array)
        .filter(|types| types.len() == 2)
        .and_then(|types| {
            let first = types[0].as_str()?;
            let second = types[1].as_str()?;
            if first == "null" && is_primitive_type(second) {
                Some(second.to_owned())
            } else if second == "null" && is_primitive_type(first) {
                Some(first.to_owned())
            } else {
                None
            }
        });
    if let Some(ty) = single_type {
        object.insert("type".to_owned(), Value::String(ty));
        if object.get("default") == Some(&Value::Null) {
            object.remove("default");
        }
    }
    if object.get("type").and_then(Value::as_str) == Some("object")
        && !object.contains_key("properties")
    {
        object.insert("properties".to_owned(), Value::Object(Map::new()));
    }
}

pub(crate) fn schema_tool<T: schemars::JsonSchema + DeserializeOwned + 'static>(
    name: &'static str,
    description: &'static str,
) -> ToolContract {
    ToolContract {
        published: tool(name, description, published_input_schema::<T>()),
        input_type: TypeId::of::<T>(),
        valid_input: |args| serde_json::from_value::<T>(Value::Object(args.clone())).is_ok(),
    }
}

/// All external tool handlers must decode through the catalog-bound request type.
/// A stale or mismatched declaration must never authorize a different handler input.
pub(crate) fn decode_tool<T: DeserializeOwned + 'static>(
    name: &str,
    args: Map<String, Value>,
) -> Result<T> {
    let canonical = name;
    let contract = catalog()
        .iter()
        .find(|entry| entry.name == canonical)
        .ok_or_else(|| RuntimeError::NotFound("Tool is not available".to_owned()))?;
    if contract.input_type != TypeId::of::<T>() {
        return Err(RuntimeError::Conflict(format!(
            "Native MCP catalog/handler contract mismatch for {canonical}; update lnwjud before retrying"
        )));
    }
    serde_json::from_value(Value::Object(args)).map_err(|_| {
        let fields = contract.input_schema.get("properties")
            .and_then(Value::as_object)
            .map(|properties| properties.keys().cloned().collect::<Vec<_>>().join(", "))
            .unwrap_or_default();
        let required = contract.input_schema.get("required")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))
            .unwrap_or_default();
        RuntimeError::Input(format!(
            "Invalid arguments for native lnwjud v{} tool {canonical}. Expected fields: [{fields}]; required: [{required}]. Inspect tool_describe for the current inputSchema. If the ChatGPT action schema differs, refresh or reconnect the plugin and start a new chat; the runtime cannot update a cached client-side validator.",
            env!("CARGO_PKG_VERSION")
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::write_setting;

    #[tokio::test]
    async fn recovered_desktop_tools_use_real_mcp_discovery_and_policy() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let store = Arc::new(Store::open(profile.path())?);
        let workspace = store.register_workspace(project.path())?;
        let host = McpHost::new(
            WorkspaceFiles::open(workspace)?,
            store.clone(),
            "desktop-mcp-http",
        );
        for name in [
            "accessibility",
            "input_event",
            "vision",
            "window",
            "computer_use",
            "vision_annotated_capture",
            "ui_target_action",
        ] {
            assert!(
                catalog().iter().any(|entry| entry.name == name),
                "missing {name}"
            );
        }
        let dry = host
            .invoke(
                "dry_run".into(),
                json!({"tool":"shell","input":{"executable":"echo"}})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .await;
        let result = dry.structured_content.unwrap();
        assert_eq!(result["validInput"], false, "{result}");
        assert_eq!(result["sideEffectsStarted"], false);
        assert_eq!(result["decision"], "deny");
        if desktop_bridge::available() {
            let preview =
                |input: Value| host.invoke("dry_run".into(), input.as_object().unwrap().clone());
            let inspect = json!({"tool":"computer_use","input":{"action":"inspect"}});
            let available = preview(inspect.clone()).await.structured_content.unwrap();
            assert_eq!(available["validInput"], true);
            assert_eq!(available["decision"], "allow", "{available}");
            availability::set_preference(&store, "accessibility", Some(false))?;
            let blocked = preview(inspect).await.structured_content.unwrap();
            assert_eq!(blocked["decision"], "deny", "{blocked}");
            assert_eq!(blocked["sideEffectsStarted"], false);
            let sequence = preview(json!({"tool":"input_event","input":{
                "operation":"sequence","parameters":{"steps":[{"operation":"button_down"}]}
            }}))
            .await
            .structured_content
            .unwrap();
            assert_eq!(sequence["validInput"], false);
        }
        Ok(())
    }

    #[tokio::test]
    async fn every_native_catalog_entry_uses_its_registered_handler_type() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let store = Arc::new(Store::open(profile.path())?);
        let workspace = store.register_workspace(project.path())?;
        let files = WorkspaceFiles::open(workspace)?;
        let host = McpHost::new(
            WorkspaceFiles::open(files.workspace().clone())?,
            store.clone(),
            "desktop-mcp-http",
        );
        for provider in optional_tools::Provider::ALL {
            if provider.supported() {
                optional_tools::set_enabled(&store, provider, true)?;
            }
        }
        let policy = policy::Policy::read(&*store.connection()?, host.actor)?;
        // No command or other real side effect can start: the supplied argument is
        // unknown to every strict input type, and the actual handler checks TypeId
        // before deserializing. A mismatched registration returns CONFLICT instead.
        for contract in catalog() {
            let name = contract.name.as_ref();
            assert_eq!(
                contract.input_schema.get("additionalProperties"),
                Some(&json!(false)),
                "{name}"
            );
            let arguments = json!({"__invalid_contract_probe": true})
                .as_object()
                .unwrap()
                .clone();
            let result = if let Some(provider) = optional_tools::async_provider(name) {
                if !provider.supported() {
                    // Unsupported provider is checked by the type guard when run
                    // on a supported platform. No provider should run in this test.
                    continue;
                }
                optional_tools::invoke(
                    &store,
                    &files,
                    host.actor,
                    provider,
                    name,
                    arguments,
                    &host.session_id,
                )
                .await
            } else {
                host.call(name, arguments, &policy)
            };
            let error = result.expect_err(name);
            assert_eq!(error.code(), "INVALID_INPUT", "{name}: {error}");
            assert!(
                error.to_string().contains("Expected fields:"),
                "{name}: {error}"
            );
        }

        let wrong_type = decode_tool::<Empty>("shell", Map::new());
        assert!(matches!(wrong_type, Err(RuntimeError::Conflict(_))));
        Ok(())
    }

    #[tokio::test]
    async fn native_shell_rejects_legacy_connector_schema_without_launching() -> Result<()> {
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
            let db = store.connection()?;
            write_setting(&db, "permission_profile", "full")?;
            write_setting(&db, "desktop_full_bypass_all", "true")?;
        }
        let call = |name: &str, arguments: Value| {
            host.invoke(name.to_owned(), arguments.as_object().unwrap().clone())
        };
        let described = call("tool_describe", json!({"name":"shell"})).await;
        let described = described.structured_content.unwrap();
        let list = call("tool_schema_list", json!({}))
            .await
            .structured_content
            .unwrap();
        let schema = &described["inputSchema"];
        let entry = list["schemas"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == "shell")
            .unwrap();
        assert_eq!(entry["inputSchema"], *schema);
        assert_eq!(
            described["schemaDiagnostic"]["catalogInputSchemaSha256"],
            list["catalogInputSchemaSha256"]
        );
        assert_eq!(schema["required"], json!(["command"]));
        assert!(schema["properties"].get("timeoutMs").is_some());
        assert!(schema["properties"].get("arguments").is_none());
        let stale = call(
            "shell",
            json!({
                "executable":"echo",
                "arguments":["unexpected > contract-marker.txt"],
                "timeout_seconds":30
            }),
        )
        .await;
        assert!(stale.is_error.unwrap_or_default());
        let error = &stale.structured_content.unwrap()["error"];
        assert_eq!(error["code"], "INVALID_INPUT");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("refresh or reconnect")
        );
        assert!(error["message"].as_str().unwrap().contains("timeoutMs"));
        assert!(!project.path().join("contract-marker.txt").exists());
        let native = call(
            "shell",
            json!({
                "command":"echo native > contract-marker.txt",
                "timeoutMs":30000
            }),
        )
        .await;
        assert!(!native.is_error.unwrap_or_default(), "{native:?}");
        assert_eq!(native.structured_content.unwrap()["exitCode"], 0);
        assert!(
            std::fs::read_to_string(project.path().join("contract-marker.txt"))?.contains("native")
        );
        // Schemars publishes null as an accepted representation of an optional
        // property; the workspace handler must not independently reject that value.
        let nullable = call(
            "read_file",
            json!({
                "path":"contract-marker.txt",
                "workspaceId":null,
                "startLine":null
            }),
        )
        .await;
        assert!(!nullable.is_error.unwrap_or_default(), "{nullable:?}");
        let required_null = call("read_file", json!({"path":null})).await;
        assert!(required_null.is_error.unwrap_or_default());
        Ok(())
    }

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

    fn long_running_process() -> Value {
        if cfg!(windows) {
            json!({"executable":"ping.exe","args":["-n","30","127.0.0.1"]})
        } else {
            json!({"executable":"/bin/sleep","args":["30"]})
        }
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
        // A short-lived command can exit before the owner asks to stop it.
        let started = call("process_start", long_running_process()).await;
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
                long_running_process().as_object().unwrap().clone(),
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

    fn assert_portable_schema(tool_name: &str, path: &str, value: &Value) {
        let Some(object) = value.as_object() else {
            return;
        };
        for forbidden in ["$defs", "$ref", "$schema", "writeOnly", "readOnly", "title"] {
            assert!(
                !object.contains_key(forbidden),
                "{tool_name}:{path} unexpectedly contains {forbidden}: {value}"
            );
        }
        if let Some(format) = object.get("format").and_then(Value::as_str) {
            assert!(
                !is_non_standard_numeric_format(format),
                "{tool_name}:{path} contains non-standard numeric format {format}"
            );
        }
        if let Some(types) = object.get("type").and_then(Value::as_array) {
            assert!(
                types.len() != 2 || !types.iter().any(|entry| entry == "null"),
                "{tool_name}:{path} contains nullable type array: {value}"
            );
        }
        for combinator in ["anyOf", "oneOf"] {
            if let Some(branches) = object.get(combinator).and_then(Value::as_array) {
                assert!(
                    !(branches.len() == 2 && branches.iter().any(is_null_branch)),
                    "{tool_name}:{path} contains uncollapsed nullable {combinator}: {value}"
                );
                for (index, branch) in branches.iter().enumerate() {
                    assert_portable_schema(
                        tool_name,
                        &format!("{path}.{combinator}[{index}]"),
                        branch,
                    );
                }
            }
        }
        if object.get("type").and_then(Value::as_str) == Some("object") {
            assert!(
                object.get("properties").is_some_and(Value::is_object),
                "{tool_name}:{path} object schema is missing properties object: {value}"
            );
        }
        if let Some(properties) = object.get("properties").and_then(Value::as_object) {
            for (name, subschema) in properties {
                assert!(
                    subschema.is_object(),
                    "{tool_name}:{path}.properties.{name} must be an object schema, got {subschema}"
                );
                assert_portable_schema(tool_name, &format!("{path}.properties.{name}"), subschema);
            }
        }
        for key in [
            "items",
            "additionalProperties",
            "propertyNames",
            "contains",
            "not",
            "if",
            "then",
            "else",
        ] {
            if let Some(subschema) = object.get(key) {
                if subschema.is_object() {
                    assert_portable_schema(tool_name, &format!("{path}.{key}"), subschema);
                } else if let Some(list) = subschema.as_array() {
                    for (index, item) in list.iter().enumerate() {
                        assert_portable_schema(tool_name, &format!("{path}.{key}[{index}]"), item);
                    }
                }
            }
        }
        for key in ["prefixItems", "allOf"] {
            if let Some(list) = object.get(key).and_then(Value::as_array) {
                for (index, item) in list.iter().enumerate() {
                    assert_portable_schema(tool_name, &format!("{path}.{key}[{index}]"), item);
                }
            }
        }
    }

    #[test]
    fn all_published_tool_schemas_are_portable_and_exact() {
        for contract in catalog() {
            let name = contract.name.as_ref();
            let schema = Value::Object(contract.input_schema.as_ref().clone());
            assert_eq!(schema.get("type"), Some(&json!("object")), "{name}");
            assert_eq!(
                schema.get("additionalProperties"),
                Some(&json!(false)),
                "{name}"
            );
            assert_portable_schema(name, "$", &schema);
        }
        let db_query = catalog()
            .iter()
            .find(|contract| contract.name == "db_query")
            .unwrap();
        let filter_value = &db_query.input_schema["properties"]["filters"]["additionalProperties"];
        assert_eq!(
            filter_value["anyOf"].as_array().map(Vec::len),
            Some(5),
            "db_query Scalar union should stay intact: {filter_value}"
        );
    }

    #[tokio::test]
    async fn issue_309_tools_publish_exact_normalized_schemas_and_live_change_signals() -> Result<()>
    {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let store = Arc::new(Store::open(profile.path())?);
        optional_tools::set_enabled(&store, optional_tools::Provider::Browser, true)?;
        let workspace = store.register_workspace(project.path())?;
        let host = McpHost::new(
            WorkspaceFiles::open(workspace.clone())?,
            store.clone(),
            "desktop-mcp-http",
        );
        let tools = host.visible_tools();
        let schema_of = |name: &str| {
            Value::Object(
                tools
                    .iter()
                    .find(|tool| tool.name == name)
                    .unwrap_or_else(|| panic!("missing tool {name}"))
                    .input_schema
                    .as_ref()
                    .clone(),
            )
        };

        let dom_cdp = schema_of("dom_cdp");
        assert_eq!(dom_cdp["required"], json!(["workspaceId", "action"]));
        assert_eq!(
            dom_cdp["properties"]["action"],
            json!({ "type": "string", "enum": ["list_tabs", "query", "snapshot"] })
        );
        for name in [
            "dom_snapshot",
            "inspect_web_app",
            "browser_debug_context",
            "console_context",
            "network_context",
        ] {
            let page = schema_of(name);
            assert_eq!(
                page["required"],
                json!(["workspaceId", "tab_id", "origin"]),
                "{name}"
            );
            assert!(page["properties"].get("action").is_none(), "{name}");
            assert!(page["properties"].get("selector").is_none(), "{name}");
        }

        let process_logs = schema_of("process_logs");
        assert_eq!(process_logs["required"], json!(["processId"]));
        assert_eq!(
            process_logs["properties"]["maxLines"],
            json!({ "type": "integer", "minimum": 1, "maximum": 500 })
        );
        assert!(process_logs["properties"].get("tailLines").is_none());

        let health_schema = schema_of("health");
        assert_eq!(
            health_schema,
            json!({ "type": "object", "properties": {}, "additionalProperties": false })
        );

        let mcp_health = schema_of("mcp_health");
        assert_eq!(mcp_health["required"], json!(["workspaceId", "server"]));

        let health = host
            .invoke("health".to_owned(), Map::new())
            .await
            .structured_content
            .unwrap();
        assert_eq!(health["status"], "ok");
        assert_eq!(health["runtimeContract"], "native-v6");
        assert_eq!(health["listChangedSupported"], true);
        assert!(health["schemaRevision"].as_str().is_some_and(|rev| {
            rev.starts_with(&format!("native-v6:{}:", env!("CARGO_PKG_VERSION")))
        }));
        assert_eq!(
            health["publishedCatalog"]["publicationTarget"],
            "mcp.tools/list.inputSchema"
        );
        assert_eq!(
            health["publishedCatalog"]["catalogInputSchemaSha256"],
            health["catalogInputSchemaSha256"]
        );

        let without_listener = set_tool_availability(&store, "search_text", Some(false))?;
        assert_eq!(without_listener["mcpListChangedEmitted"], false);

        let updates = store.mcp_catalog.subscribe();
        let with_listener = set_tool_availability(&store, "search_text", None)?;
        assert_eq!(with_listener["mcpListChangedEmitted"], true);
        assert!(updates.has_changed().unwrap());
        Ok(())
    }
}
