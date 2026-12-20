//! Authenticated loopback adapters for the process that owns the profile.

#![allow(clippy::items_after_test_module)]

mod desktop;
mod single_instance;

pub use crate::file_checkpoints::encrypted_recovery_id;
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
use tokio::{
    net::TcpListener,
    sync::{Mutex as AsyncMutex, watch},
    task::JoinHandle,
};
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

pub(crate) const RUNTIME_MARKER: &str = "profile-stdio-v1.json";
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
/// How long `serve_stdio` keeps pairing the profile owner and the published
/// adapter before it gives up, and how long it waits between attempts. A window
/// covers a Desktop stopping for an update and its replacement taking the
/// profile, which neither branch alone can reach.
const STDIO_ATTACH_WINDOW: Duration = Duration::from_secs(20);
const STDIO_ATTACH_RETRY: Duration = Duration::from_millis(100);
/// Refusal reasons the broker reports in its `/open` body.
const REASON_NOT_ACTIVE: &str = "not_active";
const REASON_OUTSIDE_SCOPE: &str = "outside_stdio_scope";
const REASON_TOO_MANY: &str = "too_many_clients";
const REASON_UNAVAILABLE: &str = "unavailable";
const NOT_ACTIVE_MESSAGE: &str = "The STDIO connector must use a registered Active Project";
const OUTSIDE_SCOPE_MESSAGE: &str = "The STDIO project is outside its configured allowed roots";
/// How long a stopping broker waits for its Desktop session to detach and for
/// the loopback listener to finish before it aborts them.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
/// Extra time an `/invoke` may take beyond the tool's own `timeoutMs` before the
/// adapter gives up on the broker.
const INVOKE_BUFFER: Duration = Duration::from_secs(60);
/// Deadline for a tool that does not name its own `timeoutMs`. The old adapter
/// capped every call at 15s, which killed `dev_*` and `shell` long before their
/// own limits (15m and 4h) could apply.
const DEFAULT_INVOKE_MS: u64 = 600_000;
/// The largest `timeoutMs` any tool accepts (`shell`), so the deadline cannot
/// grow past a legitimate call.
const MAX_INVOKE_MS: u64 = 14_400_000;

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

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct OpenSessionError {
    error: String,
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
    sessions: Arc<Mutex<BTreeMap<Uuid, AdapterSession>>>,
    desktop: Arc<DesktopControl>,
}

pub(crate) struct Broker {
    receipt: PathBuf,
    task: JoinHandle<()>,
    maintenance: JoinHandle<()>,
    #[cfg(windows)]
    job_maintenance: JoinHandle<()>,
    desktop: Arc<DesktopControl>,
    sessions: Arc<Mutex<BTreeMap<Uuid, AdapterSession>>>,
    http_shutdown: watch::Sender<bool>,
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
        let sessions = Arc::new(Mutex::new(BTreeMap::new()));
        let state = RouterState {
            store: profile.state.clone(),
            owner: profile.owner.clone(),
            data: profile.data.clone(),
            fixed_workspace,
            sessions: Arc::clone(&sessions),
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
        app = app.merge(Router::new().route("/desktop", desktop_handler).layer(
            middleware::from_fn_with_state(digest, desktop::authorize_peer),
        ));
        let app = app
            .layer(DefaultBodyLimit::max(MAX_REQUEST))
            .with_state(Arc::new(state));
        let (http_shutdown, mut stop) = watch::channel(false);
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = stop.wait_for(|shutdown| *shutdown).await;
                })
                .await;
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
                    let work = if let Ok(mut host) = desktop.host.try_lock() {
                        host.maintain_desktop_services().await
                    } else {
                        None
                    };
                    // Run the authorized start without the desktop lock so the
                    // UI, status calls and stop stay responsive during the
                    // provider readiness wait.
                    if let Some(work) = work {
                        work.run_automatic().await;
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
            sessions,
            http_shutdown,
        })
    }

    pub(crate) async fn stop(mut self) -> Result<()> {
        // An attached Desktop window keeps the session permit for as long as its
        // websocket lives, and an idle window answers every keepalive, so waiting
        // for it to leave on its own blocks forever. Ask it to detach first.
        self.desktop.signal_detach();
        let _detached = self.desktop.wait_for_detach().await;
        self.maintenance.abort();
        let _ = (&mut self.maintenance).await;
        #[cfg(windows)]
        {
            self.job_maintenance.abort();
            let _ = (&mut self.job_maintenance).await;
        }
        // Axum connection tasks can release the graceful-shutdown signal
        // before dropping their RouterState. Keep our own reference to the
        // profile lock and wait for all actual owners to drain, rather than
        // promising that a completed listener task means the file is closed.
        let mut owner = self.desktop.host.lock().await.owner.clone();
        let updating = self.desktop.host.lock().await.app_update_pending();
        let result = if !updating {
            let _ = self.close_http().await;
            self.desktop.host.lock().await.close_desktop().await
        } else {
            let (result, updating) = {
                let mut host = self.desktop.host.lock().await;
                let result = host.close_desktop().await;
                let updating = *host.state.update_shutdown.borrow();
                (result, updating)
            };
            // Same-profile STDIO adapters receive the authenticated shutdown
            // signal before their broker exits.
            if updating {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            let _ = self.close_http().await;
            result
        };
        drop(self);
        result?;
        let deadline = tokio::time::Instant::now() + SHUTDOWN_GRACE;
        loop {
            match Arc::try_unwrap(owner) {
                Ok(lock) => {
                    // On Unix a concurrent child can inherit the descriptor until
                    // exec. Closing our copy alone then leaves the profile locked.
                    // Only the last real owner may release the shared file lock.
                    #[cfg(unix)]
                    lock.unlock()?;
                    drop(lock);
                    return Ok(());
                }
                Err(retained) => owner = retained,
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(RuntimeError::Conflict(
                    "Profile shutdown is incomplete: an existing operation still owns the profile"
                        .to_owned(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Keeps serving an attached Desktop window after its stdio client leaves.
    ///
    /// The stdio client's disconnect ends its MCP transport, not the profile.
    /// An attached window still uses this owner, so stopping here detached it,
    /// removed `profile-stdio-v1.json` and closed the listener while the panel
    /// was mid-session. `stop()` still detaches on its own path, because an
    /// authorized update or an explicit shutdown must not wait for a window.
    pub(crate) async fn wait_for_handover(&self, shutdown: &mut watch::Receiver<bool>) {
        if *shutdown.borrow() {
            return;
        }
        tokio::select! {
            () = self.desktop.wait_for_session_release() => {}
            _ = shutdown.wait_for(|requested| *requested) => {}
        }
    }

    /// Release the loopback listener and every adapter session.
    ///
    /// `profile-host.lock` is what a relaunch, an update worker or a Portable
    /// import waits on, and this broker holds it through `RouterState::owner`
    /// until its task ends — so the task is awaited (bounded) instead of left
    /// to abort on drop, which used to keep the lock until the process exited.
    async fn close_http(&mut self) -> std::result::Result<(), ()> {
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.clear();
        }
        self.http_shutdown.send_replace(true);
        if tokio::time::timeout(SHUTDOWN_GRACE, &mut self.task)
            .await
            .is_err()
        {
            self.task.abort();
            let _ = (&mut self.task).await;
        }
        Ok(())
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
            let tools = host.visible_tools();
            host.record_catalog_served(&tools, None);
            CallToolResult::structured(serde_json::json!({ "tools": tools }))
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
) -> std::result::Result<Json<SessionHandle>, (StatusCode, Json<OpenSessionError>)> {
    match tokio::task::spawn_blocking(move || server.open_session(body.workspace)).await {
        Ok(Ok(session)) => Ok(Json(SessionHandle { session })),
        Ok(Err(error)) => Err(refusal(&error)),
        Err(_) => Err(refusal(&RuntimeError::Unavailable)),
    }
}

/// Classifies a refused `/open` for the client.
///
/// A bare 403 told every caller "outside the configured roots", so a client
/// whose profile simply had no Active Project retried the wrong remedy. The
/// body names the reason; the status stays a 403 for the denial cases.
fn refusal(error: &RuntimeError) -> (StatusCode, Json<OpenSessionError>) {
    let (status, reason) = match error {
        RuntimeError::Denied(message) if message == NOT_ACTIVE_MESSAGE => {
            (StatusCode::FORBIDDEN, REASON_NOT_ACTIVE)
        }
        RuntimeError::Denied(_) => (StatusCode::FORBIDDEN, REASON_OUTSIDE_SCOPE),
        RuntimeError::Limit(_) => (StatusCode::TOO_MANY_REQUESTS, REASON_TOO_MANY),
        _ => (StatusCode::SERVICE_UNAVAILABLE, REASON_UNAVAILABLE),
    };
    (
        status,
        Json(OpenSessionError {
            error: reason.to_owned(),
        }),
    )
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
    RuntimeError::Denied(OUTSIDE_SCOPE_MESSAGE.to_owned())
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
    RuntimeError::Denied(NOT_ACTIVE_MESSAGE.to_owned())
}

/// The owner published by `profile-stdio-v1.json`.
struct Owner {
    endpoint: String,
    key: Zeroizing<String>,
}

#[derive(Clone)]
struct Adapter {
    /// Profile data directory that holds the published receipt, re-read when
    /// the owner behind the current endpoint goes away.
    profile: PathBuf,
    workspace: Option<PathBuf>,
    client: reqwest::Client,
    owner: Arc<AsyncMutex<Owner>>,
    session: Arc<AsyncMutex<Option<Uuid>>>,
}

impl Adapter {
    async fn open(profile: &Path, workspace: Option<PathBuf>) -> Result<Self> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_millis(500))
            .build()?;
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            // A receipt that is missing, half written or sealed by a process
            // that is already gone is transient: the replacement owner
            // publishes a new one, so keep looking instead of failing.
            let owner = Self::read_owner(profile);
            if let Ok(owner) = owner {
                let adapter = Self {
                    profile: profile.to_path_buf(),
                    workspace: workspace.clone(),
                    client: client.clone(),
                    owner: Arc::new(AsyncMutex::new(owner)),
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

    fn read_owner(profile: &Path) -> Result<Owner> {
        let Marker { port, credential } = read_marker(&profile.join(RUNTIME_MARKER))?;
        let key = unseal_token(&credential)?;
        token_digest(&key)?;
        Ok(Owner {
            endpoint: format!("http://127.0.0.1:{port}"),
            key,
        })
    }

    /// Follows a restarted owner, reporting whether one replaced the receipt.
    ///
    /// Every restart publishes a new port and credential, so the endpoint this
    /// adapter opened with is dead. Re-reading the receipt keeps a live MCP
    /// stdio connection working across an update or a crash instead of
    /// returning a connect error for the rest of its life.
    ///
    /// The receipt is the fact that decides the retry, not the transport error:
    /// whether a just-closed loopback port reports `ConnectionRefused` or a
    /// connect `TimedOut` depends on the OS and on timing, while an unchanged
    /// receipt proves the owner is the same process — and a request it may
    /// still answer must not be sent a second time.
    async fn follow_replacement(&self) -> bool {
        let Ok(published) = Self::read_owner(&self.profile) else {
            return false;
        };
        let mut owner = self.owner.lock().await;
        if published.endpoint == owner.endpoint && published.key.as_str() == owner.key.as_str() {
            return false;
        }
        *owner = published;
        true
    }

    async fn post(
        &self,
        path: &str,
        body: &impl Serialize,
        deadline: Duration,
    ) -> Result<reqwest::Response> {
        let body = serde_json::to_vec(body).map_err(|_| RuntimeError::Unavailable)?;
        if body.len() > MAX_REQUEST {
            return Err(RuntimeError::Limit(
                "STDIO request exceeds the profile limit".to_owned(),
            ));
        }
        let sent = {
            let owner = self.owner.lock().await;
            post_request(&self.client, &owner, path, &body, deadline)
                .send()
                .await
        };
        let error = match sent {
            Ok(response) => return Ok(response),
            Err(error) => RuntimeError::from(error),
        };
        if !self.follow_replacement().await {
            return Err(error);
        }
        let owner = self.owner.lock().await;
        post_request(&self.client, &owner, path, &body, deadline)
            .send()
            .await
            .map_err(Into::into)
    }

    async fn create_session(&self) -> Result<Uuid> {
        let request = OpenSession {
            workspace: self.workspace.clone(),
        };
        let mut result = self.post("/open", &request, Duration::from_secs(2)).await?;
        match result.status() {
            StatusCode::FORBIDDEN => return Err(open_refusal(&mut result).await),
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
        let owner = self.owner.lock().await;
        self.client
            .get(format!("{}/update-status", owner.endpoint))
            .bearer_auth(owner.key.as_str())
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
        if let Some(session) = session {
            // `post` already delivers the request; the reply carries no data.
            let _sent = self
                .post("/close", &SessionHandle { session }, Duration::from_secs(2))
                .await;
        }
    }

    async fn call(&self, name: String, arguments: Map<String, Value>) -> Result<CallToolResult> {
        let deadline = invoke_timeout(&arguments);
        let session = self.session.lock().await.ok_or(RuntimeError::Unavailable)?;
        let mut invocation = Invocation {
            session,
            name,
            arguments,
        };
        let mut result = self.post("/invoke", &invocation, deadline).await?;
        if result.status() == StatusCode::GONE {
            // The broker returns 410 before dispatch when the handle has expired.
            invocation.session = self.refresh_session(session).await?;
            result = self.post("/invoke", &invocation, deadline).await?;
        }
        let mut result = result.error_for_status()?;
        let output = read_reply(&mut result, MAX_RESPONSE).await?;
        serde_json::from_slice(&output).map_err(|_| RuntimeError::Unavailable)
    }
}

fn post_request(
    client: &reqwest::Client,
    owner: &Owner,
    path: &str,
    body: &[u8],
    deadline: Duration,
) -> reqwest::RequestBuilder {
    client
        .post(format!("{}{path}", owner.endpoint))
        .timeout(deadline)
        .bearer_auth(owner.key.as_str())
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_vec())
}

/// Turns the broker's refusal body back into the error the caller acts on.
async fn open_refusal(result: &mut reqwest::Response) -> RuntimeError {
    let reason = read_reply(result, 4096)
        .await
        .ok()
        .and_then(|body| serde_json::from_slice::<OpenSessionError>(&body).ok())
        .map(|error| error.error);
    match reason.as_deref() {
        Some(REASON_NOT_ACTIVE) => not_active(),
        _ => outside_stdio_scope(),
    }
}

/// Deadline for one `/invoke`, derived from the tool's own `timeoutMs`.
///
/// The broker runs the tool with its declared limit, so the client deadline has
/// to outlive that limit plus a buffer; a fixed client cap turned any long
/// `shell` or `dev_*` call into an adapter-side `Unavailable` while the broker
/// kept working. A caller cannot buy an unbounded wait: the request is clamped
/// to the largest `timeoutMs` any tool accepts.
fn invoke_timeout(arguments: &Map<String, Value>) -> Duration {
    let requested = arguments
        .get("timeoutMs")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_INVOKE_MS)
        .clamp(1_000, MAX_INVOKE_MS);
    Duration::from_millis(requested) + INVOKE_BUFFER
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

    /// The old client set one 15s cap for every `/invoke`, so a `shell` call
    /// allowed 4h by the broker was aborted by the adapter while the owner kept
    /// running it. The deadline now follows the tool's own limit and only a
    /// missing or absurd `timeoutMs` falls back to the shared bounds.
    #[test]
    fn the_invoke_deadline_follows_the_tool_timeout_instead_of_a_fixed_cap() {
        let mut arguments = Map::new();
        assert_eq!(invoke_timeout(&arguments), Duration::from_secs(660));
        arguments.insert("timeoutMs".to_owned(), Value::from(50_000));
        assert_eq!(invoke_timeout(&arguments), Duration::from_secs(110));
        arguments.insert("timeoutMs".to_owned(), Value::from(1_800_000u64));
        assert_eq!(invoke_timeout(&arguments), Duration::from_secs(1_860));
        arguments.insert("timeoutMs".to_owned(), Value::from(u64::MAX));
        assert_eq!(invoke_timeout(&arguments), Duration::from_secs(14_460));
        arguments.insert("timeoutMs".to_owned(), Value::from(0));
        assert_eq!(invoke_timeout(&arguments), Duration::from_secs(61));
        arguments.insert("timeoutMs".to_owned(), Value::from("soon"));
        assert_eq!(invoke_timeout(&arguments), Duration::from_secs(660));
    }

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
        let endpoint = {
            let owner = adapter.owner.lock().await;
            owner.endpoint.clone()
        };
        let unauthenticated = adapter
            .client
            .get(format!("{endpoint}/update-status"))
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

    /// An idle Desktop window answers every keepalive, so its websocket never
    /// closes by itself. `Broker::stop()` used to wait on that session permit
    /// forever, which kept `profile-host.lock` held and made the relaunch that
    /// follows an in-app update fail with `ProfileLocked`.
    #[tokio::test]
    async fn stopping_the_owner_detaches_a_live_desktop_client() -> Result<()> {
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
        let mut bridge = desktop::DesktopBridge::new(data.path());
        let bytes = br#"{"command":"snapshot","requestId":1}"#;
        let (reply, _) = bridge
            .request(crate::host::DesktopRequest::decode(bytes)?, bytes)
            .await?;
        assert!(reply["value"]["version"].as_str().is_some());
        // Keep the bridge alive: its session stays claimed while `stop` runs.
        let stopped = tokio::time::timeout(Duration::from_secs(10), owner.stop()).await;
        assert!(
            matches!(stopped, Ok(Ok(()))),
            "the owner did not stop with a live Desktop client attached"
        );
        assert!(
            ProfileHost::open(data.path()).is_ok(),
            "the profile lock outlived the broker"
        );
        drop(bridge);
        Ok(())
    }

    /// Opens an owner with one registered workspace, attaches a live Desktop
    /// bridge, and returns the update-shutdown receiver the handover watches.
    async fn owner_with_attached_desktop<'a>(
        data: &'a Path,
        workspace: &Path,
    ) -> Result<(Broker, desktop::DesktopBridge<'a>, watch::Receiver<bool>)> {
        let profile = ProfileHost::open(data)?;
        let workspace = profile.state.register_workspace(workspace)?;
        write_setting(
            &*profile.state.connection()?,
            ACTIVE_WORKSPACES,
            &serde_json::json!([workspace.id]).to_string(),
        )?;
        let shutdown = profile.state.update_shutdown.subscribe();
        let owner = Broker::start(profile, None, true).await?;
        let mut bridge = desktop::DesktopBridge::new(data);
        let bytes = br#"{"command":"snapshot","requestId":1}"#;
        let (reply, _) = bridge
            .request(crate::host::DesktopRequest::decode(bytes)?, bytes)
            .await?;
        assert!(
            reply["value"]["version"].as_str().is_some(),
            "the Desktop bridge did not attach"
        );
        Ok((owner, bridge, shutdown))
    }

    /// The stdio client's disconnect hands the profile to its attached Desktop
    /// window instead of stopping it. `serve_owned` used to call `stop()` here,
    /// which detached the window, removed the marker and closed the listener
    /// while the panel was still using that same owner.
    #[tokio::test]
    async fn an_attached_desktop_keeps_the_profile_after_its_stdio_client_leaves() -> Result<()> {
        let data = tempfile::tempdir()?;
        let workspace = tempfile::tempdir()?;
        let (owner, mut bridge, mut shutdown) =
            owner_with_attached_desktop(data.path(), workspace.path()).await?;
        let marker = data.path().join(RUNTIME_MARKER);
        let original = fs::read(&marker)?;
        assert!(
            tokio::time::timeout(
                Duration::from_millis(250),
                owner.wait_for_handover(&mut shutdown)
            )
            .await
            .is_err(),
            "the handover returned while the Desktop window was still attached"
        );
        // Still serving: the window gets a normal answer and the marker holds.
        let bytes = br#"{"command":"snapshot","requestId":2}"#;
        let (reply, _) = bridge
            .request(crate::host::DesktopRequest::decode(bytes)?, bytes)
            .await?;
        assert!(reply["value"]["version"].as_str().is_some());
        assert_eq!(fs::read(&marker)?, original);

        drop(bridge);
        tokio::time::timeout(
            Duration::from_secs(10),
            owner.wait_for_handover(&mut shutdown),
        )
        .await
        .expect("the handover never completed after the last window left");
        owner.stop().await?;
        assert!(!marker.exists());
        Ok(())
    }

    /// The one handover that must not wait for the window: an authorized update
    /// stops the owner, and `stop()` detaches the attached window itself.
    #[tokio::test]
    async fn an_authorized_update_releases_the_stdio_handover() -> Result<()> {
        let data = tempfile::tempdir()?;
        let workspace = tempfile::tempdir()?;
        let (owner, bridge, mut shutdown) =
            owner_with_attached_desktop(data.path(), workspace.path()).await?;
        owner
            .desktop
            .host
            .lock()
            .await
            .state
            .update_shutdown
            .send_replace(true);
        tokio::time::timeout(
            Duration::from_secs(1),
            owner.wait_for_handover(&mut shutdown),
        )
        .await
        .expect("an authorized update left the handover waiting on the window");
        owner.stop().await?;
        drop(bridge);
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
            )
            .await?;
        assert_eq!(expired.status(), StatusCode::GONE);
        let live = second.call("workspace_list".to_owned(), Map::new()).await?;
        assert!(!live.is_error.unwrap_or(false));
        assert_eq!(second.session.lock().await.as_ref(), Some(&second_id));
        second.close().await;
        owner.stop().await
    }

    /// An in-app update stops the owner and a replacement starts on a new
    /// loopback port. The endpoint the adapter opened with is then dead, so a
    /// long-lived MCP stdio client used to fail every request until the client
    /// itself restarted. The adapter re-reads the published receipt instead.
    #[tokio::test]
    async fn a_restarted_owner_is_rebound_without_restarting_the_stdio_client() -> Result<()> {
        let data = tempfile::tempdir()?;
        let workspace = tempfile::tempdir()?;
        let profile = ProfileHost::open(data.path())?;
        // Like a concurrent fork before exec, dup retains the same open file
        // description without retaining a Rust owner of the profile.
        #[cfg(unix)]
        let inherited = profile.owner.try_clone()?;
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
        let adapter = Adapter::open(data.path(), None).await?;
        let before = adapter
            .call("workspace_list".to_owned(), Map::new())
            .await?;
        assert!(!before.is_error.unwrap_or(false));

        owner.stop().await?;
        let replacement = ProfileHost::open(data.path())?;
        #[cfg(unix)]
        drop(inherited);
        let owner = Broker::start(replacement, None, false).await?;
        let after = adapter
            .call("workspace_list".to_owned(), Map::new())
            .await?;
        assert!(!after.is_error.unwrap_or(false));
        assert!(!adapter.update_requested().await);

        adapter.close().await;
        owner.stop().await
    }

    /// The 403 used to carry no reason, so a client with no Active Project was
    /// told its project was outside the configured STDIO roots — a remedy that
    /// cannot work. Both refusals now stay distinguishable end to end.
    #[tokio::test]
    async fn a_refused_open_names_the_reason_so_the_client_can_act_on_it() -> Result<()> {
        let data = tempfile::tempdir()?;
        let profile = ProfileHost::open(data.path())?;
        let owner = Broker::start(profile, None, false).await?;
        let error = match Adapter::open(data.path(), None).await {
            Ok(_) => panic!("an owner without an Active Project must refuse the session"),
            Err(error) => error,
        };
        assert!(
            matches!(&error, RuntimeError::Denied(message) if message == NOT_ACTIVE_MESSAGE),
            "{error}"
        );
        // Model the last connection task retaining RouterState after the
        // listener reports graceful shutdown. The broker must not claim
        // success or release the actual lock while that reference survives.
        let connection_owner = owner.desktop.host.lock().await.owner.clone();
        let stopping = tokio::spawn(owner.stop());
        tokio::time::timeout(SHUTDOWN_GRACE, async {
            while data.path().join(RUNTIME_MARKER).exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .map_err(|_| RuntimeError::Conflict("Broker did not close its listener".into()))?;
        assert!(!stopping.is_finished());
        assert!(matches!(
            ProfileHost::open(data.path()),
            Err(RuntimeError::ProfileLocked)
        ));
        drop(connection_owner);
        stopping.await.map_err(|_| RuntimeError::Unavailable)??;

        let workspace = tempfile::tempdir()?;
        let elsewhere = tempfile::tempdir()?;
        let profile = ProfileHost::open(data.path())?;
        let registered = profile.state.register_workspace(workspace.path())?;
        {
            let database = profile.state.connection()?;
            write_setting(
                &database,
                ACTIVE_WORKSPACES,
                &serde_json::json!([registered.id]).to_string(),
            )?;
            write_setting(&database, STDIO_STRICT_ROOTS, "true")?;
            write_setting(
                &database,
                STDIO_ALLOWED_ROOTS,
                &dunce::canonicalize(elsewhere.path())?.to_string_lossy(),
            )?;
        }
        let owner = Broker::start(profile, None, false).await?;
        let error = match Adapter::open(data.path(), None).await {
            Ok(_) => panic!("a project outside the STDIO roots must refuse the session"),
            Err(error) => error,
        };
        assert!(
            matches!(&error, RuntimeError::Denied(message) if message == OUTSIDE_SCOPE_MESSAGE),
            "{error}"
        );
        owner.stop().await
    }
}

pub async fn serve_stdio(
    profile: &Path,
    workspace: Option<&Path>,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let requested = workspace.map(dunce::canonicalize).transpose()?;
    let deadline = Instant::now() + STDIO_ATTACH_WINDOW;
    loop {
        match ProfileHost::open(profile) {
            Ok(host) => return serve_owned(host, requested.as_deref()).await,
            Err(RuntimeError::ProfileLocked) => {
                match Adapter::open(profile, requested.clone()).await {
                    Ok(adapter) => return serve_attached(adapter).await,
                    // A refusal is the profile's answer, not a race: retrying
                    // it would just repeat the same decision 200 times.
                    Err(error @ (RuntimeError::Denied(_) | RuntimeError::Limit(_))) => {
                        return Err(error.into());
                    }
                    // The lock was released but no successor published a
                    // receipt yet: the owner is between a shutdown and its
                    // replacement, so pair both paths again.
                    Err(_) if Instant::now() < deadline => {}
                    Err(error) => return Err(error.into()),
                }
            }
            Err(error) => return Err(error.into()),
        }
        tokio::time::sleep(STDIO_ATTACH_RETRY).await;
    }
}

async fn serve_owned(
    profile: ProfileHost,
    requested: Option<&Path>,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let workspace = match requested {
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
    let fixed = requested.map(|_| workspace.clone());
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
    // Subscribed before the monitor takes the first receiver so the handover
    // below still observes an update authorized while stdio was live.
    let mut handover_shutdown = shutdown.clone();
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
    // The stdio client's disconnect ends its MCP transport, not the profile: a
    // Desktop window attached to this owner is still using it, so keep the
    // marker, listener and approvals until that window leaves or a prepared
    // update stops the owner.
    if result.is_ok() {
        broker.wait_for_handover(&mut handover_shutdown).await;
    }
    let closed = broker.stop().await;
    result?;
    closed?;
    Ok(())
}

async fn serve_attached(adapter: Adapter) -> std::result::Result<(), Box<dyn std::error::Error>> {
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
    result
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
