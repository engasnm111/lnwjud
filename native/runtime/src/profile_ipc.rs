//! Authenticated loopback adapters for the process that owns the profile.

#![allow(clippy::items_after_test_module)]

mod desktop;
mod single_instance;

pub(crate) use desktop::DesktopBridge;
pub use single_instance::{
    DesktopInstanceGuard, DesktopInstanceOutcome, acquire_or_activate_desktop,
};

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Write},
    net::Ipv4Addr,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    middleware,
    routing::{get, post},
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ListToolsResult,
        PaginatedRequestParams, ServerConfig,
    },
    service::RequestContext,
    transport::stdio,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::{net::TcpListener, sync::Mutex as AsyncMutex, task::JoinHandle};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    Result, RuntimeError,
    files::WorkspaceFiles,
    host::{ACTIVE_WORKSPACES, ProfileHost, SELECTED_WORKSPACE},
    mcp::{McpHost, server_info, tool_error},
    mcp_http::{authorize, token_digest},
    profiles::is_regular,
    store::{Store, Workspace, is_project_path, parse_flag, setting_from, workspace_registrations},
};
use desktop::DesktopControl;

const RUNTIME_MARKER: &str = "profile-stdio-v1.json";
pub(crate) const STDIO_ACTOR: &str = "cli-mcp-stdio";
pub(crate) const STDIO_STRICT_ROOTS: &str = "stdio_strict_roots";
pub(crate) const STDIO_ALLOWED_ROOTS: &str = "stdio_allowed_roots";
pub(crate) const MAX_STDIO_ROOTS: usize = 64;
pub(crate) const MAX_STDIO_ROOT_BYTES: usize = 4096;
const MAX_REQUEST: usize = 256 * 1024;
const MAX_RESPONSE: usize = 32 * 1024 * 1024;
const PROFILE_CATALOG: &str = "__lnwjud_profile_catalog";
const MAX_ADAPTER_SESSIONS: usize = 64;
const ADAPTER_IDLE_TIMEOUT: Duration = Duration::from_secs(60 * 60);

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Marker {
    port: u16,
    credential: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Invocation {
    session: Uuid,
    name: String,
    arguments: Map<String, Value>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct OpenSession {
    workspace: Option<PathBuf>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SessionHandle {
    session: Uuid,
}

struct AdapterSession {
    requested: Option<PathBuf>,
    touched: Instant,
    host: (Workspace, McpHost),
}

struct RouterState {
    store: Arc<Store>,
    owner: Arc<File>,
    data: PathBuf,
    fixed_workspace: Option<Workspace>,
    sessions: Mutex<BTreeMap<Uuid, AdapterSession>>,
    desktop: Arc<DesktopControl>,
}

pub(crate) struct Broker {
    receipt: PathBuf,
    task: JoinHandle<()>,
    maintenance: JoinHandle<()>,
    #[cfg(windows)]
    job_maintenance: JoinHandle<()>,
    desktop: Arc<DesktopControl>,
}

impl Broker {
    pub(crate) async fn start(
        mut profile: ProfileHost,
        fixed_workspace: Option<Workspace>,
        accept_desktop: bool,
    ) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let token = Zeroizing::new(format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        ));
        let credential = seal_token(&token)?;
        let digest = token_digest(&token)?;
        let receipt = profile.data.join(RUNTIME_MARKER);
        let mut file = tempfile::NamedTempFile::new_in(&profile.data)?;
        let marker = Marker {
            port: listener.local_addr()?.port(),
            credential,
        };
        serde_json::to_writer(file.as_file_mut(), &marker)
            .map_err(|_| RuntimeError::Unavailable)?;
        file.as_file_mut().write_all(b"\n")?;
        file.as_file().sync_all()?;
        file.persist(&receipt).map_err(|error| error.error)?;

        profile.fixed_stdio_workspace = fixed_workspace
            .as_ref()
            .map(|workspace| workspace.id.clone());
        let state = RouterState {
            store: profile.state.clone(),
            owner: profile.owner.clone(),
            data: profile.data.clone(),
            fixed_workspace,
            sessions: Mutex::new(BTreeMap::new()),
            desktop: Arc::new(DesktopControl::new(profile)),
        };
        let desktop = state.desktop.clone();
        #[cfg(windows)]
        let job_store = state.store.clone();
        let mut app = Router::new()
            .route("/open", post(open_session))
            .route("/invoke", post(invoke))
            .route("/close", post(close_session))
            .route("/update-status", get(update_status))
            .layer(middleware::from_fn_with_state(digest, authorize));
        let desktop_handler = if accept_desktop {
            get(desktop::upgrade)
        } else {
            get(desktop::owner_occupied)
        };
        app = app.merge(
            Router::new()
                .route("/desktop", desktop_handler)
                .layer(middleware::from_fn_with_state(
                    digest,
                    desktop::authorize_peer,
                )),
        );
        let app = app
            .layer(DefaultBodyLimit::max(MAX_REQUEST))
            .with_state(Arc::new(state));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let maintenance = {
            let desktop = desktop.clone();
            let process_store = desktop.host.lock().await.state.clone();
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(5));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    interval.tick().await;
                    process_store.mcp_processes.refresh_all();
                    process_store.desktop_processes.refresh_all();
                    if let Ok(mut host) = desktop.host.try_lock() {
                        host.maintain_desktop_services().await;
                    }
                }
            })
        };
        #[cfg(windows)]
        let job_maintenance = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(15));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut cursor = String::new();
            loop {
                interval.tick().await;
                if *job_store.update_shutdown.borrow() {
                    break;
                }
                // Observe independently of the desktop request lock and MCP session.
                // Failed service queries retain the existing durable job fence.
                if let Ok(next) =
                    crate::windows_jobs::reconcile_terminal_jobs(&job_store, &cursor).await
                {
                    cursor = next;
                }
            }
        });
        Ok(Self {
            receipt,
            task,
            maintenance,
            #[cfg(windows)]
            job_maintenance,
            desktop,
        })
    }

    pub(crate) async fn stop(mut self) -> Result<()> {
        let _drained = self.desktop.wait_for_detach().await;
        self.maintenance.abort();
        let _ = (&mut self.maintenance).await;
        #[cfg(windows)]
        {
            self.job_maintenance.abort();
            let _ = (&mut self.job_maintenance).await;
        }
        let updating = self.desktop.host.lock().await.app_update_pending();
        if !updating {
            self.task.abort();
            let _ = (&mut self.task).await;
            return self.desktop.host.lock().await.close_desktop().await;
        }
        let (result, updating) = {
            let mut host = self.desktop.host.lock().await;
            let result = host.close_desktop().await;
            let updating = *host.state.update_shutdown.borrow();
            (result, updating)
        };
        // Same-profile STDIO adapters receive the authenticated shutdown signal
        // before their broker exits. No force-kill of unrelated programs.
        if updating {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        self.task.abort();
        let _ = (&mut self.task).await;
        result
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        self.maintenance.abort();
        #[cfg(windows)]
        self.job_maintenance.abort();
        self.task.abort();
        let _ = fs::remove_file(&self.receipt);
    }
}

async fn invoke(
    State(server): State<Arc<RouterState>>,
    Json(body): Json<Invocation>,
) -> std::result::Result<Json<CallToolResult>, StatusCode> {
    let host = tokio::task::spawn_blocking(move || {
        server
            .host(body.session)
            .map(|host| host.map(|host| (host, body.name, body.arguments)))
    })
    .await
    .unwrap_or(Err(RuntimeError::Unavailable));
    Ok(Json(match host {
        Ok(None) => return Err(StatusCode::GONE),
        Ok(Some((host, name, args))) if name == PROFILE_CATALOG && args.is_empty() => {
            CallToolResult::structured(serde_json::json!({ "tools": host.visible_tools() }))
        }
        Ok(Some((host, name, args))) => host.invoke(name, args).await,
        Err(error) => tool_error(error),
    }))
}

async fn update_status(State(server): State<Arc<RouterState>>) -> StatusCode {
    if *server.store.update_shutdown.borrow() {
        StatusCode::GONE
    } else {
        StatusCode::NO_CONTENT
    }
}

async fn open_session(
    State(server): State<Arc<RouterState>>,
    Json(body): Json<OpenSession>,
) -> std::result::Result<Json<SessionHandle>, StatusCode> {
    match tokio::task::spawn_blocking(move || server.open_session(body.workspace)).await {
        Ok(Ok(session)) => Ok(Json(SessionHandle { session })),
        Ok(Err(RuntimeError::Denied(_))) => Err(StatusCode::FORBIDDEN),
        Ok(Err(RuntimeError::Limit(_))) => Err(StatusCode::TOO_MANY_REQUESTS),
        _ => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}

async fn close_session(
    State(server): State<Arc<RouterState>>,
    Json(body): Json<SessionHandle>,
) -> StatusCode {
    match server.sessions.lock() {
        Ok(mut sessions) => {
            sessions.remove(&body.session);
            StatusCode::NO_CONTENT
        }
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

impl RouterState {
    fn select_workspace(&self, requested: Option<&Path>) -> Result<Workspace> {
        let scope = read_stdio_scope(&self.store)?;
        let workspace = match &self.fixed_workspace {
            Some(workspace)
                if requested.is_none_or(|path| path == workspace.real_root_path)
                    && scope_contains(scope.as_deref(), &workspace.real_root_path) =>
            {
                workspace.clone()
            }
            Some(_) => return Err(outside_stdio_scope()),
            None => stdio_active_workspace(&self.store, requested, scope.as_deref())?,
        };
        if workspace.real_root_path.starts_with(&self.data)
            || self.data.starts_with(&workspace.real_root_path)
        {
            return Err(not_active());
        }
        Ok(workspace)
    }

    fn new_host(&self, workspace: &Workspace) -> Result<McpHost> {
        Ok(McpHost::new(
            WorkspaceFiles::open(workspace.clone())?,
            self.store.clone(),
            STDIO_ACTOR,
        )
        .with_profile_owner(self.owner.clone()))
    }

    fn open_session(&self, requested: Option<PathBuf>) -> Result<Uuid> {
        if *self.store.update_shutdown.borrow() {
            return Err(RuntimeError::Unavailable);
        }
        let workspace = self.select_workspace(requested.as_deref())?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| RuntimeError::Unavailable)?;
        let now = Instant::now();
        sessions.retain(|_, session| {
            now.saturating_duration_since(session.touched) < ADAPTER_IDLE_TIMEOUT
        });
        if sessions.len() >= MAX_ADAPTER_SESSIONS {
            return Err(RuntimeError::Limit(
                "Too many active STDIO clients".to_owned(),
            ));
        }
        let handle = Uuid::new_v4();
        let host = self.new_host(&workspace)?;
        sessions.insert(
            handle,
            AdapterSession {
                requested,
                touched: now,
                host: (workspace, host),
            },
        );
        Ok(handle)
    }

    fn host(&self, id: Uuid) -> Result<Option<McpHost>> {
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| RuntimeError::Unavailable)?;
        let now = Instant::now();
        sessions.retain(|_, session| {
            now.saturating_duration_since(session.touched) < ADAPTER_IDLE_TIMEOUT
        });
        let Some(session) = sessions.get_mut(&id) else {
            return Ok(None);
        };
        session.touched = now;
        let workspace = self.select_workspace(session.requested.as_deref())?;
        if session.host.0 != workspace {
            // A switched Active Project must not inherit the previous continuation identity.
            session.host = (workspace.clone(), self.new_host(&workspace)?);
        }
        Ok(Some(session.host.1.clone()))
    }
}

pub(crate) fn active_workspace(store: &Store, requested: Option<&Path>) -> Result<Workspace> {
    active_workspaces(store)?
        .into_iter()
        .find(|workspace| requested.is_none_or(|path| path == workspace.real_root_path))
        .ok_or_else(not_active)
}

fn stdio_active_workspace(
    store: &Store,
    requested: Option<&Path>,
    allowed: Option<&[PathBuf]>,
) -> Result<Workspace> {
    active_workspaces(store)?
        .into_iter()
        .find(|workspace| {
            requested.is_none_or(|path| path == workspace.real_root_path)
                && scope_contains(allowed, &workspace.real_root_path)
        })
        .ok_or_else(|| {
            if allowed.is_some() {
                outside_stdio_scope()
            } else {
                not_active()
            }
        })
}

pub(crate) fn require_stdio_workspace_allowed(store: &Store, workspace_root: &Path) -> Result<()> {
    if scope_contains(read_stdio_scope(store)?.as_deref(), workspace_root) {
        Ok(())
    } else {
        Err(outside_stdio_scope())
    }
}

fn read_stdio_scope(store: &Store) -> Result<Option<Vec<PathBuf>>> {
    let (strict, configured): (Option<String>, Option<String>) = store.connection()?.query_row(
        "SELECT (SELECT value FROM settings WHERE key = ?1),
                (SELECT value FROM settings WHERE key = ?2)",
        (STDIO_STRICT_ROOTS, STDIO_ALLOWED_ROOTS),
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    match strict.as_deref().map(parse_flag) {
        None | Some(Some(false)) => return Ok(None),
        Some(Some(true)) => {}
        Some(None) => return Err(outside_stdio_scope()),
    }
    let configured = configured.as_deref().unwrap_or_default();
    let entries = configured
        .split([';', '\r', '\n'])
        .map(str::trim)
        .filter(|entry| !entry.is_empty());
    let mut roots = Vec::new();
    for (index, entry) in entries.enumerate() {
        if index >= MAX_STDIO_ROOTS {
            return Err(outside_stdio_scope());
        }
        let path = Path::new(entry);
        if entry.len() <= MAX_STDIO_ROOT_BYTES
            && path.is_absolute()
            && !path.components().any(|part| part == Component::ParentDir)
            && let Ok(resolved) = dunce::canonicalize(path)
            && dunce::simplified(path) == resolved
            && resolved.is_dir()
        {
            roots.push(resolved);
        }
    }
    Ok(Some(roots))
}

fn scope_contains(allowed: Option<&[PathBuf]>, workspace_root: &Path) -> bool {
    let Some(allowed) = allowed else {
        return true;
    };
    dunce::canonicalize(workspace_root).is_ok_and(|resolved| {
        resolved == dunce::simplified(workspace_root)
            && allowed.iter().any(|root| resolved.starts_with(root))
    })
}

fn outside_stdio_scope() -> RuntimeError {
    RuntimeError::Denied("The STDIO project is outside its configured allowed roots".to_owned())
}

pub(crate) fn active_workspaces(store: &Store) -> Result<Vec<Workspace>> {
    let connection = store.connection()?;
    let mut active: Vec<String> = setting_from(&connection, ACTIVE_WORKSPACES)?
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_default();
    if let Some(primary) = setting_from(&connection, SELECTED_WORKSPACE)?
        && let Some(index) = active.iter().position(|id| id == &primary)
    {
        active.remove(index);
        active.insert(0, primary);
    }
    let mut registered: std::collections::HashMap<_, _> = workspace_registrations(&connection)?
        .into_iter()
        .filter(|entry| entry.archived_at.is_none())
        .map(|entry| entry.workspace)
        .filter(|workspace| is_project_path(&workspace.real_root_path, store.profile_dir()))
        .map(|workspace| (workspace.id.clone(), workspace))
        .collect();
    Ok(active
        .into_iter()
        .filter_map(|id| registered.remove(&id))
        .collect())
}

fn not_active() -> RuntimeError {
    RuntimeError::Denied("The STDIO connector must use a registered Active Project".to_owned())
}

#[derive(Clone)]
struct Adapter {
    workspace: Option<PathBuf>,
    endpoint: String,
    key: Arc<Zeroizing<String>>,
    client: reqwest::Client,
    session: Arc<AsyncMutex<Option<Uuid>>>,
}

impl Adapter {
    async fn open(profile: &Path, workspace: Option<PathBuf>) -> Result<Self> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_millis(500))
            .timeout(Duration::from_secs(15))
            .build()?;
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let marker = read_marker(&profile.join(RUNTIME_MARKER));
            if let Ok(Marker { port, credential }) = marker {
                let key = unseal_token(&credential)?;
                token_digest(&key)?;
                let adapter = Self {
                    workspace: workspace.clone(),
                    endpoint: format!("http://127.0.0.1:{port}"),
                    key: Arc::new(key),
                    client: client.clone(),
                    session: Arc::new(AsyncMutex::new(None)),
                };
                match adapter.create_session().await {
                    Ok(handle) => {
                        *adapter.session.lock().await = Some(handle);
                        return Ok(adapter);
                    }
                    Err(error @ (RuntimeError::Denied(_) | RuntimeError::Limit(_))) => {
                        return Err(error);
                    }
                    Err(_) => {}
                }
            }
            if Instant::now() >= deadline {
                return Err(RuntimeError::Conflict(
                    "The native profile owner could not be reached".to_owned(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn post(
        &self,
        path: &str,
        body: &impl Serialize,
        deadline: Duration,
    ) -> Result<reqwest::RequestBuilder> {
        let body = serde_json::to_vec(body).map_err(|_| RuntimeError::Unavailable)?;
        if body.len() > MAX_REQUEST {
            return Err(RuntimeError::Limit(
                "STDIO request exceeds the profile limit".to_owned(),
            ));
        }
        Ok(self
            .client
            .post(format!("{}{path}", self.endpoint))
            .timeout(deadline)
            .bearer_auth(self.key.as_str())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body))
    }

    async fn create_session(&self) -> Result<Uuid> {
        let request = OpenSession {
            workspace: self.workspace.clone(),
        };
        let mut result = self
            .post("/open", &request, Duration::from_secs(2))?
            .send()
            .await?;
        match result.status() {
            StatusCode::FORBIDDEN => return Err(outside_stdio_scope()),
            StatusCode::TOO_MANY_REQUESTS => {
                return Err(RuntimeError::Limit(
                    "Too many active STDIO clients".to_owned(),
                ));
            }
            StatusCode::OK => {}
            _ => return Err(RuntimeError::Unavailable),
        }
        let body = read_reply(&mut result, 4096).await?;
        let handle: SessionHandle =
            serde_json::from_slice(&body).map_err(|_| RuntimeError::Unavailable)?;
        Ok(handle.session)
    }

    async fn refresh_session(&self, expired: Uuid) -> Result<Uuid> {
        let mut current = self.session.lock().await;
        if *current == Some(expired) {
            *current = Some(self.create_session().await?);
        }
        current.ok_or(RuntimeError::Unavailable)
    }

    async fn update_requested(&self) -> bool {
        self.client
            .get(format!("{}/update-status", self.endpoint))
            .bearer_auth(self.key.as_str())
            .timeout(Duration::from_secs(1))
            .send()
            .await
            .is_ok_and(|response| response.status() == StatusCode::GONE)
    }

    async fn await_update_shutdown(&self) {
        loop {
            if self.update_requested().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    async fn close(&self) {
        let session = self.session.lock().await.take();
        if let Some(session) = session
            && let Ok(request) =
                self.post("/close", &SessionHandle { session }, Duration::from_secs(2))
        {
            let _ = request.send().await;
        }
    }

    async fn call(&self, name: String, arguments: Map<String, Value>) -> Result<CallToolResult> {
        let deadline = if name == "codex_run" {
            Duration::from_secs(50)
        } else {
            Duration::from_secs(15)
        };
        let session = self.session.lock().await.ok_or(RuntimeError::Unavailable)?;
        let mut invocation = Invocation {
            session,
            name,
            arguments,
        };
        let mut result = self.post("/invoke", &invocation, deadline)?.send().await?;
        if result.status() == StatusCode::GONE {
            // The broker returns 410 before dispatch when the handle has expired.
            invocation.session = self.refresh_session(session).await?;
            result = self.post("/invoke", &invocation, deadline)?.send().await?;
        }
        let mut result = result.error_for_status()?;
        let output = read_reply(&mut result, MAX_RESPONSE).await?;
        serde_json::from_slice(&output).map_err(|_| RuntimeError::Unavailable)
    }
}

async fn read_reply(result: &mut reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    while let Some(chunk) = result.chunk().await? {
        if output.len().saturating_add(chunk.len()) > limit {
            return Err(RuntimeError::Limit(
                "STDIO reply exceeds the profile limit".to_owned(),
            ));
        }
        output.extend_from_slice(&chunk);
    }
    Ok(output)
}

impl ServerHandler for Adapter {
    fn get_info(&self) -> ServerConfig {
        server_info()
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, ErrorData> {
        let reply = self
            .call(PROFILE_CATALOG.to_owned(), Map::new())
            .await
            .map_err(|_| {
                ErrorData::internal_error("The native profile owner is unavailable", None)
            })?;
        let content = reply
            .structured_content
            .filter(|_| !reply.is_error.unwrap_or(false))
            .ok_or_else(|| {
                ErrorData::internal_error("The workspace catalog is unavailable", None)
            })?;
        serde_json::from_value(content).map_err(|_| {
            ErrorData::internal_error("The workspace catalog could not be decoded", None)
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, ErrorData> {
        let result = self
            .call(
                request.name.into_owned(),
                request.arguments.unwrap_or_default(),
            )
            .await
            .unwrap_or_else(tool_error);
        Ok(result.into())
    }
}

#[cfg(test)]
mod adapter_tests {
    use super::*;
    use crate::store::write_setting;

    #[tokio::test]
    async fn update_shutdown_is_authenticated_and_scoped_to_its_owner() -> Result<()> {
        let data = tempfile::tempdir()?;
        let workspace = tempfile::tempdir()?;
        let profile = ProfileHost::open(data.path())?;
        let workspace = profile.state.register_workspace(workspace.path())?;
        write_setting(
            &*profile.state.connection()?,
            ACTIVE_WORKSPACES,
            &serde_json::json!([workspace.id]).to_string(),
        )?;
        let owner = Broker::start(profile, None, false).await?;
        let adapter = Adapter::open(data.path(), None).await?;
        assert!(!adapter.update_requested().await);
        let unauthenticated = adapter
            .client
            .get(format!("{}/update-status", adapter.endpoint))
            .send()
            .await?;
        assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
        let (reply, _) = owner
            .desktop
            .host
            .lock()
            .await
            .desktop_request(crate::host::DesktopRequest::PrepareAppUpdate { request_id: 1 })
            .await;
        assert_eq!(reply["value"], true);
        let closed = tokio::spawn(owner.stop());
        tokio::time::timeout(Duration::from_secs(5), adapter.await_update_shutdown())
            .await
            .map_err(|_| {
                RuntimeError::Conflict("Adapter did not receive the update shutdown signal".into())
            })?;
        adapter.close().await;
        closed.await.map_err(|_| RuntimeError::Unavailable)??;
        Ok(())
    }

    #[tokio::test]
    async fn attached_desktop_requires_owner_shutdown_receipt_for_update() -> Result<()> {
        let data = tempfile::tempdir()?;
        let workspace = tempfile::tempdir()?;
        let profile = ProfileHost::open(data.path())?;
        let workspace = profile.state.register_workspace(workspace.path())?;
        write_setting(
            &*profile.state.connection()?,
            ACTIVE_WORKSPACES,
            &serde_json::json!([workspace.id]).to_string(),
        )?;
        let owner = Broker::start(profile, None, true).await?;
        let adapter = Adapter::open(data.path(), None).await?;
        let mut bridge = desktop::DesktopBridge::new(data.path());
        let bytes = br#"{"command":"prepareAppUpdate","requestId":1}"#;
        let (reply, _) = bridge
            .request(crate::host::DesktopRequest::decode(bytes)?, bytes)
            .await?;
        assert_eq!(reply["value"], true);
        assert!(!adapter.update_requested().await);
        // The local bridge must await the owner's verified clean shutdown.
        bridge.close().await?;
        assert!(adapter.update_requested().await);
        adapter.close().await;
        owner.stop().await?;
        Ok(())
    }

    #[tokio::test]
    async fn authenticated_adapters_receive_independent_sessions_and_close_one_at_a_time()
    -> Result<()> {
        let data = tempfile::tempdir()?;
        let workspace = tempfile::tempdir()?;
        let profile = ProfileHost::open(data.path())?;
        let workspace = profile.state.register_workspace(workspace.path())?;
        {
            let database = profile.state.connection()?;
            write_setting(
                &database,
                ACTIVE_WORKSPACES,
                &serde_json::json!([workspace.id]).to_string(),
            )?;
        }
        let owner = Broker::start(profile, None, false).await?;
        let first = Adapter::open(data.path(), None).await?;
        let second = Adapter::open(data.path(), None).await?;
        let first_id = first
            .session
            .lock()
            .await
            .ok_or(RuntimeError::Unavailable)?;
        let second_id = second
            .session
            .lock()
            .await
            .ok_or(RuntimeError::Unavailable)?;
        assert_ne!(first_id, second_id);

        first.close().await;
        let expired = first
            .post(
                "/invoke",
                &Invocation {
                    session: first_id,
                    name: "workspace_list".to_owned(),
                    arguments: Map::new(),
                },
                Duration::from_secs(2),
            )?
            .send()
            .await?;
        assert_eq!(expired.status(), StatusCode::GONE);
        let live = second.call("workspace_list".to_owned(), Map::new()).await?;
        assert!(!live.is_error.unwrap_or(false));
        assert_eq!(second.session.lock().await.as_ref(), Some(&second_id));
        second.close().await;
        owner.stop().await
    }
}

pub async fn serve_stdio(
    profile: &Path,
    workspace: Option<&Path>,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let requested = workspace.map(dunce::canonicalize).transpose()?;
    match ProfileHost::open(profile) {
        Ok(profile) => {
            let workspace = match &requested {
                Some(root) => {
                    if root.parent().is_none()
                        || root.starts_with(&profile.data)
                        || profile.data.starts_with(root)
                    {
                        return Err(not_active().into());
                    }
                    require_stdio_workspace_allowed(&profile.state, root)?;
                    profile.state.register_workspace(root)?
                }
                None => stdio_active_workspace(
                    &profile.state,
                    None,
                    read_stdio_scope(&profile.state)?.as_deref(),
                )?,
            };
            let fixed = requested.as_ref().map(|_| workspace.clone());
            let host = McpHost::new(
                WorkspaceFiles::open(workspace.clone())?,
                profile.state.clone(),
                STDIO_ACTOR,
            )
            .with_profile_owner(profile.owner.clone());
            let host = if fixed.is_none() {
                host.with_active_project_only()
            } else {
                host
            };
            let mut shutdown = profile.state.update_shutdown.subscribe();
            let broker = Broker::start(profile, fixed, true).await?;
            let result: std::result::Result<(), Box<dyn std::error::Error>> =
                match host.serve(stdio()).await {
                    Ok(service) => {
                        let cancellation = service.cancellation_token();
                        let monitor = tokio::spawn(async move {
                            if shutdown.wait_for(|requested| *requested).await.is_ok() {
                                cancellation.cancel();
                            }
                        });
                        let result = service.waiting().await.map(|_| ()).map_err(Into::into);
                        monitor.abort();
                        result
                    }
                    Err(error) => Err(error.into()),
                };
            let closed = broker.stop().await;
            result?;
            closed?;
        }
        Err(RuntimeError::ProfileLocked) => {
            let adapter = Adapter::open(profile, requested).await?;
            let result: std::result::Result<(), Box<dyn std::error::Error>> =
                match adapter.clone().serve(stdio()).await {
                    Ok(service) => {
                        let cancellation = service.cancellation_token();
                        let shutdown = adapter.clone();
                        let monitor = tokio::spawn(async move {
                            shutdown.await_update_shutdown().await;
                            cancellation.cancel();
                        });
                        let result = service.waiting().await.map(|_| ()).map_err(Into::into);
                        monitor.abort();
                        result
                    }
                    Err(error) => Err(error.into()),
                };
            adapter.close().await;
            result?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn read_marker(path: &Path) -> Result<Marker> {
    const LIMIT: u64 = 4096;
    let metadata = fs::symlink_metadata(path)?;
    if !is_regular(&metadata) || metadata.len() > LIMIT {
        return Err(RuntimeError::Unavailable);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // Only the current user's local adapters may read this receipt.
        if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0 {
            return Err(RuntimeError::Unavailable);
        }
    }
    let mut bytes = Zeroizing::new(Vec::new());
    File::open(path)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(RuntimeError::Unavailable);
    }
    serde_json::from_slice(&bytes).map_err(|_| RuntimeError::Unavailable)
}

#[cfg(windows)]
fn seal_token(token: &str) -> Result<String> {
    crate::windows_secrets::seal(crate::windows_secrets::Purpose::ProfileIpc, token)
}

#[cfg(windows)]
fn unseal_token(credential: &str) -> Result<Zeroizing<String>> {
    crate::windows_secrets::unseal(crate::windows_secrets::Purpose::ProfileIpc, credential)
}

#[cfg(unix)]
fn seal_token(token: &str) -> Result<String> {
    Ok(token.to_owned())
}

#[cfg(unix)]
fn unseal_token(credential: &str) -> Result<Zeroizing<String>> {
    Ok(Zeroizing::new(credential.to_owned()))
}
