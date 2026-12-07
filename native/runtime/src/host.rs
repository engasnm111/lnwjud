//! Shared profile state for the native desktop and its runtime transports.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use rusqlite::TransactionBehavior;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpListener,
    sync::oneshot,
    task::JoinHandle,
};
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use crate::{
    Result, RuntimeError,
    dependencies::{DependencyBinding, Provider, manual_binding},
    dependency_worker::{DependencyStatus, DependencyWorker},
    desktop_ext,
    desktop_views::{self, Page, View},
    engineering::{self, EngineeringPreparation},
    file_edit,
    files::WorkspaceFiles,
    mcp::McpHost,
    mcp_http, optional_tools,
    profile_ipc::DesktopBridge,
    store::{Store, Workspace, WorkspaceRegistration},
    tunnel_credentials,
    tunnel_process::{TunnelProcess, valid_identity, valid_key},
    tunnel_service::{TunnelService, TunnelStatus},
    watcher::{WatcherControl, WatcherStatus},
};

mod backup;
mod backup_restore;
mod logs;
mod projects;
mod settings;

pub(crate) const ACTIVE_WORKSPACES: &str = "active_workspace_ids";
pub(crate) const SELECTED_WORKSPACE: &str = "selected_workspace_id";
pub const MAX_REQUEST_BYTES: usize = 256 * 1024;
pub const MAX_DESKTOP_REPLY_BYTES: usize = 8 * 1024 * 1024;
const TUNNEL_PROVIDERS: [Provider; 2] = [Provider::TunnelClient, Provider::Cloudflare];
pub(crate) const LEGACY_TUNNEL_DIR: &str = "native_legacy_tunnel_dir";
const TUNNEL_DESIRED: &str = "tunnel_runtime_desired_state";
const TUNNEL_RECONNECT: &str = "tunnel_auto_reconnect";
const TUNNEL_SELECTION: &str = "native_tunnel_selection";
const UI_LOCALE: &str = "ui_locale";

// The native runtime owns this profile and is the executable that accepts --mcp-stdio.
fn stdio_command(data: &Path, workspace: &Path) -> Option<String> {
    let current = std::env::current_exe().ok()?;
    if cfg!(windows) {
        for ancestor in current.ancestors().take(6) {
            let launcher = ancestor.join("lnwjud-mcp-stdio.cmd");
            if launcher.is_file() {
                return Some(format!(
                    "\"{}\" --workspace \"{}\" --data-path \"{}\"",
                    launcher.display(),
                    workspace.display(),
                    data.display()
                ));
            }
        }
    }
    let executable = if current
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("lnwjud-runtime.exe"))
    {
        current.clone()
    } else if current
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|name| name.eq_ignore_ascii_case("desktop"))
    {
        current.parent()?.parent()?.join(if cfg!(windows) {
            "lnwjud-runtime.exe"
        } else {
            "lnwjud-runtime"
        })
    } else {
        current.parent()?.join(if cfg!(windows) {
            "lnwjud-runtime.exe"
        } else {
            "lnwjud-runtime"
        })
    };
    stdio_command_for(&executable, data, workspace, cfg!(windows))
}

fn stdio_command_for(
    executable: &Path,
    data: &Path,
    workspace: &Path,
    windows: bool,
) -> Option<String> {
    let quote = |path: &Path| -> Option<String> {
        let value = path.to_str()?;
        if windows {
            Some(format!("\"{}\"", value.replace('"', "\"\"")))
        } else {
            Some(format!("'{}'", value.replace('\'', "'\\''")))
        }
    };
    Some(format!(
        "{} --mcp-stdio --data-path {} --workspace {}",
        quote(executable)?,
        quote(data)?,
        quote(workspace)?
    ))
}

pub struct ProfileHost {
    pub(crate) data: PathBuf,
    pub(crate) state: Arc<Store>,
    mcp: Option<RunningMcp>,
    processes: Arc<crate::processes::ManagedProcesses>,
    remote_mcp: crate::remote_mcp::RemoteMcp,
    dependencies: BTreeMap<Provider, DependencyWorker>,
    tunnel: Option<TunnelService>,
    tunnel_startup_failure: Option<TunnelStatus>,
    tunnel_startup_retry: Option<(tokio::time::Instant, u32)>,
    watcher: WatcherControl,
    logs: logs::LiveLogs,
    backup_restore_error: Option<&'static str>,
    desktop_initialized: bool,
    desktop_startup: bool,
    #[cfg(any(windows, target_os = "linux"))]
    pending_app_update_profile: bool,
    update_guard: Option<tokio::sync::OwnedRwLockWriteGuard<()>>,
    update_mutation_guard: Option<File>,
    pub(crate) fixed_stdio_workspace: Option<String>,
    pub(crate) owner: Arc<File>,
}

impl ProfileHost {
    pub fn open(data_path: &Path) -> Result<Self> {
        fs::create_dir_all(data_path)?;
        let data_path = dunce::canonicalize(data_path)?;
        let owner = crate::desktop_profile::lock_profile_host(&data_path)?;
        apply_factory_reset(&data_path)?;
        let backup_restore_error = backup_restore::apply_pending(&data_path).err().map(|_| {
            "The scheduled backup restore could not be applied. The restore will be checked again the next time lnwjud starts."
        });
        #[cfg(any(windows, target_os = "linux"))]
        let pending_app_update_profile =
            crate::desktop_profile::pending_app_update_profile(&data_path)?;
        let state = Arc::new(Store::open(&data_path)?);
        Ok(Self {
            data: data_path,
            processes: state.desktop_processes.clone(),
            state,
            mcp: None,
            remote_mcp: crate::remote_mcp::RemoteMcp::default(),
            dependencies: BTreeMap::new(),
            tunnel: None,
            tunnel_startup_failure: None,
            tunnel_startup_retry: None,
            watcher: WatcherControl::default(),
            logs: logs::LiveLogs::default(),
            backup_restore_error,
            desktop_initialized: false,
            desktop_startup: true,
            #[cfg(any(windows, target_os = "linux"))]
            pending_app_update_profile,
            update_guard: None,
            update_mutation_guard: None,
            fixed_stdio_workspace: None,
            owner: Arc::new(owner),
        })
    }

    pub fn snapshot(&self) -> Result<DesktopSnapshot> {
        let projects = self.project_snapshot()?;
        let (user_settings, data_controls) = settings::snapshot(&self.state)?;
        let stdio_command = projects
            .workspaces
            .iter()
            .find(|workspace| Some(&workspace.id) == projects.selected_workspace_id.as_ref())
            .filter(|workspace| projects.active_workspaces.contains(&workspace.id))
            .and_then(|workspace| stdio_command(&self.data, &workspace.real_root_path));
        Ok(DesktopSnapshot {
            stdio_command,
            version: env!("CARGO_PKG_VERSION"),
            platform: std::env::consts::OS,
            architecture: std::env::consts::ARCH,
            locale: match self.state.setting(UI_LOCALE)?.as_deref() {
                Some("en") => Locale::En,
                _ => Locale::Th,
            },
            engineering_enabled: user_settings["engineeringHarness"]["enabled"] == true,
            optional_providers: optional_tools::preferences(&self.state)?,
            user_settings,
            data_controls,
            selected_workspace_id: projects.selected_workspace_id,
            active_workspaces: projects.active_workspaces,
            workspaces: projects.workspaces,
            archived_workspaces: projects.archived_workspaces,
            mcp_url: self
                .mcp
                .as_ref()
                .filter(|mcp| !mcp.task.is_finished())
                .map(|mcp| mcp.endpoint.url.clone()),
            mcp_workspace_id: self
                .mcp
                .as_ref()
                .filter(|mcp| !mcp.task.is_finished())
                .map(|mcp| mcp.workspace_id.clone()),
            dependencies: self
                .dependencies
                .iter()
                .map(|(provider, worker)| (*provider, worker.status()))
                .collect(),
            dependency_settings: self.dependency_settings()?,
            tunnel: self
                .tunnel
                .as_ref()
                .map(TunnelService::status)
                .or_else(|| self.tunnel_startup_failure.clone()),
            openai_tunnel_id: self
                .state
                .setting(tunnel_credentials::ID)?
                .filter(|id| valid_identity(id)),
            tunnel_credential_present: tunnel_credentials::has_saved(&self.state, &self.data)?,
            pending_approvals: file_edit::pending(&self.state)?,
            watcher: self.watcher.status(),
            backup_restore_error: self.backup_restore_error,
        })
    }

    pub fn prepare_engineering(
        &self,
        workspace_id: &str,
        objective: &str,
    ) -> Result<EngineeringPreparation> {
        let workspace = self
            .state
            .list_workspaces()?
            .into_iter()
            .find(|workspace| workspace.id == workspace_id)
            .ok_or_else(|| RuntimeError::NotFound("Workspace was not found".to_owned()))?;
        let files = WorkspaceFiles::open(workspace)?;
        engineering::prepare(&self.state, &files, objective)
    }

    fn set_locale(&self, locale: Locale) -> Result<()> {
        let value = match locale {
            Locale::Th => "th",
            Locale::En => "en",
        };
        self.state.connection()?.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
            (UI_LOCALE, value),
        )?;
        Ok(())
    }

    fn desktop_view(&self, page: Page, workspace: Option<&str>) -> Result<View> {
        let mcp_running = self.mcp.as_ref().is_some_and(|mcp| !mcp.task.is_finished());
        let mut view = desktop_views::get(&self.state, page, workspace, mcp_running)?;
        if let Page::Doctor = page {
            for (provider, setting) in self.dependency_settings()? {
                let name = match provider {
                    Provider::TunnelClient => "OpenAI Secure MCP Tunnel",
                    Provider::Cloudflare => "Cloudflare Tunnel",
                };
                let (detail, status) = match setting {
                    DependencySetting::Manual { path, present } => (
                        path.to_string_lossy().into_owned(),
                        if present { "available" } else { "missing" },
                    ),
                    DependencySetting::Auto => (String::new(), "auto"),
                };
                view.rows
                    .push(desktop_views::Row::new(name, detail, status));
            }
        }
        Ok(view)
    }

    fn registered_files(&self, workspace_id: &str) -> Result<WorkspaceFiles> {
        let workspace = self
            .state
            .list_workspaces()?
            .into_iter()
            .find(|workspace| workspace.id == workspace_id)
            .ok_or_else(|| RuntimeError::NotFound("Project is no longer registered".to_owned()))?;
        WorkspaceFiles::open(workspace)
    }

    fn watch_dependency(&mut self, provider: Provider) -> Result<DependencyStatus> {
        self.state.connection()?.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, 'on')",
            [watch_setting(provider)],
        )?;
        Ok(self
            .dependencies
            .entry(provider)
            .or_insert_with(|| DependencyWorker::start(self.data.clone(), provider))
            .status())
    }

    fn resume_dependency_checks(&mut self) {
        for provider in TUNNEL_PROVIDERS {
            self.dependencies
                .entry(provider)
                .or_insert_with(|| DependencyWorker::start(self.data.clone(), provider));
        }
    }

    fn dependency_settings(&self) -> Result<BTreeMap<Provider, DependencySetting>> {
        TUNNEL_PROVIDERS
            .into_iter()
            .map(|provider| {
                let setting = match manual_binding(&self.state, provider)? {
                    Some(DependencyBinding::Manual { path, present }) => {
                        DependencySetting::Manual { path, present }
                    }
                    _ => DependencySetting::Auto,
                };
                Ok((provider, setting))
            })
            .collect()
    }

    fn set_dependency_path(
        &mut self,
        provider: Provider,
        selection: SelectDependencyPath,
    ) -> Result<()> {
        {
            let database = self.state.connection()?;
            match selection {
                SelectDependencyPath::Auto => {
                    database
                        .execute("DELETE FROM settings WHERE key = ?1", [provider.setting()])?;
                }
                SelectDependencyPath::Manual { path } => {
                    let value = path
                        .to_str()
                        .filter(|text| !text.contains('\0') && !text.trim().is_empty())
                        .filter(|_| path.is_absolute())
                        .ok_or_else(|| {
                            RuntimeError::Input(
                                "Choose an absolute path for the tunnel executable".to_owned(),
                            )
                        })?;
                    database.execute(
                        "INSERT INTO settings (key, value) VALUES (?1, ?2)
                         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                        (provider.setting(), value),
                    )?;
                }
            }
        }
        if let Some(worker) = self.dependencies.get(&provider) {
            worker.recheck();
        }
        Ok(())
    }

    async fn configure_openai(&self, tunnel_id: &str, key: Zeroizing<String>) -> Result<()> {
        if !valid_identity(tunnel_id) || !valid_key(&key) {
            return Err(RuntimeError::Input(
                "Enter a valid OpenAI tunnel ID and runtime key".to_owned(),
            ));
        }
        self.allow_credential_change()?;
        tunnel_credentials::save(&self.state, tunnel_id, key).await
    }

    fn allow_credential_change(&self) -> Result<()> {
        if self.tunnel.as_ref().is_some_and(TunnelService::is_active) {
            return Err(RuntimeError::Conflict(
                "Stop the tunnel before changing its credentials".to_owned(),
            ));
        }
        Ok(())
    }

    fn allow_backup_restore(&self) -> Result<()> {
        if self.mcp.as_ref().is_some_and(|mcp| !mcp.task.is_finished())
            || self.tunnel.as_ref().is_some_and(TunnelService::is_active)
            || self.fixed_stdio_workspace.is_some()
        {
            return Err(RuntimeError::Conflict(
                "Stop local MCP and Secure MCP Tunnel before scheduling a backup restore"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    async fn configure_saved_openai(&self, id: &str) -> Result<Value> {
        if !valid_identity(id) {
            return Err(RuntimeError::Input(
                "Enter a valid OpenAI tunnel ID".to_owned(),
            ));
        }
        self.allow_credential_change()?;
        tunnel_credentials::load(&self.state, &self.data).await?;
        self.state.connection()?.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
            (tunnel_credentials::ID, id),
        )?;
        Ok(serde_json::json!({
            "configured": true,
            "profilePath": self.data.join(crate::store::DATABASE_NAME),
        }))
    }

    async fn start_tunnel(
        &mut self,
        provider: Provider,
        workspace_id: &str,
        config: Option<PathBuf>,
    ) -> Result<TunnelStatus> {
        if self.tunnel.as_ref().is_some_and(TunnelService::is_active) {
            return Err(RuntimeError::Conflict(
                "A tunnel is already starting or running for this profile".to_owned(),
            ));
        }
        self.tunnel.take();
        self.tunnel_startup_failure.take();
        let openai = if provider == Provider::TunnelClient {
            if config.is_some() {
                return Err(RuntimeError::Input(
                    "The OpenAI tunnel uses the selected runtime key".to_owned(),
                ));
            }
            let id = self
                .state
                .setting(tunnel_credentials::ID)?
                .filter(|id| valid_identity(id))
                .ok_or_else(|| RuntimeError::NotFound("Set the OpenAI tunnel ID".to_owned()))?;
            Some((id, tunnel_credentials::load(&self.state, &self.data).await?))
        } else {
            None
        };
        let endpoint = self.start_mcp(workspace_id).await?;
        let mcp = self
            .mcp
            .as_ref()
            .ok_or(RuntimeError::Unavailable)?
            .host
            .clone();
        let process = if let Some((id, key)) = openai {
            let local =
                reqwest::Url::parse(&endpoint.url).map_err(|_| RuntimeError::Unavailable)?;
            TunnelProcess::openai(id, key, local, &endpoint.access_token, mcp, false)?
        } else {
            let config = config
                .as_deref()
                .ok_or_else(|| RuntimeError::Input("Choose a Cloudflare config file".to_owned()))?;
            TunnelProcess::cloudflare(config, mcp, false)?
        };
        let previous_directory = self
            .state
            .setting(LEGACY_TUNNEL_DIR)?
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(crate::profiles::default_legacy_tunnel_dir);
        let process = process.guarded(provider, previous_directory)?;
        self.watch_dependency(provider)?;
        let download = self
            .dependencies
            .get(&provider)
            .ok_or(RuntimeError::Unavailable)?
            .subscribe();
        let reconnect_store = self.state.clone();
        let tunnel = TunnelService::start(&self.data, provider, download, process, move || {
            tunnel_retry_limit(&reconnect_store)
        })?;
        let selection = serde_json::to_string(&TunnelSelection {
            provider,
            workspace_id: workspace_id.to_owned(),
            config,
        })
        .map_err(|_| RuntimeError::Unavailable)?;
        self.state.connection()?.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2), (?3, 'running')",
            (TUNNEL_SELECTION, selection, TUNNEL_DESIRED),
        )?;
        let status = tunnel.status();
        self.tunnel = Some(tunnel);
        self.tunnel_startup_retry = None;
        Ok(status)
    }

    async fn stop_tunnel(&mut self) -> Result<bool> {
        self.stop_tunnel_inner(false).await
    }

    async fn stop_tunnel_inner(&mut self, require_confirmation: bool) -> Result<bool> {
        let Some(tunnel) = &self.tunnel else {
            return Ok(false);
        };
        if require_confirmation {
            tunnel.stop_confirmed().await?;
        } else {
            tunnel.stop().await?;
        }
        self.tunnel = None;
        Ok(true)
    }

    fn remember_tunnel_stopped(&mut self) -> Result<()> {
        self.tunnel_startup_failure.take();
        self.tunnel_startup_retry = None;
        self.state.connection()?.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, 'stopped')",
            [TUNNEL_DESIRED],
        )?;
        Ok(())
    }

    async fn resume_configured_tunnel(&mut self) -> Result<()> {
        let desired = self.state.setting(TUNNEL_DESIRED)?;
        if self.tunnel.as_ref().is_some_and(TunnelService::is_active)
            || desired.as_deref() == Some("stopped")
            || !tunnel_reconnect_enabled(&self.state)
        {
            return Ok(());
        }
        let status = self.snapshot()?;
        let selection = if let Some(stored) = self.state.setting(TUNNEL_SELECTION)? {
            serde_json::from_str::<TunnelSelection>(&stored)
                .map_err(|_| RuntimeError::Unavailable)?
        } else {
            let eligible = status.openai_tunnel_id.is_some()
                && (desired.as_deref() == Some("running")
                    || self
                        .data
                        .join("tunnel-client/lnwjud.runtime.secret")
                        .is_file());
            let Some(workspace) = status.active_workspaces.first().filter(|_| eligible) else {
                return Ok(());
            };
            TunnelSelection {
                provider: Provider::TunnelClient,
                workspace_id: workspace.clone(),
                config: None,
            }
        };
        if !status.active_workspaces.contains(&selection.workspace_id) {
            return Ok(());
        }
        let start = self.start_tunnel(
            selection.provider,
            &selection.workspace_id,
            selection.config,
        );
        let error = match tokio::time::timeout(Duration::from_secs(15), start).await {
            Ok(Ok(_)) => return Ok(()),
            Ok(Err(error)) => error.code(),
            Err(_) => "START_TIMEOUT",
        };
        self.tunnel_startup_failure = Some(TunnelStatus::failure(selection.provider, error));
        Ok(())
    }

    async fn change_tunnel(&self, approval: Uuid, restart: bool) -> Result<TunnelStatus> {
        let tunnel = self
            .tunnel
            .as_ref()
            .ok_or_else(|| RuntimeError::Conflict("The tunnel is no longer active".to_owned()))?;
        tunnel.change(approval, restart).await?;
        Ok(tunnel.status())
    }

    async fn start_mcp(&mut self, workspace_id: &str) -> Result<McpEndpoint> {
        let status = self.snapshot()?;
        if !status.active_workspaces.iter().any(|id| id == workspace_id) {
            return Err(RuntimeError::Denied(
                "Select an Active Project before starting MCP".to_owned(),
            ));
        }
        if let Some(active) = self.mcp.as_ref().filter(|mcp| !mcp.task.is_finished()) {
            if active.workspace_id == workspace_id {
                return Ok(active.endpoint.clone());
            }
            return Err(RuntimeError::Conflict(
                "Stop MCP before changing its active workspace".to_owned(),
            ));
        }
        let workspace = status
            .workspaces
            .into_iter()
            .find(|workspace| workspace.id == workspace_id)
            .ok_or(RuntimeError::Unavailable)?;
        if workspace.real_root_path.starts_with(&self.data)
            || self.data.starts_with(&workspace.real_root_path)
        {
            return Err(RuntimeError::Denied(
                "Choose a project outside the application profile".to_owned(),
            ));
        }
        let host = McpHost::new(
            WorkspaceFiles::open(workspace)?,
            self.state.clone(),
            "desktop-mcp-http",
        )
        .with_profile_owner(self.owner.clone())
        .with_active_projects();
        let access_token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let digest = mcp_http::token_digest(&access_token)?;
        let port = desktop_views::configured_mcp_port(&self.state)?;
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
        let endpoint = McpEndpoint {
            url: format!("http://{}/mcp", listener.local_addr()?),
            access_token,
        };
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(mcp_http::serve(listener, host.clone(), digest, async {
            let _ = stopped.await;
        }));
        self.mcp = Some(RunningMcp {
            workspace_id: workspace_id.to_owned(),
            host,
            endpoint: endpoint.clone(),
            stop: Some(stop),
            task,
        });
        Ok(endpoint)
    }

    async fn start_remote_mcp(&mut self) -> Result<Value> {
        if !self.mcp.as_ref().is_some_and(|mcp| !mcp.task.is_finished()) {
            let snapshot = self.snapshot()?;
            let workspace = snapshot
                .selected_workspace_id
                .filter(|id| snapshot.active_workspaces.contains(id))
                .or_else(|| snapshot.active_workspaces.first().cloned())
                .ok_or_else(|| {
                    RuntimeError::Input(
                        "Select an Active Project before starting Remote MCP.".to_owned(),
                    )
                })?;
            self.start_mcp(&workspace).await?;
        }
        let running = self.mcp.as_ref().ok_or(RuntimeError::Unavailable)?;
        self.remote_mcp
            .start(
                &self.state,
                Some(running.endpoint.url.clone()),
                Some(running.host.clone()),
            )
            .await
    }

    async fn stop_mcp(&mut self) -> Result<bool> {
        self.remote_mcp.close().await;
        self.stop_tunnel().await?;
        let Some(running) = self.mcp.as_ref() else {
            return Ok(false);
        };
        let _drained = running.host.drain_calls(Duration::from_secs(15)).await?;
        let mut running = self.mcp.take().ok_or(RuntimeError::Unavailable)?;
        if let Some(stop) = running.stop.take() {
            let _ = stop.send(());
        }
        if tokio::time::timeout(Duration::from_secs(3), &mut running.task)
            .await
            .is_err()
        {
            running.task.abort();
            let _ = (&mut running.task).await;
        }
        Ok(true)
    }
}

fn tunnel_reconnect_enabled(store: &Store) -> bool {
    store
        .setting(TUNNEL_RECONNECT)
        .ok()
        .flatten()
        .as_deref()
        .and_then(settings::parse_flag)
        .unwrap_or(false)
}

fn tunnel_retry_limit(store: &Store) -> Option<u32> {
    if !tunnel_reconnect_enabled(store) {
        return None;
    }
    Some(
        store
            .setting("tunnel_max_auto_restarts")
            .ok()
            .flatten()
            .as_deref()
            .map(|value| crate::store::parse_integer(value, 0, 50).unwrap_or(5))
            .unwrap_or(0),
    )
}

fn watch_setting(provider: Provider) -> String {
    format!("native_dependency_check:{}", provider.folder())
}

const FACTORY_RESET_MARKER: &str = ".factory-reset-pending";

fn apply_factory_reset(data_path: &Path) -> Result<()> {
    let marker = data_path.join(FACTORY_RESET_MARKER);
    let metadata = match fs::symlink_metadata(&marker) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(RuntimeError::Conflict(
            "The factory reset marker cannot be verified".to_owned(),
        ));
    }
    for entry in fs::read_dir(data_path)? {
        let entry = entry?;
        if entry.path() == marker || entry.file_name() == crate::desktop_profile::PROFILE_HOST_LOCK
        {
            continue;
        }
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.file_type().is_symlink() {
            fs::remove_file(entry.path())?;
        } else if metadata.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    fs::remove_file(marker)?;
    Ok(())
}

fn tunnel_oauth_status(state: &str) -> Value {
    json!({
        "state": state,
        "available": false,
        "providerId": "openai-tunnel-native-oauth",
        "authorizationUrl": null,
        "message": if state == "idle" {
            "OpenAI Secure MCP Tunnel OAuth provisioning is not supported by the configured provider"
        } else {
            "OAuth login cancelled"
        },
    })
}

fn purge_recovery_data(
    store: &Store,
    category: RecoveryCategory,
    user_confirmed: bool,
) -> Result<Value> {
    if !user_confirmed {
        return Err(RuntimeError::Input(
            "Deleting recovery data requires explicit confirmation".to_owned(),
        ));
    }
    let (name, deleted) = match category {
        RecoveryCategory::Trash => ("trash", desktop_ext::purge_recovery_trash(store)?),
        RecoveryCategory::Checkpoints => (
            "checkpoints",
            purge_ordinary_directory(&store.profile_dir().join("file-checkpoints-v1"))?,
        ),
        RecoveryCategory::Backups => ("backups", backup::purge(store)?),
    };
    Ok(json!({ "category": name, "deleted": deleted }))
}

fn purge_ordinary_directory(path: &Path) -> Result<u64> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error.into()),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(RuntimeError::Conflict(
            "The recovery directory cannot be verified".to_owned(),
        ));
    }
    let mut deleted = 0u64;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let metadata = std::fs::symlink_metadata(entry.path())?;
        if metadata.file_type().is_symlink() {
            return Err(RuntimeError::Conflict(
                "The recovery directory contains linked content".to_owned(),
            ));
        }
        if metadata.is_file() {
            deleted += 1;
        }
    }
    std::fs::remove_dir_all(path)?;
    Ok(deleted)
}

fn clear_work_log(
    store: &Store,
    workspace_id: Option<String>,
    session_id: Option<String>,
) -> Result<Value> {
    let mut database = store.connection()?;
    let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if [&workspace_id, &session_id]
        .into_iter()
        .flatten()
        .any(|id| id.is_empty() || id.len() > 128)
    {
        return Err(RuntimeError::Input("Invalid work log scope".to_owned()));
    }
    let workspace = workspace_id.as_deref().unwrap_or("");
    let session = session_id.as_deref().unwrap_or("");
    let cleared_at = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|_| RuntimeError::Unavailable)?;
    // Clear only the work-log projection; preserve audit evidence for Doctor and Harness.
    transaction.execute(
        "DELETE FROM native_work_log_cutoffs
         WHERE (?1 = '' OR workspace_id = ?1) AND (?2 = '' OR session_id = ?2)",
        rusqlite::params![workspace, session],
    )?;
    transaction.execute(
        "INSERT INTO native_work_log_cutoffs(workspace_id, session_id, cleared_at) VALUES (?1, ?2, ?3)",
        rusqlite::params![workspace, session, cleared_at],
    )?;
    transaction.commit()?;
    Ok(json!({ "cleared": true }))
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct McpEndpoint {
    url: String,
    access_token: String,
}

struct RunningMcp {
    workspace_id: String,
    endpoint: McpEndpoint,
    host: McpHost,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<Result<()>>,
}

impl Drop for RunningMcp {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TunnelSelection {
    provider: Provider,
    workspace_id: String,
    config: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopSnapshot {
    pub stdio_command: Option<String>,
    pub version: &'static str,
    pub platform: &'static str,
    pub architecture: &'static str,
    pub locale: Locale,
    pub engineering_enabled: bool,
    pub user_settings: Value,
    #[serde(flatten)]
    pub(crate) data_controls: settings::DataControls,
    pub(crate) optional_providers: Vec<optional_tools::Preference>,
    pub workspaces: Vec<Workspace>,
    pub archived_workspaces: Vec<WorkspaceRegistration>,
    pub selected_workspace_id: Option<String>,
    pub active_workspaces: Vec<String>,
    pub mcp_url: Option<String>,
    pub mcp_workspace_id: Option<String>,
    pub dependencies: BTreeMap<Provider, DependencyStatus>,
    pub dependency_settings: BTreeMap<Provider, DependencySetting>,
    pub(crate) tunnel: Option<TunnelStatus>,
    pub openai_tunnel_id: Option<String>,
    pub tunnel_credential_present: bool,
    pub(crate) pending_approvals: Vec<file_edit::PendingApproval>,
    pub(crate) watcher: WatcherStatus,
    pub backup_restore_error: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Locale {
    Th,
    En,
}

#[derive(Debug, Serialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum DependencySetting {
    Manual { path: PathBuf, present: bool },
    Auto,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum SelectDependencyPath {
    Manual { path: PathBuf },
    Auto,
}

#[derive(Deserialize)]
#[serde(
    tag = "command",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(crate) enum DesktopRequest {
    Snapshot {
        request_id: u64,
    },
    SetUnrestrictedMode {
        request_id: u64,
        enabled: bool,
    },
    SetAiDeletePolicy {
        request_id: u64,
        enabled: Option<bool>,
        policy: Option<Value>,
    },
    PurgeRecoveryData {
        request_id: u64,
        category: RecoveryCategory,
        user_confirmed: bool,
    },
    RestoreCheckpoint {
        request_id: u64,
        workspace_id: String,
        checkpoint_id: String,
        #[serde(default, rename = "userConfirmed")]
        user_confirmed: bool,
    },
    RestoreRecoveryItem {
        request_id: u64,
        workspace_id: String,
        recovery_id: String,
        #[serde(default, rename = "userConfirmed")]
        user_confirmed: bool,
    },
    ClearWorkLog {
        request_id: u64,
        workspace_id: Option<String>,
        session_id: Option<String>,
    },
    GetCallHistory {
        request_id: u64,
        workspace_id: String,
        goal_id: Option<String>,
        tool_name: Option<String>,
        transport: Option<String>,
        since: Option<String>,
        until: Option<String>,
        limit: Option<u32>,
        cursor: Option<String>,
    },
    GetDoctorGoals {
        request_id: u64,
        workspace_id: String,
        view: Option<String>,
    },
    GetTaskResult {
        request_id: u64,
        workspace_id: String,
        goal_id: String,
    },
    GetResourceSnapshot {
        request_id: u64,
        workspace_id: String,
        goal_id: Option<String>,
    },
    ResolveActivityTargetDetail {
        request_id: u64,
        detail_ref: String,
    },
    SearchActivityTargetDetails {
        request_id: u64,
        query: String,
        candidates: Vec<desktop_ext::ActivityCandidate>,
    },
    InspectWorkflowChoices {
        request_id: u64,
        workspace_id: String,
        file_path: Option<String>,
    },
    GenerateWorkflowMapping {
        request_id: u64,
        workspace_id: String,
        template_path: String,
        sheet: String,
    },
    ListWorkflowTemplates {
        request_id: u64,
        workspace_id: String,
    },
    PrepareWorkflow {
        request_id: u64,
        workspace_id: String,
        template_id: String,
        inputs: Map<String, Value>,
    },
    ListProcesses {
        request_id: u64,
    },
    StartProcess {
        request_id: u64,
        workspace_id: String,
        mode: String,
    },
    StopProcess {
        request_id: u64,
        process_id: String,
    },
    BeginTunnelOAuthLogin {
        request_id: u64,
    },
    GetTunnelOAuthLoginStatus {
        request_id: u64,
    },
    CancelTunnelOAuthLogin {
        request_id: u64,
    },
    SwitchTunnelAuthToLegacy {
        request_id: u64,
    },
    LogoutTunnelOAuth {
        request_id: u64,
    },
    GetRemoteMcpStatus {
        request_id: u64,
    },
    InstallRemoteMcpProvider {
        request_id: u64,
    },
    SaveRemoteMcpAuthtoken {
        request_id: u64,
        authtoken: String,
    },
    SetRemoteMcpPublicOrigin {
        request_id: u64,
        public_origin: String,
    },
    SetRemoteMcpTransport {
        request_id: u64,
        transport: String,
    },
    StartRemoteMcp {
        request_id: u64,
    },
    StopRemoteMcp {
        request_id: u64,
    },
    ResetRemoteMcpOAuth {
        request_id: u64,
    },
    FactoryReset {
        request_id: u64,
        user_confirmed: bool,
    },
    InstallUpdate {
        request_id: u64,
    },
    GetMutationApprovalPrompt {
        request_id: u64,
    },
    ResolveMutationApprovalPrompt {
        request_id: u64,
        approved: bool,
    },
    LaunchManagedBrowser {
        request_id: u64,
    },
    InstallPdfProvider {
        request_id: u64,
    },
    ExportWorkLog {
        request_id: u64,
        row_ids: Vec<String>,
        locale: Option<String>,
    },
    CaptureIncident {
        request_id: u64,
    },
    RestoreTaskCheckpoint {
        request_id: u64,
        workspace_id: String,
        goal_id: String,
        goal_revision: i64,
        checkpoint_id: String,
        expected_current_hashes: BTreeMap<String, String>,
        user_confirmed: bool,
    },
    CancelOwnedGoalTask {
        request_id: u64,
        workspace_id: String,
        goal_id: String,
        task_id: String,
        provider: String,
        user_confirmed: bool,
    },
    GetRecoverySummary {
        request_id: u64,
        workspace_id: String,
    },
    PrepareEngineering {
        request_id: u64,
        workspace_id: String,
        objective: String,
    },
    AddProject {
        request_id: u64,
        path: PathBuf,
    },
    SetProjectAccess {
        request_id: u64,
        workspace_id: String,
        enabled: bool,
    },
    SelectWorkspace {
        request_id: u64,
        workspace_id: String,
    },
    SetWorkspaceArchived {
        request_id: u64,
        workspace_id: String,
        archived: bool,
    },
    DeleteWorkspace {
        request_id: u64,
        workspace_id: String,
        user_confirmed: bool,
    },
    CreateBackup {
        request_id: u64,
    },
    ListBackups {
        request_id: u64,
    },
    PrepareBackupRestore {
        request_id: u64,
        backup_id: String,
    },
    ScheduleNativeBackupRestore {
        request_id: u64,
        backup_id: String,
        expected_sha256: String,
        user_confirmed: bool,
    },
    SetLocale {
        request_id: u64,
        locale: Locale,
    },
    SetUserSettings {
        request_id: u64,
        settings: serde_json::Map<String, Value>,
    },
    SetPermissionProfile {
        request_id: u64,
        profile: settings::ProfileName,
    },
    SetStdioPolicy {
        request_id: u64,
        profile: settings::ProfileName,
        strict_roots: bool,
        allowed_roots: Vec<String>,
    },
    SetEngineeringEnabled {
        request_id: u64,
        enabled: bool,
    },
    SetOptionalProvider {
        request_id: u64,
        provider: optional_tools::Provider,
        enabled: bool,
    },
    SetWatcherEnabled {
        request_id: u64,
        enabled: bool,
        #[serde(default)]
        renew_pairing: bool,
    },
    OpenWatcherPairing {
        request_id: u64,
    },
    DesktopView {
        request_id: u64,
        page: Page,
        workspace_id: Option<String>,
    },
    GetGitSummary {
        request_id: u64,
        workspace_id: String,
    },
    GetGitDiff {
        request_id: u64,
        workspace_id: String,
        path: PathBuf,
        #[serde(default)]
        staged: bool,
    },
    GetActivitySummary {
        request_id: u64,
    },
    PrepareAppUpdate {
        request_id: u64,
    },
    CancelAppUpdate {
        request_id: u64,
    },
    GetNativeToolCatalog {
        request_id: u64,
    },
    SetNativeToolAvailability {
        request_id: u64,
        name: String,
        enabled: Option<bool>,
    },
    GetLogSnapshot {
        request_id: u64,
    },
    GetLogEvents {
        request_id: u64,
        after_id: Option<u64>,
    },
    ClearLogBuffer {
        request_id: u64,
        source: logs::Source,
        workspace_id: Option<String>,
        session_id: Option<String>,
    },
    LoadLogSessionHistory {
        request_id: u64,
        workspace_id: Option<String>,
        session_id: String,
        limit: Option<u16>,
    },
    RenderLogExport {
        request_id: u64,
        source: logs::Source,
        workspace_id: Option<String>,
        session_id: Option<String>,
        line_ids: Vec<u64>,
    },
    DecideApproval {
        request_id: u64,
        approval_id: Uuid,
        allow: bool,
    },
    StartMcp {
        request_id: u64,
        workspace_id: String,
    },
    StopMcp {
        request_id: u64,
    },
    WatchDependency {
        request_id: u64,
        provider: Provider,
    },
    SetDependencyPath {
        request_id: u64,
        provider: Provider,
        selection: SelectDependencyPath,
    },
    ConfigureOpenAiTunnel {
        request_id: u64,
        tunnel_id: String,
        runtime_key: String,
    },
    SaveOpenAiTunnelKey {
        request_id: u64,
        runtime_key: String,
    },
    ConfigureSavedOpenAiTunnel {
        request_id: u64,
        tunnel_id: String,
    },
    StartTunnel {
        request_id: u64,
        provider: Provider,
        workspace_id: String,
        config: Option<PathBuf>,
    },
    StopTunnel {
        request_id: u64,
    },
    ConfirmTunnelUpdate {
        request_id: u64,
        approval: Uuid,
        restart: bool,
    },
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum RecoveryCategory {
    Trash,
    Checkpoints,
    Backups,
}

fn payload<T: Serialize>(result: Result<T>) -> Result<Value> {
    serde_json::to_value(result?).map_err(|_| RuntimeError::Unavailable)
}

pub async fn serve_desktop(
    data_path: &Path,
    input: impl AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
) -> Result<()> {
    let mut bridge = DesktopBridge::new(data_path);
    let result = desktop_frames(&mut bridge, input, &mut output).await;
    let closed = bridge.close().await;
    result.and(closed)
}

pub fn validate_desktop_request(bytes: &[u8]) -> Result<()> {
    if bytes.len() > MAX_REQUEST_BYTES
        || (bytes.len() == MAX_REQUEST_BYTES && !bytes.ends_with(b"\n"))
    {
        return Err(RuntimeError::Limit(
            "Desktop IPC request exceeds its size limit".to_owned(),
        ));
    }
    let mut frame = DesktopRequest::decode(bytes)?;
    if let DesktopRequest::ConfigureOpenAiTunnel { runtime_key, .. }
    | DesktopRequest::SaveOpenAiTunnelKey { runtime_key, .. } = &mut frame
    {
        runtime_key.zeroize();
    }
    Ok(())
}

async fn desktop_frames(
    bridge: &mut DesktopBridge<'_>,
    input: impl AsyncRead + Unpin,
    output: &mut (impl AsyncWrite + Unpin),
) -> Result<()> {
    let mut reader = BufReader::new(input);
    let mut request = Zeroizing::new(Vec::new());
    loop {
        let read = (&mut reader)
            .take((MAX_REQUEST_BYTES + 1) as u64)
            .read_until(b'\n', &mut request)
            .await?;
        if read == 0 {
            return Ok(());
        }
        if read > MAX_REQUEST_BYTES {
            return Err(RuntimeError::Limit(
                "Desktop IPC request exceeds its size limit".to_owned(),
            ));
        }
        let frame = DesktopRequest::decode(&request)?;
        let id = frame.id();
        let (reply, resume_tunnel) = bridge
            .request(frame, &request)
            .await
            .unwrap_or_else(|error| (desktop_reply(id, Err(error)), false));
        request.zeroize();
        let bytes = encode_desktop_reply(id, &reply)?;
        output.write_all(&bytes).await?;
        output.write_all(b"\n").await?;
        output.flush().await?;
        if resume_tunnel {
            bridge.resume_tunnel().await;
        }
    }
}

impl DesktopRequest {
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        serde_json::from_slice(bytes)
            .map_err(|_| RuntimeError::Input("Unrecognized desktop IPC request".to_owned()))
    }

    pub(crate) fn id(&self) -> u64 {
        match self {
            Self::Snapshot { request_id }
            | Self::SetUnrestrictedMode { request_id, .. }
            | Self::SetAiDeletePolicy { request_id, .. }
            | Self::PurgeRecoveryData { request_id, .. }
            | Self::RestoreCheckpoint { request_id, .. }
            | Self::RestoreRecoveryItem { request_id, .. }
            | Self::ClearWorkLog { request_id, .. }
            | Self::GetCallHistory { request_id, .. }
            | Self::GetDoctorGoals { request_id, .. }
            | Self::GetTaskResult { request_id, .. }
            | Self::GetResourceSnapshot { request_id, .. }
            | Self::ResolveActivityTargetDetail { request_id, .. }
            | Self::SearchActivityTargetDetails { request_id, .. }
            | Self::InspectWorkflowChoices { request_id, .. }
            | Self::GenerateWorkflowMapping { request_id, .. }
            | Self::ListWorkflowTemplates { request_id, .. }
            | Self::PrepareWorkflow { request_id, .. }
            | Self::ListProcesses { request_id }
            | Self::StartProcess { request_id, .. }
            | Self::StopProcess { request_id, .. }
            | Self::BeginTunnelOAuthLogin { request_id }
            | Self::GetTunnelOAuthLoginStatus { request_id }
            | Self::CancelTunnelOAuthLogin { request_id }
            | Self::SwitchTunnelAuthToLegacy { request_id }
            | Self::LogoutTunnelOAuth { request_id }
            | Self::GetRemoteMcpStatus { request_id }
            | Self::InstallRemoteMcpProvider { request_id }
            | Self::SaveRemoteMcpAuthtoken { request_id, .. }
            | Self::SetRemoteMcpPublicOrigin { request_id, .. }
            | Self::SetRemoteMcpTransport { request_id, .. }
            | Self::StartRemoteMcp { request_id }
            | Self::StopRemoteMcp { request_id }
            | Self::ResetRemoteMcpOAuth { request_id }
            | Self::FactoryReset { request_id, .. }
            | Self::InstallUpdate { request_id }
            | Self::GetMutationApprovalPrompt { request_id }
            | Self::ResolveMutationApprovalPrompt { request_id, .. }
            | Self::LaunchManagedBrowser { request_id }
            | Self::InstallPdfProvider { request_id }
            | Self::ExportWorkLog { request_id, .. }
            | Self::CaptureIncident { request_id }
            | Self::RestoreTaskCheckpoint { request_id, .. }
            | Self::CancelOwnedGoalTask { request_id, .. }
            | Self::GetRecoverySummary { request_id, .. }
            | Self::PrepareEngineering { request_id, .. }
            | Self::AddProject { request_id, .. }
            | Self::SetProjectAccess { request_id, .. }
            | Self::SelectWorkspace { request_id, .. }
            | Self::SetWorkspaceArchived { request_id, .. }
            | Self::DeleteWorkspace { request_id, .. }
            | Self::CreateBackup { request_id }
            | Self::ListBackups { request_id }
            | Self::PrepareBackupRestore { request_id, .. }
            | Self::ScheduleNativeBackupRestore { request_id, .. }
            | Self::SetLocale { request_id, .. }
            | Self::SetUserSettings { request_id, .. }
            | Self::SetPermissionProfile { request_id, .. }
            | Self::SetStdioPolicy { request_id, .. }
            | Self::SetEngineeringEnabled { request_id, .. }
            | Self::SetOptionalProvider { request_id, .. }
            | Self::SetWatcherEnabled { request_id, .. }
            | Self::OpenWatcherPairing { request_id }
            | Self::DesktopView { request_id, .. }
            | Self::GetGitSummary { request_id, .. }
            | Self::GetGitDiff { request_id, .. }
            | Self::GetActivitySummary { request_id, .. }
            | Self::PrepareAppUpdate { request_id }
            | Self::CancelAppUpdate { request_id }
            | Self::GetNativeToolCatalog { request_id }
            | Self::SetNativeToolAvailability { request_id, .. }
            | Self::GetLogSnapshot { request_id }
            | Self::GetLogEvents { request_id, .. }
            | Self::ClearLogBuffer { request_id, .. }
            | Self::LoadLogSessionHistory { request_id, .. }
            | Self::RenderLogExport { request_id, .. }
            | Self::DecideApproval { request_id, .. }
            | Self::StartMcp { request_id, .. }
            | Self::StopMcp { request_id }
            | Self::WatchDependency { request_id, .. }
            | Self::SetDependencyPath { request_id, .. }
            | Self::ConfigureOpenAiTunnel { request_id, .. }
            | Self::SaveOpenAiTunnelKey { request_id, .. }
            | Self::ConfigureSavedOpenAiTunnel { request_id, .. }
            | Self::StartTunnel { request_id, .. }
            | Self::StopTunnel { request_id }
            | Self::ConfirmTunnelUpdate { request_id, .. } => *request_id,
        }
    }
}

fn desktop_reply(request_id: u64, result: Result<Value>) -> Value {
    match result {
        Ok(value) => json!({ "requestId": request_id, "value": value }),
        Err(error) => json!({ "requestId": request_id, "error": {
            "code": error.code(), "message": error.to_string()
        } }),
    }
}

pub(crate) fn encode_desktop_reply(request_id: u64, reply: &Value) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(reply).map_err(|_| RuntimeError::Unavailable)?;
    if bytes.len() >= MAX_DESKTOP_REPLY_BYTES {
        let error = RuntimeError::Limit("Desktop IPC reply exceeds its size limit".to_owned());
        return serde_json::to_vec(&desktop_reply(request_id, Err(error)))
            .map_err(|_| RuntimeError::Unavailable);
    }
    Ok(bytes)
}

impl ProfileHost {
    fn initialize_desktop(&mut self) -> Result<()> {
        if !self.desktop_initialized {
            #[cfg(windows)]
            self.remote_mcp.initialize_legacy(&self.state);
            #[cfg(windows)]
            settings::sync_installed_launch_at_startup(&self.state);
            self.resume_dependency_checks();
            self.watcher.resume(&self.state)?;
            self.desktop_initialized = true;
        }
        Ok(())
    }

    async fn prepare_app_update(&mut self) -> Result<()> {
        if self.update_guard.is_some() {
            return Err(RuntimeError::Conflict(
                "An app update is already in progress".to_owned(),
            ));
        }
        let guard = self
            .state
            .mcp_handoff
            .clone()
            .try_write_owned()
            .map_err(|_| {
                RuntimeError::Conflict("Active MCP work must finish before updating".to_owned())
            })?;
        if !self.state.activity.view()?.0.is_empty() {
            return Err(RuntimeError::Conflict(
                "Active MCP work must finish before updating".to_owned(),
            ));
        }
        let mutation_guard = self.state.mutation_gate.block_for_update()?;
        if crate::writer_lease::blocks_profile_update(&*self.state.connection()?)? {
            return Err(RuntimeError::Conflict(
                "A durable workspace writer prevents safe updating".to_owned(),
            ));
        }
        let registrations = crate::store::workspace_registrations(&*self.state.connection()?)?;
        for registration in registrations {
            let workspace = registration.workspace;
            if self.processes.has_active_in_workspace(&workspace.id).await
                || self
                    .state
                    .mcp_processes
                    .has_active_in_workspace(&workspace.id)?
                || crate::jobs::active_in_workspace(&*self.state.connection()?, &workspace.id)?
                || self.state.legacy_writer_is_active(&workspace.id)?
            {
                return Err(RuntimeError::Conflict(
                    "An active workspace process prevents safe updating".to_owned(),
                ));
            }
        }
        self.update_mutation_guard = Some(mutation_guard);
        self.update_guard = Some(guard);
        Ok(())
    }

    pub(crate) fn app_update_pending(&self) -> bool {
        self.update_guard.is_some() || *self.state.update_shutdown.borrow()
    }

    pub(crate) async fn detach_desktop(&mut self) -> Result<()> {
        // A lost attached websocket is not the authenticated close receipt
        // requested by the updater. Never publish update shutdown on detach.
        self.close_desktop_inner(false).await
    }

    pub(crate) async fn close_prepared_update(&mut self) -> Result<()> {
        if self.update_guard.is_none() {
            return Err(RuntimeError::Conflict(
                "No prepared application update owns this profile".to_owned(),
            ));
        }
        self.close_desktop().await
    }

    pub(crate) async fn close_desktop(&mut self) -> Result<()> {
        self.close_desktop_inner(true).await
    }

    async fn close_desktop_inner(&mut self, authorize_update_shutdown: bool) -> Result<()> {
        if *self.state.update_shutdown.borrow() {
            return Ok(());
        }
        let updating = self.update_guard.is_some();
        self.desktop_initialized = false;
        self.desktop_startup = true;
        self.watcher.close().await;
        let stopped =
            tokio::time::timeout(Duration::from_secs(18), self.stop_tunnel_inner(updating)).await;
        if !matches!(&stopped, Ok(Ok(_))) {
            if updating {
                // Do not authorize Setup when the tunnel supervisor could not
                // establish a clean stop. Preserve its ownership for recovery.
                self.update_guard.take();
                self.update_mutation_guard.take();
                return match stopped {
                    Ok(Err(error)) => Err(error),
                    _ => Err(RuntimeError::Conflict(
                        "The tunnel did not stop before the update deadline".to_owned(),
                    )),
                };
            }
            self.tunnel.take();
        }
        let result = self.stop_mcp().await;
        self.dependencies.clear();
        // Signal attached STDIO owners/adapters only after the desktop's own
        // services are quiescent. Keep admission closed until the owner exits.
        if result.is_ok() && authorize_update_shutdown && self.update_guard.is_some() {
            self.state.update_shutdown.send_replace(true);
        }
        self.update_guard.take();
        if !*self.state.update_shutdown.borrow() {
            self.update_mutation_guard.take();
        }
        result.map(|_| ())
    }

    async fn restore_tunnel_startup(&mut self, attempt: u32) {
        self.tunnel_startup_failure = None;
        if let Err(error) = self.resume_configured_tunnel().await {
            let provider = self
                .state
                .setting(TUNNEL_SELECTION)
                .ok()
                .flatten()
                .and_then(|stored| serde_json::from_str::<TunnelSelection>(&stored).ok())
                .map_or(Provider::TunnelClient, |selection| selection.provider);
            self.tunnel_startup_failure = Some(TunnelStatus::failure(provider, error.code()));
        }
        // Failures before the provider supervisor is created (such as a
        // temporarily unavailable config file) need the profile owner's retry.
        // Once created, the supervisor enforces the user's process retry limit.
        self.tunnel_startup_retry = self.tunnel_startup_failure.as_ref().map(|_| {
            let delay = Duration::from_secs((5u64 << attempt.min(4)).min(60));
            (
                tokio::time::Instant::now() + delay,
                attempt.saturating_add(1),
            )
        });
    }

    pub(crate) async fn resume_desktop_tunnel(&mut self) {
        self.restore_tunnel_startup(0).await;
        if self
            .remote_mcp
            .auto_start_enabled(&self.state)
            .unwrap_or(false)
        {
            let _ = self.start_remote_mcp().await;
        }
    }

    pub(crate) async fn maintain_desktop_services(&mut self) {
        #[cfg(any(windows, target_os = "linux"))]
        if self.pending_app_update_profile {
            if !crate::desktop_profile::app_update_profile_is_active(&self.data).unwrap_or(false)
                || self.initialize_desktop().is_err()
            {
                return;
            }
            self.pending_app_update_profile = false;
            self.desktop_startup = false;
            self.resume_desktop_tunnel().await;
        }
        // Do not start services in a headless STDIO-only profile or after
        // the Desktop detached. Initial restoration belongs to snapshot.
        if !self.desktop_initialized || self.desktop_startup || self.update_guard.is_some() {
            return;
        }
        if let Some((deadline, attempt)) = self.tunnel_startup_retry
            && tokio::time::Instant::now() >= deadline
        {
            self.restore_tunnel_startup(attempt).await;
        }
        let local = self
            .mcp
            .as_ref()
            .filter(|mcp| !mcp.task.is_finished())
            .map(|mcp| mcp.endpoint.url.clone());
        if !self
            .remote_mcp
            .reserve_reconnect(&self.state, local)
            .await
            .unwrap_or(false)
        {
            return;
        }
        match tokio::time::timeout(Duration::from_secs(24), self.start_remote_mcp()).await {
            Ok(Ok(_)) => (),
            Ok(Err(error)) => self.remote_mcp.reconnect_failed(error.to_string()).await,
            Err(_) => {
                self.remote_mcp
                    .reconnect_failed("Provider readiness timed out".to_owned())
                    .await
            }
        }
    }

    pub(crate) async fn desktop_request(&mut self, frame: DesktopRequest) -> (Value, bool) {
        #[cfg(any(windows, target_os = "linux"))]
        let update_preview = self.pending_app_update_profile
            && !crate::desktop_profile::app_update_profile_is_active(&self.data).unwrap_or(false);
        #[cfg(not(any(windows, target_os = "linux")))]
        let update_preview = false;
        if update_preview
            && !matches!(
                &frame,
                DesktopRequest::Snapshot { .. }
                    | DesktopRequest::GetActivitySummary { .. }
                    | DesktopRequest::ListBackups { .. }
                    | DesktopRequest::GetRecoverySummary { .. }
                    | DesktopRequest::GetRemoteMcpStatus { .. }
                    | DesktopRequest::ListProcesses { .. }
                    | DesktopRequest::GetGitSummary { .. }
            )
        {
            return (
                desktop_reply(
                    frame.id(),
                    Err(RuntimeError::Conflict(
                        "The updated profile has not been activated".to_owned(),
                    )),
                ),
                false,
            );
        }
        if *self.state.update_shutdown.borrow()
            || (self.update_guard.is_some()
                && !matches!(&frame, DesktopRequest::CancelAppUpdate { .. }))
        {
            return (
                desktop_reply(
                    frame.id(),
                    Err(RuntimeError::Conflict(
                        "lnwjud is preparing to update".to_owned(),
                    )),
                ),
                false,
            );
        }
        if !update_preview && let Err(error) = self.initialize_desktop() {
            return (desktop_reply(frame.id(), Err(error)), false);
        }
        // An early non-snapshot IPC request must not consume startup restoration.
        let resume_tunnel = !update_preview
            && matches!(&frame, DesktopRequest::Snapshot { .. })
            && std::mem::replace(&mut self.desktop_startup, false);
        self.watcher.settle().await;
        let host = self;
        let (request_id, result) = match frame {
            DesktopRequest::Snapshot { request_id } => (request_id, payload(host.snapshot())),
            DesktopRequest::SetUnrestrictedMode {
                request_id,
                enabled,
            } => (
                request_id,
                payload(settings::set_unrestricted(&host.state, enabled)),
            ),
            DesktopRequest::SetAiDeletePolicy {
                request_id,
                enabled,
                policy,
            } => (
                request_id,
                payload(settings::set_ai_delete_policy(&host.state, enabled, policy)),
            ),
            DesktopRequest::PurgeRecoveryData {
                request_id,
                category,
                user_confirmed,
            } => (
                request_id,
                payload(purge_recovery_data(&host.state, category, user_confirmed)),
            ),
            DesktopRequest::RestoreCheckpoint {
                request_id,
                workspace_id,
                checkpoint_id,
                user_confirmed,
            } => {
                let result = host
                    .registered_files(&workspace_id)
                    .and_then(|files| {
                        let _mutation = host.state.enter_unleased_mutation(&workspace_id)?;
                        if host
                            .state
                            .mcp_processes
                            .has_active_in_workspace(&workspace_id)?
                        {
                            return Err(RuntimeError::Conflict(
                                "Stop the MCP process before restoring a checkpoint".to_owned(),
                            ));
                        }
                        file_edit::restore_confirmed(
                            &host.state,
                            &files,
                            "desktop",
                            workspace_id,
                            checkpoint_id,
                            user_confirmed,
                        )
                    })
                    .map(|written| {
                        json!({
                            "restored": true,
                            "paths": [written.path],
                            "rollbackCheckpointId": written.checkpoint_id,
                        })
                    });
                (request_id, payload(result))
            }
            DesktopRequest::RestoreRecoveryItem {
                request_id,
                workspace_id,
                recovery_id,
                user_confirmed,
            } => {
                let selected = match host.project_snapshot() {
                    Ok(snapshot) => snapshot.selected_workspace_id,
                    Err(error) => return (desktop_reply(request_id, Err(error)), resume_tunnel),
                };
                let result = if selected.as_deref() != Some(workspace_id.as_str()) {
                    Err(RuntimeError::Denied(
                        "Recovery item does not belong to the selected workspace".to_owned(),
                    ))
                } else if host.processes.has_active_in_workspace(&workspace_id).await {
                    Err(RuntimeError::Conflict(
                        "Stop the workspace process before restoring recovery data".to_owned(),
                    ))
                } else {
                    desktop_ext::restore_recovery_item(
                        &host.state,
                        desktop_ext::RestoreRecoveryArgs {
                            workspace_id,
                            recovery_id,
                            user_confirmed,
                        },
                    )
                };
                (request_id, payload(result))
            }
            DesktopRequest::ClearWorkLog {
                request_id,
                workspace_id,
                session_id,
            } => (
                request_id,
                payload(clear_work_log(&host.state, workspace_id, session_id)),
            ),
            DesktopRequest::GetCallHistory {
                request_id,
                workspace_id,
                goal_id,
                tool_name,
                transport,
                since,
                until,
                limit,
                cursor,
            } => (
                request_id,
                payload(desktop_ext::call_history(
                    &host.state,
                    desktop_ext::CallHistoryArgs {
                        workspace_id,
                        goal_id,
                        tool_name,
                        transport,
                        since,
                        until,
                        limit,
                        cursor,
                    },
                )),
            ),
            DesktopRequest::GetDoctorGoals {
                request_id,
                workspace_id,
                view,
            } => (
                request_id,
                payload(desktop_ext::doctor_goals(
                    &host.state,
                    desktop_ext::DoctorGoalsArgs { workspace_id, view },
                )),
            ),
            DesktopRequest::GetTaskResult {
                request_id,
                workspace_id,
                goal_id,
            } => (
                request_id,
                payload(desktop_ext::task_result(
                    &host.state,
                    desktop_ext::TaskResultArgs {
                        workspace_id,
                        goal_id,
                    },
                )),
            ),
            DesktopRequest::GetResourceSnapshot {
                request_id,
                workspace_id,
                goal_id,
            } => (
                request_id,
                payload(desktop_ext::resource_snapshot(
                    &host.state,
                    desktop_ext::ResourceSnapshotArgs {
                        workspace_id,
                        goal_id,
                    },
                )),
            ),
            DesktopRequest::ResolveActivityTargetDetail {
                request_id,
                detail_ref,
            } => (
                request_id,
                payload(desktop_ext::resolve_activity_detail(
                    &host.state,
                    desktop_ext::DetailRefArgs { detail_ref },
                )),
            ),
            DesktopRequest::SearchActivityTargetDetails {
                request_id,
                query,
                candidates,
            } => (
                request_id,
                payload(desktop_ext::search_activity_details(
                    &host.state,
                    desktop_ext::ActivitySearchArgs { query, candidates },
                )),
            ),
            DesktopRequest::InspectWorkflowChoices {
                request_id,
                workspace_id,
                file_path,
            } => (
                request_id,
                payload(crate::workflows::inspect(
                    &host.state,
                    crate::workflows::InspectArgs {
                        workspace_id,
                        file_path,
                    },
                )),
            ),
            DesktopRequest::GenerateWorkflowMapping {
                request_id,
                workspace_id,
                template_path,
                sheet,
            } => (
                request_id,
                payload(crate::workflows::generate_mapping(
                    &host.state,
                    crate::workflows::MappingArgs {
                        workspace_id,
                        template_path,
                        sheet,
                    },
                )),
            ),
            DesktopRequest::ListWorkflowTemplates {
                request_id,
                workspace_id,
            } => (
                request_id,
                payload(crate::workflows::list(
                    &host.state,
                    crate::workflows::WorkspaceArgs { workspace_id },
                )),
            ),
            DesktopRequest::PrepareWorkflow {
                request_id,
                workspace_id,
                template_id,
                inputs,
            } => (
                request_id,
                payload(crate::workflows::prepare(
                    &host.state,
                    crate::workflows::PrepareArgs {
                        workspace_id,
                        template_id,
                        inputs,
                    },
                )),
            ),
            DesktopRequest::ListProcesses { request_id } => {
                (request_id, payload(Ok(host.processes.list().await)))
            }
            DesktopRequest::StartProcess {
                request_id,
                workspace_id,
                mode,
            } => {
                let fixture = mode == "fixture";
                let result = if mode == "fixture" || mode == "project-dev" {
                    host.processes
                        .start(&host.state, &workspace_id, fixture)
                        .await
                } else {
                    Err(RuntimeError::Input("Invalid IPC payload: mode".to_owned()))
                };
                (request_id, payload(result))
            }
            DesktopRequest::StopProcess {
                request_id,
                process_id,
            } => (request_id, payload(host.processes.stop(&process_id).await)),
            DesktopRequest::BeginTunnelOAuthLogin { request_id } => {
                (request_id, payload(Ok(tunnel_oauth_status("idle"))))
            }
            DesktopRequest::GetTunnelOAuthLoginStatus { request_id } => {
                (request_id, payload(Ok(tunnel_oauth_status("idle"))))
            }
            DesktopRequest::CancelTunnelOAuthLogin { request_id } => {
                (request_id, payload(Ok(tunnel_oauth_status("idle"))))
            }
            DesktopRequest::SwitchTunnelAuthToLegacy { request_id } => {
                (request_id, payload(Ok(json!({ "changed": true }))))
            }
            DesktopRequest::LogoutTunnelOAuth { request_id } => {
                (request_id, payload(Ok(json!({ "loggedOut": true }))))
            }
            DesktopRequest::GetRemoteMcpStatus { request_id } => {
                let local = host.mcp.as_ref().map(|mcp| mcp.endpoint.url.clone());
                (
                    request_id,
                    payload(host.remote_mcp.status(&host.state, local).await),
                )
            }
            DesktopRequest::InstallRemoteMcpProvider { request_id } => {
                let local = host.mcp.as_ref().map(|mcp| mcp.endpoint.url.clone());
                (
                    request_id,
                    payload(host.remote_mcp.install(&host.state, local).await),
                )
            }
            DesktopRequest::SaveRemoteMcpAuthtoken {
                request_id,
                authtoken,
            } => {
                let local = host.mcp.as_ref().map(|mcp| mcp.endpoint.url.clone());
                (
                    request_id,
                    payload(
                        host.remote_mcp
                            .save_token(&host.state, local, &authtoken)
                            .await,
                    ),
                )
            }
            DesktopRequest::SetRemoteMcpPublicOrigin {
                request_id,
                public_origin,
            } => {
                let local = host.mcp.as_ref().map(|mcp| mcp.endpoint.url.clone());
                (
                    request_id,
                    payload(
                        host.remote_mcp
                            .set_origin(&host.state, local, &public_origin)
                            .await,
                    ),
                )
            }
            DesktopRequest::SetRemoteMcpTransport {
                request_id,
                transport,
            } => {
                let local = host.mcp.as_ref().map(|mcp| mcp.endpoint.url.clone());
                (
                    request_id,
                    payload(
                        host.remote_mcp
                            .set_transport(&host.state, local, &transport)
                            .await,
                    ),
                )
            }
            DesktopRequest::StartRemoteMcp { request_id } => {
                (request_id, payload(host.start_remote_mcp().await))
            }
            DesktopRequest::StopRemoteMcp { request_id } => {
                let local = host.mcp.as_ref().map(|mcp| mcp.endpoint.url.clone());
                (
                    request_id,
                    payload(host.remote_mcp.stop(&host.state, local).await),
                )
            }
            DesktopRequest::ResetRemoteMcpOAuth { request_id } => {
                let local = host.mcp.as_ref().map(|mcp| mcp.endpoint.url.clone());
                (
                    request_id,
                    payload(host.remote_mcp.reset(&host.state, local).await),
                )
            }
            DesktopRequest::FactoryReset {
                request_id,
                user_confirmed,
            } => {
                let result = if !user_confirmed {
                    Err(RuntimeError::Input(
                        "Factory reset requires explicit confirmation".to_owned(),
                    ))
                } else {
                    fs::write(host.data.join(FACTORY_RESET_MARKER), b"{\"version\":1}\n")
                        .map(|()| json!({ "accepted": true }))
                        .map_err(RuntimeError::from)
                };
                (request_id, payload(result))
            }
            DesktopRequest::InstallUpdate { request_id } => (
                request_id,
                payload(Ok(json!({
                    "accepted": false,
                    "message": "Automatic installation is disabled in this build. Download the signed Setup from GitHub Releases.",
                }))),
            ),
            DesktopRequest::GetMutationApprovalPrompt { request_id } => {
                (request_id, payload(Ok(Value::Null)))
            }
            DesktopRequest::ResolveMutationApprovalPrompt {
                request_id,
                approved,
            } => {
                let _ = approved;
                (request_id, payload(Ok(json!({ "accepted": false }))))
            }
            DesktopRequest::LaunchManagedBrowser { request_id } => (
                request_id,
                payload(crate::browser::launch(&host.state).await),
            ),
            DesktopRequest::InstallPdfProvider { request_id } => {
                (request_id, payload(crate::pdf::install(&host.state).await))
            }
            DesktopRequest::ExportWorkLog {
                request_id,
                row_ids,
                locale,
            } => (
                request_id,
                payload(desktop_ext::export_work_log(
                    &host.state,
                    &row_ids,
                    locale.as_deref().unwrap_or("en"),
                )),
            ),
            DesktopRequest::CaptureIncident { request_id } => {
                let result = (|| -> Result<Value> {
                    let snapshot = serde_json::to_value(host.snapshot()?)
                        .map_err(|_| RuntimeError::Unavailable)?;
                    let logs = host.logs.snapshot(&host.state)?;
                    Ok(json!({
                        "schemaVersion": 3,
                        "capturedAt": time::OffsetDateTime::now_utc()
                            .format(&time::format_description::well_known::Rfc3339)
                            .map_err(|_| RuntimeError::Unavailable)?,
                        "appVersion": env!("CARGO_PKG_VERSION"),
                        "classification": "user_reported",
                        "reasons": ["Desktop incident export"],
                        "snapshot": snapshot,
                        "logs": logs,
                        "audit": desktop_ext::incident_rows(&host.state)?,
                    }))
                })();
                (request_id, payload(result))
            }
            DesktopRequest::RestoreTaskCheckpoint {
                request_id,
                workspace_id,
                goal_id,
                goal_revision,
                checkpoint_id,
                expected_current_hashes,
                user_confirmed,
            } => {
                let selected = match host.project_snapshot() {
                    Ok(snapshot) => snapshot.selected_workspace_id,
                    Err(error) => return (desktop_reply(request_id, Err(error)), resume_tunnel),
                };
                let result = if selected.as_deref() != Some(workspace_id.as_str()) {
                    Err(RuntimeError::Denied(
                        "Goal does not belong to the selected workspace".to_owned(),
                    ))
                } else if host.processes.has_active_in_workspace(&workspace_id).await {
                    Err(RuntimeError::Conflict(
                        "Stop the workspace process before restoring a checkpoint".to_owned(),
                    ))
                } else {
                    desktop_ext::restore_task_checkpoint(
                        &host.state,
                        desktop_ext::RestoreTaskArgs {
                            workspace_id,
                            goal_id,
                            goal_revision,
                            checkpoint_id,
                            expected_current_hashes,
                            user_confirmed,
                        },
                    )
                };
                (request_id, payload(result))
            }
            DesktopRequest::CancelOwnedGoalTask {
                request_id,
                workspace_id,
                goal_id,
                task_id,
                provider,
                user_confirmed,
            } => (
                request_id,
                payload(desktop_ext::cancel_goal_task(
                    &host.state,
                    desktop_ext::CancelTaskArgs {
                        workspace_id,
                        goal_id,
                        task_id,
                        provider,
                        user_confirmed,
                    },
                )),
            ),
            DesktopRequest::GetRecoverySummary {
                request_id,
                workspace_id,
            } => (
                request_id,
                payload(desktop_ext::recovery_summary(
                    &host.state,
                    desktop_ext::RecoverySummaryArgs { workspace_id },
                )),
            ),
            DesktopRequest::AddProject { request_id, path } => {
                (request_id, payload(host.add_project(&path)))
            }
            DesktopRequest::SetProjectAccess {
                request_id,
                workspace_id,
                enabled,
            } => (
                request_id,
                payload(
                    host.set_project_access(&workspace_id, enabled)
                        .map(|()| true),
                ),
            ),
            DesktopRequest::SelectWorkspace {
                request_id,
                workspace_id,
            } => (request_id, payload(host.select_workspace(&workspace_id))),
            DesktopRequest::SetWorkspaceArchived {
                request_id,
                workspace_id,
                archived,
            } => (
                request_id,
                payload(host.set_workspace_archived(&workspace_id, archived)),
            ),
            DesktopRequest::DeleteWorkspace {
                request_id,
                workspace_id,
                user_confirmed,
            } => (
                request_id,
                payload(host.delete_workspace(&workspace_id, user_confirmed)),
            ),
            DesktopRequest::CreateBackup { request_id } => {
                (request_id, payload(backup::create(&host.state)))
            }
            DesktopRequest::ListBackups { request_id } => {
                (request_id, payload(backup::list(&host.state)))
            }
            DesktopRequest::PrepareBackupRestore {
                request_id,
                backup_id,
            } => (
                request_id,
                payload(
                    host.allow_backup_restore()
                        .and_then(|()| backup_restore::inspect(&host.state, backup_id)),
                ),
            ),
            DesktopRequest::ScheduleNativeBackupRestore {
                request_id,
                backup_id,
                expected_sha256,
                user_confirmed,
            } => (
                request_id,
                host.allow_backup_restore()
                    .and_then(|()| {
                        backup_restore::schedule(
                            &host.state,
                            backup_id,
                            &expected_sha256,
                            user_confirmed,
                        )
                    })
                    .map(|()| json!({"scheduled":true,"restartRequired":true})),
            ),
            DesktopRequest::SetLocale { request_id, locale } => {
                (request_id, payload(host.set_locale(locale).map(|()| true)))
            }
            DesktopRequest::SetUserSettings {
                request_id,
                settings,
            } => (request_id, payload(settings::save(&host.state, settings))),
            DesktopRequest::SetPermissionProfile {
                request_id,
                profile,
            } => (
                request_id,
                payload(settings::set_desktop_profile(&host.state, profile)),
            ),
            DesktopRequest::SetStdioPolicy {
                request_id,
                profile,
                strict_roots,
                allowed_roots,
            } => (
                request_id,
                payload(settings::set_stdio_policy(
                    &host.state,
                    profile,
                    strict_roots,
                    allowed_roots,
                )),
            ),
            DesktopRequest::SetEngineeringEnabled {
                request_id,
                enabled,
            } => (
                request_id,
                payload(engineering::set_enabled(&host.state, enabled).map(|()| true)),
            ),
            DesktopRequest::SetOptionalProvider {
                request_id,
                provider,
                enabled,
            } => (
                request_id,
                payload(optional_tools::set_enabled(&host.state, provider, enabled).map(|()| true)),
            ),
            DesktopRequest::SetWatcherEnabled {
                request_id,
                enabled,
                renew_pairing,
            } => (
                request_id,
                payload(
                    host.watcher
                        .set_enabled(&host.state, enabled, renew_pairing)
                        .await
                        .map(|()| true),
                ),
            ),
            DesktopRequest::OpenWatcherPairing { request_id } => {
                let result = match host.watcher.pairing_url() {
                    Ok(url) => tokio::task::spawn_blocking(move || webbrowser::open(&url))
                        .await
                        .map_err(|_| RuntimeError::Unavailable)
                        .and_then(|result| result.map(|()| true).map_err(RuntimeError::from)),
                    Err(error) => Err(error),
                };
                (request_id, payload(result))
            }
            DesktopRequest::DesktopView {
                request_id,
                page,
                workspace_id,
            } => (
                request_id,
                payload(host.desktop_view(page, workspace_id.as_deref())),
            ),
            DesktopRequest::GetGitSummary {
                request_id,
                workspace_id,
            } => (
                request_id,
                host.registered_files(&workspace_id)
                    .and_then(|files| crate::git::desktop_summary(&files)),
            ),
            DesktopRequest::GetGitDiff {
                request_id,
                workspace_id,
                path,
                staged,
            } => (
                request_id,
                host.registered_files(&workspace_id)
                    .and_then(|files| crate::git::desktop_diff(&files, path, staged)),
            ),
            DesktopRequest::GetActivitySummary { request_id } => {
                (request_id, desktop_views::activity_summary(&host.state))
            }
            DesktopRequest::PrepareAppUpdate { request_id } => (
                request_id,
                payload(host.prepare_app_update().await.map(|()| true)),
            ),
            DesktopRequest::CancelAppUpdate { request_id } => {
                host.update_guard.take();
                host.update_mutation_guard.take();
                (request_id, Ok(Value::Bool(true)))
            }
            DesktopRequest::GetNativeToolCatalog { request_id } => {
                (request_id, crate::mcp::desktop_tool_catalog(&host.state))
            }
            DesktopRequest::SetNativeToolAvailability {
                request_id,
                name,
                enabled,
            } => (
                request_id,
                crate::mcp::set_tool_availability(&host.state, &name, enabled),
            ),
            DesktopRequest::GetLogSnapshot { request_id } => {
                let phase = host
                    .tunnel
                    .as_ref()
                    .map(TunnelService::status)
                    .or_else(|| host.tunnel_startup_failure.clone())
                    .map(|status| status.phase);
                (
                    request_id,
                    host.logs
                        .observe(&host.state, phase)
                        .and_then(|()| host.logs.snapshot(&host.state)),
                )
            }
            DesktopRequest::GetLogEvents {
                request_id,
                after_id,
            } => {
                let phase = host
                    .tunnel
                    .as_ref()
                    .map(TunnelService::status)
                    .or_else(|| host.tunnel_startup_failure.clone())
                    .map(|status| status.phase);
                (request_id, host.logs.events(&host.state, phase, after_id))
            }
            DesktopRequest::ClearLogBuffer {
                request_id,
                source,
                workspace_id,
                session_id,
            } => (
                request_id,
                host.logs
                    .clear(source, workspace_id.as_deref(), session_id.as_deref()),
            ),
            DesktopRequest::LoadLogSessionHistory {
                request_id,
                workspace_id,
                session_id,
                limit,
            } => (
                request_id,
                host.logs
                    .history(&host.state, workspace_id.as_deref(), &session_id, limit),
            ),
            DesktopRequest::RenderLogExport {
                request_id,
                source,
                workspace_id,
                session_id,
                line_ids,
            } => (
                request_id,
                payload(host.logs.export(
                    source,
                    workspace_id.as_deref(),
                    session_id.as_deref(),
                    line_ids,
                )),
            ),
            DesktopRequest::DecideApproval {
                request_id,
                approval_id,
                allow,
            } => (
                request_id,
                payload(file_edit::decide(&host.state, approval_id, allow).map(|()| true)),
            ),
            DesktopRequest::PrepareEngineering {
                request_id,
                workspace_id,
                objective,
            } => (
                request_id,
                payload(host.prepare_engineering(&workspace_id, &objective)),
            ),
            DesktopRequest::StartMcp {
                request_id,
                workspace_id,
            } => (request_id, payload(host.start_mcp(&workspace_id).await)),
            DesktopRequest::StopMcp { request_id } => {
                let local = host.mcp.as_ref().map(|mcp| mcp.endpoint.url.clone());
                if let Err(error) = host.remote_mcp.stop(&host.state, local).await {
                    return (desktop_reply(request_id, Err(error)), resume_tunnel);
                }
                let result = host
                    .stop_mcp()
                    .await
                    .and_then(|stopped| host.remember_tunnel_stopped().map(|()| stopped));
                (request_id, payload(result))
            }
            DesktopRequest::WatchDependency {
                request_id,
                provider,
            } => (request_id, payload(host.watch_dependency(provider))),
            DesktopRequest::SetDependencyPath {
                request_id,
                provider,
                selection,
            } => (
                request_id,
                payload(
                    host.set_dependency_path(provider, selection)
                        .and_then(|()| host.dependency_settings()),
                ),
            ),
            DesktopRequest::ConfigureOpenAiTunnel {
                request_id,
                tunnel_id,
                runtime_key,
            } => (
                request_id,
                payload(
                    host.configure_openai(&tunnel_id, Zeroizing::new(runtime_key))
                        .await
                        .map(|()| true),
                ),
            ),
            DesktopRequest::SaveOpenAiTunnelKey {
                request_id,
                runtime_key,
            } => {
                let key = Zeroizing::new(runtime_key);
                let result = match host.allow_credential_change() {
                    Ok(()) => tunnel_credentials::save_key_only(&host.state, key).await,
                    Err(error) => Err(error),
                };
                (request_id, payload(result.map(|()| true)))
            }
            DesktopRequest::ConfigureSavedOpenAiTunnel {
                request_id,
                tunnel_id,
            } => (request_id, host.configure_saved_openai(&tunnel_id).await),
            DesktopRequest::StartTunnel {
                request_id,
                provider,
                workspace_id,
                config,
            } => (
                request_id,
                payload(host.start_tunnel(provider, &workspace_id, config).await),
            ),
            DesktopRequest::StopTunnel { request_id } => {
                let result = host
                    .stop_tunnel()
                    .await
                    .and_then(|stopped| host.remember_tunnel_stopped().map(|()| stopped));
                (request_id, payload(result))
            }
            DesktopRequest::ConfirmTunnelUpdate {
                request_id,
                approval,
                restart,
            } => (
                request_id,
                payload(host.change_tunnel(approval, restart).await),
            ),
        };
        (desktop_reply(request_id, result), resume_tunnel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn first_non_snapshot_request_does_not_consume_tunnel_startup() -> Result<()> {
        let data = tempfile::tempdir()?;
        let mut host = ProfileHost::open(data.path())?;
        host.desktop_initialized = true;
        let (_, resume) = host
            .desktop_request(DesktopRequest::SetUnrestrictedMode {
                request_id: 1,
                enabled: false,
            })
            .await;
        assert!(!resume);
        let (_, resume) = host
            .desktop_request(DesktopRequest::Snapshot { request_id: 2 })
            .await;
        assert!(resume);
        let (_, resume) = host
            .desktop_request(DesktopRequest::Snapshot { request_id: 3 })
            .await;
        assert!(!resume);
        host.remember_tunnel_stopped()?;
        {
            let connection = host.state.connection()?;
            crate::store::write_setting(&connection, TUNNEL_RECONNECT, "true")?;
        }
        host.resume_configured_tunnel().await?;
        assert!(host.tunnel.is_none());
        assert_eq!(
            host.state.setting(TUNNEL_DESIRED)?.as_deref(),
            Some("stopped")
        );
        Ok(())
    }

    #[tokio::test]
    async fn desktop_retries_tunnel_startup_when_the_saved_config_becomes_available() -> Result<()>
    {
        let data = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let mut host = ProfileHost::open(data.path())?;
        let workspace = host.state.register_workspace(project.path())?;
        let config = data.path().join("tunnel.yaml");
        {
            use crate::store::write_setting;
            let database = host.state.connection()?;
            write_setting(
                &database,
                ACTIVE_WORKSPACES,
                &json!([&workspace.id]).to_string(),
            )?;
            write_setting(&database, TUNNEL_RECONNECT, "true")?;
            write_setting(&database, TUNNEL_DESIRED, "running")?;
            write_setting(
                &database,
                TUNNEL_SELECTION,
                &json!({"provider":"cloudflare","workspaceId":workspace.id,"config":config})
                    .to_string(),
            )?;
            // Exercise profile, listener and supervisor startup without
            // downloading or launching a provider executable.
            write_setting(
                &database,
                Provider::Cloudflare.setting(),
                &data.path().join("missing-cloudflared").to_string_lossy(),
            )?;
        }
        host.desktop_initialized = true;
        host.desktop_startup = false;
        host.resume_desktop_tunnel().await;
        assert!(host.tunnel_startup_failure.is_some());
        assert!(host.tunnel.is_none());
        let (_, next_attempt) = host.tunnel_startup_retry.unwrap();
        fs::write(&config, "fixture")?;
        host.tunnel_startup_retry = Some((tokio::time::Instant::now(), next_attempt));
        host.maintain_desktop_services().await;
        assert!(host.tunnel.is_some());
        assert!(host.tunnel_startup_failure.is_none());
        assert!(host.tunnel_startup_retry.is_none());
        host.stop_mcp().await?;
        Ok(())
    }

    #[test]
    fn clearing_work_log_is_persistent_and_preserves_audit_evidence() -> Result<()> {
        let data = tempfile::tempdir()?;
        let store = Store::open(data.path())?;
        {
            let connection = store.connection()?;
            for (id, workspace, session) in
                [("a", "w1", "s1"), ("b", "w1", "s2"), ("c", "w2", "s3")]
            {
                let metadata = json!({
                    "toolName": "read_file", "callId": id, "phase": "completed",
                    "sessionId": session, "activityTargetDetail": {"kind": "details", "items": ["README.md", "startLine=1"]}
                });
                connection.execute(
                    "INSERT INTO native_audit_events (id,timestamp,actor_id,actor_name,workspace_id,action,result_code,duration_ms,metadata_json)
                     VALUES (?1,'2020-01-01T00:00:00Z','test','test',?2,'mcp_tool:read_file','SUCCESS',1,?3)",
                    rusqlite::params![id, workspace, metadata.to_string()],
                )?;
            }
        }
        clear_work_log(&store, None, Some("s1".into()))?;
        {
            let connection = store.connection()?;
            let rows = crate::desktop_ext::native_work_log_rows(&connection, None, None, 20)?;
            assert_eq!(rows.len(), 2);
            assert!(rows.iter().all(|row| row["sessionId"] != "s1"));
            assert!(rows.iter().all(|row| row["targetDetail"]["itemCount"] == 2));
        }
        clear_work_log(&store, Some("w1".into()), None)?;
        {
            let connection = store.connection()?;
            let rows = crate::desktop_ext::native_work_log_rows(&connection, None, None, 20)?;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["workspaceId"], "w2");
        }
        clear_work_log(&store, None, None)?;
        drop(store);
        let store = Store::open(data.path())?;
        let connection = store.connection()?;
        assert!(crate::desktop_ext::native_work_log_rows(&connection, None, None, 20)?.is_empty());
        let retained: i64 =
            connection.query_row("SELECT count(*) FROM native_audit_events", [], |row| {
                row.get(0)
            })?;
        assert_eq!(retained, 3);
        connection.execute(
            "INSERT INTO native_audit_events (id,timestamp,actor_id,actor_name,workspace_id,action,result_code,duration_ms,metadata_json)
             VALUES ('d','2099-01-01T00:00:00Z','test','test','w1','mcp_tool:read_file','SUCCESS',1,'{\"toolName\":\"read_file\",\"callId\":\"d\",\"phase\":\"completed\",\"sessionId\":\"s1\"}')",
            [],
        )?;
        assert_eq!(
            crate::desktop_ext::native_work_log_rows(&connection, None, None, 20)?.len(),
            1
        );
        Ok(())
    }

    #[tokio::test]
    async fn desktop_reuses_the_owned_profile_and_reports_only_current_workspace_ids() -> Result<()>
    {
        let data = tempfile::tempdir()?;
        let workspace = tempfile::tempdir()?;
        let host = ProfileHost::open(data.path())?;
        assert!(ProfileHost::open(data.path()).is_err());
        let project = host.state.register_workspace(workspace.path())?;
        let active = serde_json::json!(["removed", &project.id, &project.id]).to_string();
        host.state.connection()?.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)",
            (ACTIVE_WORKSPACES, active),
        )?;

        let input = b"{\"command\":\"snapshot\",\"requestId\":42}\n{\"command\":\"snapshot\",\"requestId\":43}\n";
        let mut output = Vec::new();
        drop(host);
        serve_desktop(data.path(), &input[..], &mut output).await?;
        let frames: Vec<_> = output
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(serde_json::from_slice::<serde_json::Value>)
            .collect::<serde_json::Result<_>>()
            .expect("valid response frames");
        for (index, response) in frames.iter().enumerate() {
            assert_eq!(response["requestId"], 42 + index);
            assert_eq!(response["value"]["workspaces"][0]["id"], project.id);
            assert_eq!(
                response["value"]["activeWorkspaces"],
                serde_json::json!([project.id])
            );
        }
        assert_eq!(frames.len(), 2);
        assert!(ProfileHost::open(data.path()).is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn desktop_starts_and_stops_mcp_on_the_same_profile() -> Result<()> {
        let data = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let mut host = ProfileHost::open(data.path())?;
        let workspace = host.state.register_workspace(project.path())?;
        assert!(matches!(
            host.start_mcp(&workspace.id).await,
            Err(RuntimeError::Denied(_))
        ));
        host.state.connection()?.execute(
            "INSERT INTO settings VALUES (?1, ?2)",
            (ACTIVE_WORKSPACES, json!([&workspace.id]).to_string()),
        )?;
        let endpoint = host.start_mcp(&workspace.id).await?;
        assert_eq!(host.snapshot()?.mcp_url, Some(endpoint.url.clone()));
        let repeat = host.start_mcp(&workspace.id).await?;
        assert!(endpoint.url == repeat.url && endpoint.access_token == repeat.access_token);

        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()?;
        let initialize = json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "clientInfo": { "name": "desktop-fixture", "version": "1.0.0" },
                "capabilities": {}, "protocolVersion": "2025-11-25" }
        })
        .to_string();
        let request = || {
            client
                .post(&endpoint.url)
                .header("accept", "application/json, text/event-stream")
                .header("content-type", "application/json")
                .body(initialize.clone())
        };
        assert_eq!(
            request().send().await?.status(),
            reqwest::StatusCode::UNAUTHORIZED
        );
        let response = request().bearer_auth(&endpoint.access_token).send().await?;
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        assert!(response.text().await?.contains("2025-11-25"));

        assert!(host.stop_mcp().await?);
        assert!(!host.stop_mcp().await?);
        assert!(host.snapshot()?.mcp_url.is_none());
        let url = reqwest::Url::parse(&endpoint.url).expect("localhost endpoint");
        let port = url.port().expect("dedicated port");
        assert!(
            tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    #[cfg(any(windows, target_os = "linux"))]
    async fn activated_update_profile_resumes_configured_local_mcp() -> Result<()> {
        let root = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let original = crate::desktop_profile::initialize_isolated(root.path(), None, None)?;
        let mut previous = ProfileHost::open(&original.data_path)?;
        let workspace = previous.state.register_workspace(project.path())?;
        crate::store::write_setting(
            &*previous.state.connection()?,
            ACTIVE_WORKSPACES,
            &json!([&workspace.id]).to_string(),
        )?;
        previous
            .remote_mcp
            .set_transport(&previous.state, None, "local")
            .await?;
        assert_eq!(previous.start_remote_mcp().await?["state"], "running");
        previous.prepare_app_update().await?;
        previous.close_prepared_update().await?;
        drop(previous);

        let update = crate::desktop_profile::AppUpdateProfile::prepare(root.path())?;
        let mut candidate = ProfileHost::open(update.candidate_path())?;
        candidate.maintain_desktop_services().await;
        assert!(candidate.mcp.is_none());
        update.promote()?;
        candidate.maintain_desktop_services().await;
        let running = candidate.mcp.as_ref().ok_or(RuntimeError::Unavailable)?;
        assert_eq!(running.workspace_id, workspace.id);
        let status = candidate
            .remote_mcp
            .status(&candidate.state, Some(running.endpoint.url.clone()))
            .await?;
        assert_eq!(status["state"], "running");
        assert_eq!(status["transport"], "local");
        assert_eq!(status["autoStartEnabled"], true);
        assert!(status["publicMcpUrl"].is_null());
        candidate.close_desktop().await?;
        Ok(())
    }

    #[tokio::test]
    async fn app_update_blocks_new_mcp_calls_until_cancelled_or_closed() -> Result<()> {
        let data = tempfile::tempdir()?;
        let mut host = ProfileHost::open(data.path())?;
        let tracker = host.state.mcp_handoff.clone();
        let active = tracker.clone().try_read_owned().unwrap();
        assert!(host.prepare_app_update().await.is_err());
        drop(active);
        let other = Store::open(data.path())?;
        let permit = other.mutation_gate.enter("workspace-a")?;
        assert!(host.prepare_app_update().await.is_err());
        drop(permit);
        host.prepare_app_update().await?;
        assert!(other.mutation_gate.try_enter("workspace-b")?.is_none());
        assert!(tracker.clone().try_read_owned().is_err());
        let (reply, _) = host
            .desktop_request(DesktopRequest::Snapshot { request_id: 1 })
            .await;
        assert_eq!(reply["error"]["code"], "CONFLICT");
        let (_, _) = host
            .desktop_request(DesktopRequest::CancelAppUpdate { request_id: 2 })
            .await;
        assert!(tracker.clone().try_read_owned().is_ok());
        assert!(other.mutation_gate.try_enter("workspace-b")?.is_some());
        host.prepare_app_update().await?;
        host.close_desktop().await?;
        assert!(tracker.try_read_owned().is_ok());
        assert!(other.mutation_gate.try_enter("workspace-b")?.is_none());
        drop(host);
        assert!(other.mutation_gate.try_enter("workspace-b")?.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn app_update_retains_durable_writer_until_verified_settlement() -> Result<()> {
        let data = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let mut host = ProfileHost::open(data.path())?;
        let other = Store::open(data.path())?;
        let workspace = other.register_workspace(project.path())?.id;
        let acquired =
            crate::writer_lease::acquire(&other, &workspace, "client", "session", 60, false)?;
        let proof: crate::writer_lease::Proof = serde_json::from_value(acquired).unwrap();
        assert!(matches!(
            host.prepare_app_update().await,
            Err(RuntimeError::Conflict(_))
        ));
        let call = uuid::Uuid::new_v4();
        let generation = crate::writer_lease::begin(
            &other,
            &workspace,
            "client",
            "session",
            call,
            Some(&proof),
        )?;
        other
            .connection()?
            .execute("UPDATE native_writer_leases SET expires_ms=0", [])?;
        // A restarted process may have lost its lock, but the durable call remains.
        drop(other);
        assert!(matches!(
            host.prepare_app_update().await,
            Err(RuntimeError::Conflict(_))
        ));
        let reopened = Store::open(data.path())?;
        crate::writer_lease::settle(&reopened, &workspace, "client", "session", call, generation)?;
        host.prepare_app_update().await?;
        Ok(())
    }

    #[tokio::test]
    async fn update_shutdown_is_not_authorized_by_an_unexpected_detach() -> Result<()> {
        let data = tempfile::tempdir()?;
        let mut host = ProfileHost::open(data.path())?;
        host.prepare_app_update().await?;
        host.detach_desktop().await?;
        assert!(!*host.state.update_shutdown.borrow());
        assert!(!host.app_update_pending());
        assert!(host.state.mcp_handoff.clone().try_read_owned().is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn update_shutdown_refuses_to_discard_a_tunnel_without_a_stop_receipt() -> Result<()> {
        let data = tempfile::tempdir()?;
        let mut host = ProfileHost::open(data.path())?;
        host.tunnel = Some(TunnelService::fixture_refusing_stop());
        host.prepare_app_update().await?;
        assert!(matches!(
            host.close_prepared_update().await,
            Err(RuntimeError::Conflict(_))
        ));
        assert!(!*host.state.update_shutdown.borrow());
        assert!(host.tunnel.as_ref().is_some_and(TunnelService::is_active));
        assert!(!host.app_update_pending());
        assert!(host.state.mcp_handoff.clone().try_read_owned().is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn remote_maintenance_restores_only_desired_desktop_service() -> Result<()> {
        let data = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let mut host = ProfileHost::open(data.path())?;
        let workspace = host.state.register_workspace(project.path())?;
        host.state.connection()?.execute(
            "INSERT INTO settings VALUES (?1, ?2)",
            (ACTIVE_WORKSPACES, json!([&workspace.id]).to_string()),
        )?;
        host.remote_mcp
            .set_transport(&host.state, None, "local")
            .await?;
        host.start_remote_mcp().await?;
        host.stop_mcp().await?;
        // No desktop has initialized: no background service should start.
        host.maintain_desktop_services().await;
        assert!(host.snapshot()?.mcp_url.is_none());
        host.desktop_initialized = true;
        host.desktop_startup = false;
        host.maintain_desktop_services().await;
        assert!(host.snapshot()?.mcp_url.is_some());
        let local = host.snapshot()?.mcp_url;
        assert_eq!(
            host.remote_mcp.status(&host.state, local.clone()).await?["state"],
            "running"
        );
        host.remote_mcp.stop(&host.state, local).await?;
        host.stop_mcp().await?;
        host.maintain_desktop_services().await;
        assert!(host.snapshot()?.mcp_url.is_none());
        Ok(())
    }

    #[test]
    fn stdio_command_quotes_paths_for_each_platform() {
        let executable = Path::new(r"C:\Program Files\lnwjud\lnwjud-runtime.exe");
        let data = Path::new(r"C:\Users\User\AppData\Roaming\lnwjud");
        let workspace = Path::new(r"C:\Users\User\My Project");
        assert_eq!(
            stdio_command_for(executable, data, workspace, true).unwrap(),
            r#""C:\Program Files\lnwjud\lnwjud-runtime.exe" --mcp-stdio --data-path "C:\Users\User\AppData\Roaming\lnwjud" --workspace "C:\Users\User\My Project""#
        );
        assert_eq!(
            stdio_command_for(
                Path::new("/opt/lnwjud"),
                Path::new("/home/a b"),
                Path::new("/work/p"),
                false
            )
            .unwrap(),
            "'/opt/lnwjud' --mcp-stdio --data-path '/home/a b' --workspace '/work/p'"
        );
    }

    #[test]
    fn explicit_manual_paths_keep_their_value_across_profile_restarts() -> Result<()> {
        let data = tempfile::tempdir()?;
        let mut host = ProfileHost::open(data.path())?;
        let manual = data
            .path()
            .join("Path set by the user")
            .join("tunnel-client");
        assert!(
            host.set_dependency_path(
                Provider::TunnelClient,
                SelectDependencyPath::Manual {
                    path: PathBuf::from("relative/tunnel-client"),
                }
            )
            .is_err()
        );
        assert!(matches!(
            host.dependency_settings()?.get(&Provider::TunnelClient),
            Some(DependencySetting::Auto)
        ));

        host.set_dependency_path(
            Provider::TunnelClient,
            SelectDependencyPath::Manual {
                path: manual.clone(),
            },
        )?;
        drop(host);
        let mut reopened = ProfileHost::open(data.path())?;
        let settings = reopened.dependency_settings()?;
        assert!(matches!(settings.get(&Provider::TunnelClient),
            Some(DependencySetting::Manual { path, present: false }) if path == &manual));
        assert!(matches!(
            settings.get(&Provider::Cloudflare),
            Some(DependencySetting::Auto)
        ));
        reopened.set_dependency_path(Provider::TunnelClient, SelectDependencyPath::Auto)?;
        assert!(
            reopened
                .state
                .setting(Provider::TunnelClient.setting())?
                .is_none()
        );
        Ok(())
    }

    #[tokio::test]
    async fn oversized_desktop_requests_fail_without_waiting_for_a_newline() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let data = vec![b'x'; MAX_REQUEST_BYTES + 1];
        let mut output = Vec::new();
        assert!(matches!(
            serve_desktop(dir.path(), &data[..], &mut output).await,
            Err(RuntimeError::Limit(_))
        ));
        assert!(output.is_empty());
        Ok(())
    }
}
#[test]
fn startup_leaves_a_pending_factory_reset_alone_when_another_process_owns_the_profile() -> Result<()>
{
    let sandbox = tempfile::tempdir()?;
    let path = dunce::canonicalize(sandbox.path())?;
    let retained = path.join("user-data.json");
    fs::write(&retained, b"unchanged while owned")?;
    fs::write(path.join(FACTORY_RESET_MARKER), b"pending")?;
    let owner = crate::desktop_profile::lock_profile_host(&path)?;
    assert!(matches!(
        ProfileHost::open(&path),
        Err(RuntimeError::ProfileLocked)
    ));
    assert_eq!(fs::read(&retained)?, b"unchanged while owned");
    drop(owner);
    let reset_host = ProfileHost::open(&path)?;
    assert!(!retained.try_exists()?);
    assert!(
        path.join(crate::desktop_profile::PROFILE_HOST_LOCK)
            .try_exists()?
    );
    drop(reset_host);
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
async fn update_preview_can_render_the_dashboard_without_starting_or_mutating_the_profile()
-> Result<()> {
    let directory = tempfile::tempdir()?;
    let root = dunce::canonicalize(directory.path())?;
    crate::desktop_profile::initialize_isolated(&root, None, None)?;
    let staging = crate::desktop_profile::AppUpdateProfile::prepare(&root)?;
    let mut candidate = ProfileHost::open(staging.candidate_path())?;
    for request in [
        DesktopRequest::Snapshot { request_id: 1 },
        DesktopRequest::GetActivitySummary { request_id: 2 },
        DesktopRequest::ListBackups { request_id: 3 },
    ] {
        let (reply, resumes) = candidate.desktop_request(request).await;
        assert!(reply.get("value").is_some(), "{reply:?}");
        assert!(!resumes);
    }
    let (reply, _) = candidate
        .desktop_request(DesktopRequest::SetLocale {
            request_id: 4,
            locale: Locale::En,
        })
        .await;
    assert_eq!(reply["error"]["code"], "CONFLICT");
    assert!(!candidate.desktop_initialized);
    assert!(candidate.desktop_startup);
    staging.promote()?;
    let (reply, _) = candidate
        .desktop_request(DesktopRequest::SetLocale {
            request_id: 5,
            locale: Locale::En,
        })
        .await;
    assert_eq!(reply["value"], true);
    assert_eq!(candidate.state.setting(UI_LOCALE)?.as_deref(), Some("en"));
    Ok(())
}
