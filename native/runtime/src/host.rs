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
pub(crate) use settings::extensions as extension_settings;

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

/// Which profile a generated STDIO command selects.
///
/// Naming the generation itself (`<root>/profile-XXXX/data`) pins the client to
/// the profile that existed when it was configured. Every one-click app update
/// (`AppUpdateProfile::promote`) and Portable profile import rotates
/// `active-profile.json` to a new generation, so a generation-pinned client
/// would keep opening the frozen pre-update database beside the live Desktop.
#[derive(Clone, Debug, PartialEq, Eq)]
enum StdioProfile {
    /// A generation managed by `active-profile.json` under a native root.
    NativeRoot(PathBuf),
    /// A generation under `<root>/profiles`, where Windows Portable keeps its
    /// pointer; the runtime resolves that itself from `--portable-root`.
    #[cfg(windows)]
    PortableRoot(PathBuf),
    /// A standalone data directory that no pointer manages.
    Data(PathBuf),
}

fn stdio_profile(data: &Path) -> StdioProfile {
    let Ok(Some(root)) = crate::desktop_profile::managed_root_of(data) else {
        return StdioProfile::Data(data.to_path_buf());
    };
    #[cfg(windows)]
    if let Some(portable) = portable_root_of_managed(&root) {
        return StdioProfile::PortableRoot(portable);
    }
    StdioProfile::NativeRoot(root)
}

/// Windows Portable keeps `active-profile.json` under `<root>/profiles`, so the
/// managing root is not itself the Portable root that `--portable-root` takes.
#[cfg(windows)]
fn portable_root_of_managed(managed_root: &Path) -> Option<PathBuf> {
    if managed_root.file_name() != Some(std::ffi::OsStr::new("profiles")) {
        return None;
    }
    let root = managed_root.parent()?;
    crate::windows_deploy::portable_layout(root)
        .ok()
        .filter(|portable| *portable)
        .map(|_| root.to_path_buf())
}

fn quote_argument(path: &Path, windows: bool) -> Option<String> {
    let value = path.to_str()?;
    if windows {
        Some(format!("\"{}\"", value.replace('"', "\"\"")))
    } else {
        Some(format!("'{}'", value.replace('\'', "'\\''")))
    }
}

impl StdioProfile {
    /// The argument pair that makes the runtime resolve this profile.
    fn argument(&self, windows: bool) -> Option<String> {
        let (flag, path) = match self {
            Self::NativeRoot(root) => ("--native-profile-root", root.as_path()),
            #[cfg(windows)]
            Self::PortableRoot(root) => ("--portable-root", root.as_path()),
            Self::Data(data) => ("--data-path", data.as_path()),
        };
        Some(format!("{flag} {}", quote_argument(path, windows)?))
    }
}

/// Whether the launcher already names the root this command would add.
///
/// `windows_deploy::portable_stdio_launcher` passes `--portable-root "%~dp0."`,
/// and the runtime rejects a repeated `--portable-root` as a conflict.
#[cfg(windows)]
fn launcher_selects_profile(launcher: &Path, profile: &StdioProfile) -> bool {
    let StdioProfile::PortableRoot(root) = profile else {
        return false;
    };
    let root = root.as_path();
    let Some(directory) = launcher.parent() else {
        return false;
    };
    dunce::canonicalize(root)
        .ok()
        .zip(dunce::canonicalize(directory).ok())
        .map_or(root == directory, |(root, directory)| root == directory)
}

/// The `.cmd` launcher supplies `--mcp-stdio` itself.
#[cfg(windows)]
fn launcher_command(launcher: &Path, profile: &StdioProfile, workspace: &Path) -> Option<String> {
    let selector = if launcher_selects_profile(launcher, profile) {
        String::new()
    } else {
        format!(" {}", profile.argument(true)?)
    };
    Some(format!(
        "\"{}\" --workspace {}{selector}",
        launcher.display(),
        quote_argument(workspace, true)?
    ))
}

// The native runtime owns this profile and is the executable that accepts --mcp-stdio.
fn stdio_command(data: &Path, workspace: &Path) -> Option<String> {
    let current = std::env::current_exe().ok()?;
    let profile = stdio_profile(data);
    // The `.cmd` launcher only exists in a Windows deployment.
    #[cfg(windows)]
    for ancestor in current.ancestors().take(6) {
        let launcher = ancestor.join("lnwjud-mcp-stdio.cmd");
        if launcher.is_file() {
            return launcher_command(&launcher, &profile, workspace);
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
    stdio_command_for(&executable, &profile, workspace, cfg!(windows))
}

fn stdio_command_for(
    executable: &Path,
    profile: &StdioProfile,
    workspace: &Path,
    windows: bool,
) -> Option<String> {
    Some(format!(
        "{} --mcp-stdio {} --workspace {}",
        quote_argument(executable, windows)?,
        profile.argument(windows)?,
        quote_argument(workspace, windows)?
    ))
}

/// Describe one tunnel dependency for the Doctor page.
///
/// The row status is the host's own vocabulary; `native-desktop-api.ts` maps it
/// onto `DoctorCheckStatus`. Reporting the selected *mode* alone (`"auto"`) hid
/// the outcome of the automatic check, so a healthy managed download still
/// rendered as an unknown check that demanded manual attention.
fn dependency_check_row(
    name: &str,
    setting: DependencySetting,
    observed: Option<DependencyStatus>,
) -> desktop_views::Row {
    // The worker applies a selection change on its next recheck, so a binding
    // whose mode disagrees with the saved setting has not caught up yet.
    let selection_changed = matches!(
        (&setting, observed.as_ref()),
        (
            DependencySetting::Auto,
            Some(DependencyStatus::Available {
                binding: DependencyBinding::Manual { .. },
            }),
        ) | (
            DependencySetting::Manual { .. },
            Some(DependencyStatus::Available {
                binding: DependencyBinding::Auto { .. },
            }),
        )
    );
    let (detail, status) = if selection_changed {
        ("Applying the selected executable".to_owned(), "checking")
    } else {
        match observed {
            Some(DependencyStatus::Available { binding }) => match binding {
                DependencyBinding::Auto { staged } => (
                    format!(
                        "Verified release {} is ready at {}",
                        staged.version,
                        staged.path.display()
                    ),
                    "available",
                ),
                DependencyBinding::Manual { path, present } => (
                    path.to_string_lossy().into_owned(),
                    if present { "available" } else { "missing" },
                ),
            },
            Some(DependencyStatus::Checking) => {
                ("Verifying the managed release".to_owned(), "checking")
            }
            Some(DependencyStatus::RetryPending { cached, code }) => match cached {
                Some(DependencyBinding::Auto { staged }) => (
                    format!(
                        "Update check failed ({code}); verified release {} at {} is still usable",
                        staged.version,
                        staged.path.display()
                    ),
                    "retryPending",
                ),
                Some(DependencyBinding::Manual { path, present }) => (
                    path.to_string_lossy().into_owned(),
                    if present { "available" } else { "missing" },
                ),
                None => (
                    format!("No verified release is available ({code})"),
                    "failed",
                ),
            },
            None => match setting {
                DependencySetting::Manual { path, present } => (
                    path.to_string_lossy().into_owned(),
                    if present { "available" } else { "missing" },
                ),
                DependencySetting::Auto => (
                    "The managed release is not verified in this preview session".to_owned(),
                    "auto",
                ),
            },
        }
    };
    desktop_views::Row::new(name, detail, status)
}

pub struct ProfileHost {
    pub(crate) data: PathBuf,
    pub(crate) state: Arc<Store>,
    mcp: Option<RunningMcp>,
    processes: Arc<crate::processes::ManagedProcesses>,
    remote_mcp: Arc<crate::remote_mcp::RemoteMcp>,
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

/// A Remote MCP start that was authorized while the desktop lock was held.
///
/// `RemoteMcp::start` waits on provider I/O with its own deadline, so running
/// it under `desktop.host` blocked `status()`, `stop()` and the maintenance
/// tick for the whole attempt. Callers now run this after releasing the lock.
pub(crate) struct RemoteMcpWork {
    remote: Arc<crate::remote_mcp::RemoteMcp>,
    store: Arc<Store>,
    local: String,
    host: McpHost,
}

impl RemoteMcpWork {
    /// Completes an explicitly requested start and returns its final status.
    pub(crate) async fn run(self) -> Result<Value> {
        self.remote
            .start(&self.store, Some(self.local), Some(self.host))
            .await
    }

    /// Completes an automatic reconnect, recording the failure so the existing
    /// backoff still applies to the next tick.
    pub(crate) async fn run_automatic(self) {
        let remote = Arc::clone(&self.remote);
        if let Err(error) = self.run().await {
            remote.reconnect_failed(error.to_string()).await;
        }
    }
}

impl ProfileHost {
    pub fn open(data_path: &Path) -> Result<Self> {
        fs::create_dir_all(data_path)?;
        let data_path = dunce::canonicalize(data_path)?;
        let owner = crate::desktop_profile::lock_profile_host(&data_path)?;
        // The staged-update preview opens a *copy* of the live profile, and the
        // user can still refuse the update. Running the startup markers there
        // would wipe the copy and burn a pending factory reset or scheduled
        // restore on a profile that is then thrown away.
        #[cfg(any(windows, target_os = "linux"))]
        let update_preview = crate::desktop_profile::pending_app_update_profile(&data_path)?;
        #[cfg(not(any(windows, target_os = "linux")))]
        let update_preview = false;
        let backup_restore_error = if update_preview {
            None
        } else {
            apply_factory_reset(&data_path)?;
            backup_restore::apply_pending(&data_path).err().map(|_| {
                "The scheduled backup restore could not be applied. The restore will be checked again the next time lnwjud starts."
            })
        };
        #[cfg(any(windows, target_os = "linux"))]
        let pending_app_update_profile = update_preview;
        let state = Arc::new(Store::open(&data_path)?);
        if !update_preview {
            crate::workflows::runs::recover(&state)?;
        }
        Ok(Self {
            data: data_path,
            processes: state.desktop_processes.clone(),
            state,
            mcp: None,
            remote_mcp: Arc::new(crate::remote_mcp::RemoteMcp::default()),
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

    /// The loopback MCP URL, but only while its listener is actually running.
    ///
    /// A finished listener task leaves `mcp` populated, so reading the endpoint
    /// directly reported a dead URL to the UI and the Remote MCP status.
    pub(crate) fn active_mcp_url(&self) -> Option<String> {
        self.mcp
            .as_ref()
            .filter(|mcp| !mcp.task.is_finished())
            .map(|mcp| mcp.endpoint.url.clone())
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
            mcp_url: self.active_mcp_url(),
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
                let observed = self
                    .dependencies
                    .get(&provider)
                    .map(DependencyWorker::status);
                view.rows
                    .push(dependency_check_row(name, setting, observed));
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
        // Everything that can reject the start without provider I/O is checked
        // before the local MCP is brought up. The listener used to be created
        // first, so a rejected Cloudflare selection left an untracked MCP
        // running that nothing could reach or stop.
        if provider != Provider::TunnelClient {
            let config = config
                .as_deref()
                .ok_or_else(|| RuntimeError::Input("Choose a Cloudflare config file".to_owned()))?;
            TunnelProcess::validate_cloudflare_config(config)?;
        }
        self.watch_dependency(provider)?;
        let download = self
            .dependencies
            .get(&provider)
            .ok_or(RuntimeError::Unavailable)?
            .subscribe();
        let was_mcp_running = self.mcp.as_ref().is_some_and(|mcp| !mcp.task.is_finished());
        let endpoint = self.start_mcp(workspace_id).await?;
        let started: Result<(TunnelService, TunnelStatus)> = async {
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
                let config = config.as_deref().ok_or_else(|| {
                    RuntimeError::Input("Choose a Cloudflare config file".to_owned())
                })?;
                TunnelProcess::cloudflare(config, mcp, false)?
            };
            let previous_directory = self
                .state
                .setting(LEGACY_TUNNEL_DIR)?
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .or_else(crate::profiles::default_legacy_tunnel_dir);
            let process = process.guarded(provider, previous_directory)?;
            let reconnect_store = self.state.clone();
            let tunnel =
                TunnelService::start(&self.data, provider, download, process, move || {
                    tunnel_retry_limit(&reconnect_store)
                })?;
            let status = tunnel.status();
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
            Ok((tunnel, status))
        }
        .await;
        let (tunnel, status) = match started {
            Ok(started) => started,
            Err(error) => {
                // Release only the listener this call created. An MCP that was
                // already running belongs to the previous user action and must
                // keep serving after a rejected tunnel start.
                if !was_mcp_running {
                    let _ = self.stop_mcp().await;
                }
                return Err(error);
            }
        };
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
        self.prepare_remote_mcp().await?.run().await
    }

    /// Authorizes a Remote MCP start and returns the work that performs it.
    ///
    /// The bind of the local MCP listener and the persisted settings read are
    /// fast and stay under the caller's lock; the provider I/O must not, so the
    /// caller runs [`RemoteMcpWork`] after releasing it.
    async fn prepare_remote_mcp(&mut self) -> Result<RemoteMcpWork> {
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
        // Publish the pending start before the caller detaches the provider I/O.
        // `resume_tunnel` replies to the snapshot first, so the panel's next
        // status poll lands in this window: reporting `stopped` there looked
        // like auto-start had failed and let an explicit start race a second
        // attempt against the same provider.
        self.remote_mcp.reserve_start().await;
        Ok(RemoteMcpWork {
            remote: Arc::clone(&self.remote_mcp),
            store: Arc::clone(&self.state),
            local: running.endpoint.url.clone(),
            host: running.host.clone(),
        })
    }

    async fn stop_mcp(&mut self) -> Result<bool> {
        // Drain the local calls before anything is torn down. `DrainedCalls`
        // keeps admission paused, so the tunnel cannot deliver one more request
        // between the drain and the listener shutdown. Closing Remote MCP first
        // let its automatic reconnect rebind to a listener that was about to
        // disappear, and a drain timeout then left MCP serving with Remote MCP
        // already disabled.
        let _drained = match self.mcp.as_ref() {
            Some(running) => Some(running.host.drain_calls(Duration::from_secs(15)).await?),
            None => None,
        };
        self.stop_tunnel().await?;
        self.remote_mcp.close().await;
        self.take_running_mcp().await
    }

    /// Stops the local MCP listener without touching the tunnel or Remote MCP.
    ///
    /// The caller must have drained the listener's calls first; `stop_mcp` does
    /// that. Split out so the tunnel-start failure path can release the
    /// listener it just created without closing a Remote MCP that was already
    /// configured by the user.
    async fn take_running_mcp(&mut self) -> Result<bool> {
        let mut running = match self.mcp.take() {
            Some(running) => running,
            None => return Ok(false),
        };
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

    /// Rebinds the local MCP listener with the same workspace and a new token.
    ///
    /// The renderer used to send `stopMcp` followed by `startMcp`. That pair
    /// is not a restart: the stop marks the tunnel desired state stopped and
    /// disables Remote MCP, so a restart silently took the tunnel and Remote
    /// MCP down with it and a failed start then left nothing running. This
    /// keeps the persisted intent untouched so the caller can restore Remote
    /// MCP through the normal startup path, and restores a tunnel that was
    /// active before the restart.
    async fn restart_mcp(&mut self) -> Result<bool> {
        let workspace = match self.mcp.as_ref().filter(|mcp| !mcp.task.is_finished()) {
            Some(running) => running.workspace_id.clone(),
            None => {
                let snapshot = self.snapshot()?;
                snapshot
                    .selected_workspace_id
                    .filter(|id| snapshot.active_workspaces.contains(id))
                    .or_else(|| snapshot.active_workspaces.first().cloned())
                    .ok_or_else(|| {
                        RuntimeError::Input(
                            "Select an Active Project before restarting MCP.".to_owned(),
                        )
                    })?
            }
        };
        let selection = self
            .state
            .setting(TUNNEL_SELECTION)?
            .and_then(|stored| serde_json::from_str::<TunnelSelection>(&stored).ok());
        let tunnel_was_active = self.tunnel.as_ref().is_some_and(TunnelService::is_active);
        self.stop_mcp().await?;
        self.start_mcp(&workspace).await?;
        if tunnel_was_active
            && let Some(selection) = selection
            && selection.workspace_id == workspace
            && let Err(error) = self
                .start_tunnel(
                    selection.provider,
                    &selection.workspace_id,
                    selection.config,
                )
                .await
        {
            // The renderer already renders this as the tunnel startup error.
            self.tunnel_startup_failure =
                Some(TunnelStatus::failure(selection.provider, error.code()));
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

const FACTORY_RESET_MARKER: &str = crate::desktop_profile::FACTORY_RESET_MARKER;

fn apply_factory_reset(data_path: &Path) -> Result<()> {
    apply_factory_reset_with(data_path, settings::forget_launch_at_startup)
}

/// Wipe a profile the user asked to reset.
///
/// The marker is only removed after every step succeeded, so a failure retries
/// the whole reset on the next start instead of leaving a half-reset profile.
/// `forget_startup` is injected so a test can observe that a verified reset
/// clears the startup registration exactly once without touching `HKCU`.
fn apply_factory_reset_with(data_path: &Path, forget_startup: impl Fn()) -> Result<()> {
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
    // The migration receipt lives beside `data/`, outside the wipe below, and
    // `initialize_legacy()` re-reads it on the very next start.
    crate::desktop_profile::clear_migration_source(data_path)?;
    forget_startup();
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
        "message": "OpenAI Secure MCP Tunnel OAuth provisioning is not supported by the configured provider",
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
        input_path: String,
        user_confirmed: bool,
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
    StartWorkflowRun {
        request_id: u64,
        workspace_id: String,
        draft: Value,
        idempotency_key: String,
        user_confirmed: bool,
        #[serde(default)]
        review_with_codex: bool,
    },
    GetWorkflowRun {
        request_id: u64,
        workspace_id: String,
        run_id: Option<String>,
    },
    CancelWorkflowRun {
        request_id: u64,
        workspace_id: String,
        run_id: String,
        user_confirmed: bool,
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
        confirmation: Option<String>,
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
        epoch: Option<String>,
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
    RestartMcp {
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
        // An attached profile owner pings this connection every 15 seconds. A
        // read-only select would leave those frames unread until the next
        // command, so the keepalive is polled alongside the input.
        let read = {
            // The per-request limit is rebuilt every iteration because
            // `take()` counts down; a shared instance would shorten the next
            // request's allowance.
            let mut bounded = (&mut reader).take((MAX_REQUEST_BYTES + 1) as u64);
            tokio::select! {
                read = bounded.read_until(b'\n', &mut request) => read?,
                () = bridge.keepalive() => continue,
            }
        };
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
            | Self::StartWorkflowRun { request_id, .. }
            | Self::GetWorkflowRun { request_id, .. }
            | Self::CancelWorkflowRun { request_id, .. }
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
            | Self::RestartMcp { request_id }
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

/// Requests a staged app-update preview may answer before the new profile is
/// activated.
///
/// The candidate Desktop boots and renders while the update worker is still
/// verifying readiness, so the renderer must be able to load its dashboard,
/// list native tools, stream logs and open a read-only page view. Rejecting
/// those made every in-app update open onto a red
/// `CONFLICT: The updated profile has not been activated` banner. Requests that
/// mutate or diagnose the profile stay rejected until activation; the renderer
/// defers them behind its `rendererReady` handshake.
fn preview_allows(frame: &DesktopRequest) -> bool {
    matches!(
        frame,
        DesktopRequest::Snapshot { .. }
            | DesktopRequest::GetActivitySummary { .. }
            | DesktopRequest::ListBackups { .. }
            | DesktopRequest::GetRecoverySummary { .. }
            | DesktopRequest::GetRemoteMcpStatus { .. }
            | DesktopRequest::ListProcesses { .. }
            | DesktopRequest::GetGitSummary { .. }
            | DesktopRequest::GetNativeToolCatalog { .. }
            | DesktopRequest::GetLogSnapshot { .. }
            | DesktopRequest::GetLogEvents { .. }
            | DesktopRequest::LoadLogSessionHistory { .. }
            | DesktopRequest::DesktopView { .. }
    )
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
        let registrations = crate::store::workspace_registrations(&*self.state.connection()?)?;
        for registration in registrations {
            let workspace = registration.workspace;
            if self.processes.has_active_in_workspace(&workspace.id).await
                || self
                    .state
                    .mcp_processes
                    .has_active_in_workspace(&workspace.id)?
                || crate::jobs::active_in_workspace(&*self.state.connection()?, &workspace.id)?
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

    /// Restores the tunnel and returns a Remote MCP start for the caller to run
    /// outside the desktop lock.
    ///
    /// It returned nothing before, which meant the caller had to await the
    /// whole provider start while holding `desktop.host`.
    pub(crate) async fn resume_desktop_tunnel(&mut self) -> Option<RemoteMcpWork> {
        self.restore_tunnel_startup(0).await;
        if !self
            .remote_mcp
            .auto_start_enabled(&self.state)
            .unwrap_or(false)
        {
            return None;
        }
        match self.prepare_remote_mcp().await {
            Ok(work) => Some(work),
            Err(_) => None,
        }
    }

    pub(crate) async fn maintain_desktop_services(&mut self) -> Option<RemoteMcpWork> {
        #[cfg(any(windows, target_os = "linux"))]
        if self.pending_app_update_profile && self.update_guard.is_none() {
            if !crate::desktop_profile::app_update_profile_is_active(&self.data).unwrap_or(false)
                || self.initialize_desktop().is_err()
            {
                return None;
            }
            if self.finish_app_update_activation() {
                return self.resume_desktop_tunnel().await;
            }
        }
        // Do not start services in a headless STDIO-only profile or after
        // the Desktop detached. Initial restoration belongs to snapshot.
        if !self.desktop_initialized || self.desktop_startup || self.update_guard.is_some() {
            return None;
        }
        if let Some((deadline, attempt)) = self.tunnel_startup_retry
            && tokio::time::Instant::now() >= deadline
        {
            self.restore_tunnel_startup(attempt).await;
        }
        let local = self.active_mcp_url();
        if !self
            .remote_mcp
            .reserve_reconnect(&self.state, local)
            .await
            .unwrap_or(false)
        {
            return None;
        }
        match self.prepare_remote_mcp().await {
            Ok(work) => Some(work),
            Err(error) => {
                self.remote_mcp.reconnect_failed(error.to_string()).await;
                None
            }
        }
    }

    /// Completes the staged app-update activation exactly once.
    ///
    /// The update worker promotes the staged generation from the Desktop's
    /// `RendererReady` handshake, not from a runtime IPC request, so the first
    /// post-promotion request can observe `pending_app_update_profile` still
    /// set. Clearing it here stops the maintenance tick from resuming the
    /// tunnel a second time and re-running startup restoration.
    #[cfg(any(windows, target_os = "linux"))]
    fn finish_app_update_activation(&mut self) -> bool {
        if !self.pending_app_update_profile {
            return false;
        }
        self.pending_app_update_profile = false;
        self.desktop_startup = false;
        true
    }

    pub(crate) async fn desktop_request(&mut self, frame: DesktopRequest) -> (Value, bool) {
        #[cfg(any(windows, target_os = "linux"))]
        let update_preview = self.pending_app_update_profile
            && !crate::desktop_profile::app_update_profile_is_active(&self.data).unwrap_or(false);
        #[cfg(not(any(windows, target_os = "linux")))]
        let update_preview = false;
        if update_preview && !preview_allows(&frame) {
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
        // Activation completes on the first post-promotion request of any
        // variant so the IPC caller never waits for the 5s maintenance tick.
        #[cfg(any(windows, target_os = "linux"))]
        let activated_preview = !update_preview && self.finish_app_update_activation();
        // Only Windows and Linux stage an app update, so no activation can be
        // pending anywhere else.
        #[cfg(not(any(windows, target_os = "linux")))]
        let activated_preview = false;
        if !update_preview && let Err(error) = self.initialize_desktop() {
            return (desktop_reply(frame.id(), Err(error)), false);
        }
        // An early non-snapshot IPC request must not consume startup restoration.
        let mut resume_tunnel = !update_preview
            && (activated_preview
                || (matches!(&frame, DesktopRequest::Snapshot { .. })
                    && std::mem::replace(&mut self.desktop_startup, false)));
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
                        let _mutation = host.state.enter_mutation(&workspace_id)?;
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
                input_path,
                user_confirmed,
                workspace_id,
                template_path,
                sheet,
            } => (
                request_id,
                payload(crate::workflows::generate_mapping(
                    &host.state,
                    crate::workflows::MappingArgs {
                        workspace_id,
                        input_path,
                        user_confirmed,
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
                payload(crate::workflows::runs::prepare_desktop(
                    &host.state,
                    crate::workflows::PrepareArgs {
                        workspace_id,
                        template_id,
                        inputs,
                    },
                )),
            ),
            DesktopRequest::StartWorkflowRun {
                request_id,
                workspace_id,
                draft,
                idempotency_key,
                user_confirmed,
                review_with_codex,
            } => {
                let local = host
                    .mcp
                    .as_ref()
                    .filter(|m| !m.task.is_finished())
                    .map(|m| (m.endpoint.url.clone(), m.endpoint.access_token.clone()));
                let connections = crate::workflows::runs::Connections {
                    review_with_codex,
                    local,
                    tunnel: host
                        .tunnel
                        .as_ref()
                        .map(|t| format!("{:?}", t.status().phase)),
                    remote: host.remote_mcp.clone(),
                };
                (
                    request_id,
                    payload(crate::workflows::runs::start(
                        &host.state,
                        host.owner.clone(),
                        &workspace_id,
                        draft,
                        &idempotency_key,
                        user_confirmed,
                        connections,
                    )),
                )
            }
            DesktopRequest::GetWorkflowRun {
                request_id,
                workspace_id,
                run_id,
            } => (
                request_id,
                payload(crate::workflows::runs::get(
                    &host.state,
                    &workspace_id,
                    run_id.as_deref(),
                )),
            ),
            DesktopRequest::CancelWorkflowRun {
                request_id,
                workspace_id,
                run_id,
                user_confirmed,
            } => (
                request_id,
                payload(crate::workflows::runs::cancel(
                    &host.state,
                    &workspace_id,
                    &run_id,
                    user_confirmed,
                )),
            ),
            DesktopRequest::ListProcesses { request_id } => {
                let mut rows = host.processes.list().await;
                rows.extend(host.state.shell_jobs.list());
                let result = host.state.mcp_processes.desktop_list().map(|managed| {
                    rows.extend(managed);
                    rows
                });
                (request_id, payload(result))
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
            } => {
                let result = match host.state.mcp_processes.desktop_stop(&process_id) {
                    Ok(Some(stopped)) => Ok(stopped),
                    Ok(None) => match host.processes.stop(&process_id).await {
                        Ok(stopped) if stopped["stopped"] == false => {
                            host.state.shell_jobs.stop(&process_id).await
                        }
                        other => other,
                    },
                    Err(err) => Err(err),
                };
                (request_id, payload(result))
            }
            DesktopRequest::BeginTunnelOAuthLogin { request_id } => {
                (request_id, Ok(tunnel_oauth_status("failed")))
            }
            DesktopRequest::GetTunnelOAuthLoginStatus { request_id }
            | DesktopRequest::CancelTunnelOAuthLogin { request_id } => {
                (request_id, Ok(tunnel_oauth_status("idle")))
            }
            DesktopRequest::SwitchTunnelAuthToLegacy { request_id }
            | DesktopRequest::LogoutTunnelOAuth { request_id } => (
                request_id,
                Err(RuntimeError::Conflict(
                    "No native OAuth session is available. This provider uses the Runtime API key."
                        .into(),
                )),
            ),
            DesktopRequest::GetRemoteMcpStatus { request_id } => {
                let local = host.active_mcp_url();
                (
                    request_id,
                    payload(host.remote_mcp.status(&host.state, local).await),
                )
            }
            DesktopRequest::InstallRemoteMcpProvider { request_id } => {
                let local = host.active_mcp_url();
                (
                    request_id,
                    payload(host.remote_mcp.install(&host.state, local).await),
                )
            }
            DesktopRequest::SaveRemoteMcpAuthtoken {
                request_id,
                authtoken,
            } => {
                let local = host.active_mcp_url();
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
                let local = host.active_mcp_url();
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
                let local = host.active_mcp_url();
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
                let local = host.active_mcp_url();
                (
                    request_id,
                    payload(host.remote_mcp.stop(&host.state, local).await),
                )
            }
            DesktopRequest::ResetRemoteMcpOAuth { request_id } => {
                let local = host.active_mcp_url();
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
            DesktopRequest::AddProject {
                request_id,
                path,
                confirmation,
            } => (
                request_id,
                payload(host.add_project(&path, confirmation.as_deref())),
            ),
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
                    .and_then(|files| crate::git::desktop_project_summary(&files)),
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
                epoch,
            } => {
                let phase = host
                    .tunnel
                    .as_ref()
                    .map(TunnelService::status)
                    .or_else(|| host.tunnel_startup_failure.clone())
                    .map(|status| status.phase);
                (
                    request_id,
                    host.logs
                        .events(&host.state, phase, after_id, epoch.as_deref()),
                )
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
                let local = host.active_mcp_url();
                // Drain and stop the local MCP before the persisted Remote MCP
                // desired flag is flipped. A drain timeout leaves MCP running,
                // so the stop must fail while automatic start stays enabled for
                // an immediate retry.
                let result = match host.stop_mcp().await {
                    Ok(stopped) => match host.remember_tunnel_stopped() {
                        Ok(()) => host
                            .remote_mcp
                            .stop(&host.state, local)
                            .await
                            .map(|_| stopped),
                        Err(error) => Err(error),
                    },
                    Err(error) => Err(error),
                };
                (request_id, payload(result))
            }
            DesktopRequest::RestartMcp { request_id } => {
                // A restart keeps the persisted tunnel and Remote MCP intent.
                // The caller rebinds Remote MCP to the new listener through the
                // same restoration path an app update uses.
                resume_tunnel = true;
                (request_id, payload(host.restart_mcp().await))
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

    /// Serializes the tests that start a tunnel provider.
    ///
    /// Provider ownership is a per-user lock outside the profile fixtures, so
    /// two of these tests running at once would make each other fail with a
    /// real `Conflict` that has nothing to do with what they assert.
    static TUNNEL_PROVIDER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn pin_missing_tunnel_provider(host: &ProfileHost) -> Result<()> {
        use crate::store::write_setting;
        let database = host.state.connection()?;
        for provider in [Provider::Cloudflare, Provider::TunnelClient] {
            // Exercise profile, listener and supervisor startup without
            // downloading or launching a provider executable.
            write_setting(
                &database,
                provider.setting(),
                &host
                    .data
                    .join(format!("missing-{}", provider.folder()))
                    .to_string_lossy(),
            )?;
        }
        Ok(())
    }

    #[test]
    fn doctor_reports_the_observed_dependency_state_instead_of_the_selected_mode() {
        let staged = |path: &str| DependencyBinding::Auto {
            staged: crate::dependencies::StagedExecutable {
                version: "v0.0.21".to_owned(),
                path: PathBuf::from(path),
                sha256: "a".repeat(64),
                release_sha256: "b".repeat(64),
            },
        };

        let healthy = dependency_check_row(
            "Cloudflare Tunnel",
            DependencySetting::Auto,
            Some(DependencyStatus::Available {
                binding: staged("/managed/cloudflared"),
            }),
        );
        // A healthy auto-managed download used to report the selected mode as
        // "auto" with an empty detail, which the desktop rendered as an unknown
        // check that demanded manual attention.
        assert_eq!(healthy.status, "available");
        assert!(healthy.detail.contains("v0.0.21"), "{}", healthy.detail);
        assert!(
            healthy.detail.contains("/managed/cloudflared"),
            "{}",
            healthy.detail
        );

        let retry = dependency_check_row(
            "Cloudflare Tunnel",
            DependencySetting::Auto,
            Some(DependencyStatus::RetryPending {
                cached: Some(staged("/managed/cloudflared")),
                code: "NETWORK_ERROR",
            }),
        );
        assert_eq!(retry.status, "retryPending");
        assert!(retry.detail.contains("NETWORK_ERROR"), "{}", retry.detail);
        assert!(retry.detail.contains("v0.0.21"), "{}", retry.detail);

        let failed = dependency_check_row(
            "Cloudflare Tunnel",
            DependencySetting::Auto,
            Some(DependencyStatus::RetryPending {
                cached: None,
                code: "NETWORK_ERROR",
            }),
        );
        assert_eq!(failed.status, "failed");
        assert!(failed.detail.contains("NETWORK_ERROR"), "{}", failed.detail);

        let checking = dependency_check_row(
            "OpenAI Secure MCP Tunnel",
            DependencySetting::Auto,
            Some(DependencyStatus::Checking),
        );
        assert_eq!(checking.status, "checking");

        let manual_path = PathBuf::from("/manual/tunnel");
        let missing = dependency_check_row(
            "OpenAI Secure MCP Tunnel",
            DependencySetting::Manual {
                path: manual_path.clone(),
                present: false,
            },
            Some(DependencyStatus::Available {
                binding: DependencyBinding::Manual {
                    path: manual_path.clone(),
                    present: false,
                },
            }),
        );
        assert_eq!(missing.status, "missing");
        assert_eq!(missing.detail, "/manual/tunnel");

        // The worker applies a selection change on its next recheck, so an
        // observed binding that still names the previous mode is not healthy.
        let changed = dependency_check_row(
            "Cloudflare Tunnel",
            DependencySetting::Auto,
            Some(DependencyStatus::Available {
                binding: DependencyBinding::Manual {
                    path: manual_path,
                    present: true,
                },
            }),
        );
        assert_eq!(changed.status, "checking");

        // The staged-update preview never starts the workers, so the row
        // reports the saved selection instead of inventing a failure.
        let preview = dependency_check_row("Cloudflare Tunnel", DependencySetting::Auto, None);
        assert_eq!(preview.status, "auto");
    }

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
        let _provider = TUNNEL_PROVIDER_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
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
        assert!(host.resume_desktop_tunnel().await.is_none());
        assert!(host.tunnel_startup_failure.is_some());
        assert!(host.tunnel.is_none());
        let (_, next_attempt) = host.tunnel_startup_retry.unwrap();
        fs::write(&config, "fixture")?;
        host.tunnel_startup_retry = Some((tokio::time::Instant::now(), next_attempt));
        assert!(host.maintain_desktop_services().await.is_none());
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
    async fn a_rejected_cloudflare_start_does_not_leave_an_untracked_mcp_running() -> Result<()> {
        let data = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let mut host = ProfileHost::open(data.path())?;
        let workspace = host.state.register_workspace(project.path())?;
        {
            use crate::store::write_setting;
            let database = host.state.connection()?;
            write_setting(
                &database,
                ACTIVE_WORKSPACES,
                &json!([&workspace.id]).to_string(),
            )?;
        }
        pin_missing_tunnel_provider(&host)?;
        let missing = data.path().join("missing-config.yaml");

        // The listener used to be bound and stored before the selection was
        // validated, so a rejected Cloudflare start left an MCP running that no
        // snapshot and no stop request could reach.
        assert!(
            host.start_tunnel(Provider::Cloudflare, &workspace.id, Some(missing))
                .await
                .is_err()
        );
        assert!(host.mcp.is_none());
        assert!(host.snapshot()?.mcp_url.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn a_tunnel_start_failure_after_the_listener_binds_stops_that_listener() -> Result<()> {
        let _provider = TUNNEL_PROVIDER_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let data = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let mut host = ProfileHost::open(data.path())?;
        let workspace = host.state.register_workspace(project.path())?;
        let config = data.path().join("tunnel.yaml");
        fs::write(&config, "fixture")?;
        {
            use crate::store::write_setting;
            let database = host.state.connection()?;
            write_setting(
                &database,
                ACTIVE_WORKSPACES,
                &json!([&workspace.id]).to_string(),
            )?;
        }
        pin_missing_tunnel_provider(&host)?;
        // Hold the lifecycle lock the supervisor needs, exactly like another
        // runtime that already owns this tunnel. The start then fails after the
        // local listener is already bound.
        let activation = {
            let lock = fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(
                    host.state
                        .profile_dir()
                        .join(format!("{}-activation.lock", Provider::Cloudflare.folder())),
                )?;
            lock.try_lock()
                .map_err(|_| RuntimeError::Conflict("fixture already owns the lock".to_owned()))?;
            lock
        };

        let rejected = host
            .start_tunnel(Provider::Cloudflare, &workspace.id, Some(config))
            .await;
        assert!(
            matches!(rejected, Err(RuntimeError::Conflict(_))),
            "{rejected:?}"
        );
        // The listener this call created must not outlive the failed start.
        assert!(host.mcp.is_none());
        assert!(host.snapshot()?.mcp_url.is_none());
        drop(activation);
        Ok(())
    }

    #[tokio::test]
    async fn a_drain_timeout_keeps_remote_mcp_desired_running() -> Result<()> {
        let data = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let mut host = ProfileHost::open(data.path())?;
        let workspace = host.state.register_workspace(project.path())?;
        {
            use crate::store::write_setting;
            let database = host.state.connection()?;
            write_setting(
                &database,
                ACTIVE_WORKSPACES,
                &json!([&workspace.id]).to_string(),
            )?;
        }
        pin_missing_tunnel_provider(&host)?;
        host.remote_mcp
            .set_transport(&host.state, None, "local")
            .await?;
        assert_eq!(host.start_remote_mcp().await?["state"], "running");
        {
            use crate::store::write_setting;
            let database = host.state.connection()?;
            write_setting(&database, crate::remote_mcp::DESIRED, "true")?;
        }
        host.desktop_initialized = true;
        // Hold the admission pause a concurrent drain already owns, so the
        // stop below hits the drain conflict instead of finishing.
        let held = host
            .mcp
            .as_ref()
            .ok_or(RuntimeError::Unavailable)?
            .host
            .drain_calls(Duration::from_secs(1))
            .await?;

        let (reply, resume) = host
            .desktop_request(DesktopRequest::StopMcp { request_id: 1 })
            .await;
        assert_eq!(reply["error"]["code"], "CONFLICT");
        assert!(
            reply["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("already draining")),
            "{reply}"
        );
        assert!(!resume);
        // A stop that could not drain the local listener must not have already
        // torn down Remote MCP or cleared its desired state.
        assert_eq!(
            host.state.setting(crate::remote_mcp::DESIRED)?.as_deref(),
            Some("true")
        );
        let status = host
            .remote_mcp
            .status(&host.state, host.active_mcp_url())
            .await?;
        assert_eq!(status["state"], "running");
        assert_eq!(status["autoStartEnabled"], true);
        assert!(host.mcp.is_some());

        drop(held);
        assert!(host.stop_mcp().await?);
        Ok(())
    }

    #[tokio::test]
    async fn unsupported_oauth_never_reports_a_session_change() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut host = ProfileHost::open(dir.path())?;
        for request in [
            DesktopRequest::LogoutTunnelOAuth { request_id: 1 },
            DesktopRequest::SwitchTunnelAuthToLegacy { request_id: 2 },
        ] {
            let (reply, _) = host.desktop_request(request).await;
            assert_eq!(reply["error"]["code"], "CONFLICT");
            assert!(reply.get("value").is_none());
        }
        let (reply, _) = host
            .desktop_request(DesktopRequest::BeginTunnelOAuthLogin { request_id: 3 })
            .await;
        assert_eq!(reply["value"]["state"], "failed");
        assert_eq!(reply["value"]["available"], false);
        Ok(())
    }

    #[tokio::test]
    async fn restarting_mcp_uses_a_new_listener_and_keeps_the_tunnel_and_remote_intent()
    -> Result<()> {
        let data = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let mut host = ProfileHost::open(data.path())?;
        let workspace = host.state.register_workspace(project.path())?;
        {
            use crate::store::write_setting;
            let database = host.state.connection()?;
            write_setting(
                &database,
                ACTIVE_WORKSPACES,
                &json!([&workspace.id]).to_string(),
            )?;
            write_setting(&database, TUNNEL_DESIRED, "running")?;
            write_setting(&database, crate::remote_mcp::DESIRED, "true")?;
        }
        pin_missing_tunnel_provider(&host)?;
        host.desktop_initialized = true;
        let first = host.start_mcp(&workspace.id).await?;
        let first_port = reqwest::Url::parse(&first.url)
            .ok()
            .and_then(|url| url.port())
            .ok_or(RuntimeError::Unavailable)?;

        let (reply, resume) = host
            .desktop_request(DesktopRequest::RestartMcp { request_id: 1 })
            .await;
        assert_eq!(reply["value"], true, "{reply}");
        // Remote MCP rebinds to the new listener after the reply.
        assert!(resume);
        let running = host.mcp.as_ref().ok_or(RuntimeError::Unavailable)?;
        assert_eq!(running.workspace_id, workspace.id);
        assert_ne!(running.endpoint.access_token, first.access_token);
        // The renderer used to send `stopMcp` then `startMcp`; that pair wrote
        // both of these and left the tunnel and Remote MCP down.
        assert_eq!(
            host.state.setting(TUNNEL_DESIRED)?.as_deref(),
            Some("running")
        );
        assert_eq!(
            host.state.setting(crate::remote_mcp::DESIRED)?.as_deref(),
            Some("true")
        );
        assert!(
            tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, first_port))
                .await
                .is_err()
        );
        assert!(host.stop_mcp().await?);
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
        assert!(candidate.maintain_desktop_services().await.is_none());
        assert!(candidate.mcp.is_none());
        update.promote()?;
        let work = candidate
            .maintain_desktop_services()
            .await
            .ok_or(RuntimeError::Unavailable)?;
        work.run().await?;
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
        assert!(host.maintain_desktop_services().await.is_none());
        assert!(host.snapshot()?.mcp_url.is_none());
        host.desktop_initialized = true;
        host.desktop_startup = false;
        let work = host
            .maintain_desktop_services()
            .await
            .ok_or(RuntimeError::Unavailable)?;
        work.run().await?;
        assert!(host.snapshot()?.mcp_url.is_some());
        let local = host.snapshot()?.mcp_url;
        assert_eq!(
            host.remote_mcp.status(&host.state, local.clone()).await?["state"],
            "running"
        );
        host.remote_mcp.stop(&host.state, local).await?;
        host.stop_mcp().await?;
        assert!(host.maintain_desktop_services().await.is_none());
        assert!(host.snapshot()?.mcp_url.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn a_pending_automatic_start_is_visible_before_the_work_runs() -> Result<()> {
        // `resume_tunnel` answers the snapshot before the detached start runs,
        // so the panel's next status poll lands between the spawn and the
        // provider I/O. It must read `starting`; reporting `stopped` there made
        // a healthy auto-start look failed and let an explicit start race a
        // second attempt against the same provider.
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
        host.desktop_initialized = true;
        host.desktop_startup = true;
        let work = host
            .resume_desktop_tunnel()
            .await
            .ok_or(RuntimeError::Unavailable)?;
        let local = host.active_mcp_url();
        assert_eq!(
            host.remote_mcp.status(&host.state, local.clone()).await?["state"],
            "starting"
        );
        work.run().await?;
        assert_eq!(
            host.remote_mcp.status(&host.state, local).await?["state"],
            "running"
        );
        Ok(())
    }

    async fn pending_provider_gateway(host: &ProfileHost) -> Result<u16> {
        let port: u16 = host
            .state
            .setting(crate::remote_mcp::GATEWAY_PORT)?
            .ok_or(RuntimeError::Unavailable)?
            .parse()
            .map_err(|_| RuntimeError::Unavailable)?;
        assert_ne!(
            port, 0,
            "the pending gateway did not publish its bound port"
        );
        assert_eq!(
            TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))
                .await
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::AddrInUse
        );
        Ok(port)
    }

    #[tokio::test]
    async fn provider_readiness_never_holds_the_desktop_lock() -> Result<()> {
        // The maintenance tick and every IPC request share `desktop.host`.
        // `RemoteMcp::start` used to run its provider I/O in that guard, so a
        // public origin that never answers froze the panel, `status()` and
        // `stop()` for the whole readiness timeout.
        let data = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let mut host = ProfileHost::open(data.path())?;
        let workspace = host.state.register_workspace(project.path())?;
        host.state.connection()?.execute(
            "INSERT INTO settings VALUES (?1, ?2)",
            (ACTIVE_WORKSPACES, json!([&workspace.id]).to_string()),
        )?;
        // Accept every connection and never answer: verification can only end
        // through its own client timeout.
        let hanging = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let origin = format!("http://{}", hanging.local_addr()?);
        let (probed, mut probed_seen) = tokio::sync::watch::channel(false);
        let leftovers = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = hanging.accept().await {
                held.push(socket);
                probed.send_replace(true);
            }
            std::future::pending::<()>().await;
        });
        host.remote_mcp
            .set_transport(&host.state, None, "cloudflare")
            .await?;
        {
            let connection = host.state.connection()?;
            // Allocate at bind time so concurrent tests cannot take a port
            // between transport selection and the actual gateway startup.
            crate::store::write_setting(&connection, crate::remote_mcp::GATEWAY_PORT, "0")?;
            crate::store::write_setting(&connection, crate::remote_mcp::EXTERNAL_ORIGIN, &origin)?;
            crate::store::write_setting(&connection, crate::remote_mcp::DESIRED, "true")?;
        }
        host.desktop_initialized = true;
        host.desktop_startup = false;
        let authorized = tokio::time::Instant::now();
        let work = host
            .maintain_desktop_services()
            .await
            .ok_or(RuntimeError::Unavailable)?;
        assert!(
            authorized.elapsed() < Duration::from_secs(2),
            "maintenance blocked on provider readiness for {:?}",
            authorized.elapsed()
        );
        // `Work` owns everything it needs, which is what lets a caller run it
        // detached from the desktop lock.
        let running = tokio::spawn(work.run());
        tokio::time::timeout(Duration::from_secs(10), probed_seen.wait_for(|seen| *seen))
            .await
            .map_err(|_| RuntimeError::Unavailable)?
            .map_err(|_| RuntimeError::Unavailable)?;
        let gateway_port = pending_provider_gateway(&host).await?;
        let polled = tokio::time::Instant::now();
        assert_eq!(
            host.remote_mcp
                .status(&host.state, host.active_mcp_url())
                .await?["state"],
            "starting"
        );
        assert!(
            polled.elapsed() < Duration::from_secs(1),
            "status() waited {:?} on the readiness check",
            polled.elapsed()
        );
        let outcome = tokio::time::timeout(Duration::from_secs(20), running)
            .await
            .map_err(|_| RuntimeError::Unavailable)?
            .map_err(|_| RuntimeError::Unavailable)?;
        assert!(
            matches!(outcome, Err(RuntimeError::Unavailable)),
            "{outcome:?}"
        );
        assert_eq!(
            host.remote_mcp
                .status(&host.state, host.active_mcp_url())
                .await?["state"],
            "error"
        );
        // The failed attempt reclaimed the gateway it bound, so the configured
        // port is free for the next start instead of leaking until restart.
        TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, gateway_port)).await?;
        leftovers.abort();
        host.remote_mcp
            .stop(&host.state, host.active_mcp_url())
            .await?;
        host.stop_mcp().await?;
        Ok(())
    }

    #[tokio::test]
    async fn an_explicit_stop_cancels_a_start_that_is_waiting_on_the_provider() -> Result<()> {
        // `RemoteMcp::start` released `inner` before provider I/O, so a stop
        // must interrupt the attempt instead of waiting out its readiness
        // deadline, and the cancelled attempt must still release the gateway it
        // bound without re-enabling automatic start.
        let data = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let mut host = ProfileHost::open(data.path())?;
        let workspace = host.state.register_workspace(project.path())?;
        host.state.connection()?.execute(
            "INSERT INTO settings VALUES (?1, ?2)",
            (ACTIVE_WORKSPACES, json!([&workspace.id]).to_string()),
        )?;
        let hanging = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let origin = format!("http://{}", hanging.local_addr()?);
        // `prepare_remote_mcp` reserves `starting` before the detached work
        // runs, so the state alone no longer proves the attempt reached the
        // provider. The readiness probe does: once it connects, the attempt is
        // waiting on provider I/O and a stop has something to interrupt.
        let (probed, mut probed_seen) = tokio::sync::watch::channel(0u32);
        let leftovers = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = hanging.accept().await {
                held.push(socket);
                probed.send_modify(|count| *count += 1);
            }
            std::future::pending::<()>().await;
        });
        host.remote_mcp
            .set_transport(&host.state, None, "cloudflare")
            .await?;
        {
            let connection = host.state.connection()?;
            crate::store::write_setting(&connection, crate::remote_mcp::GATEWAY_PORT, "0")?;
            crate::store::write_setting(&connection, crate::remote_mcp::EXTERNAL_ORIGIN, &origin)?;
            crate::store::write_setting(&connection, crate::remote_mcp::DESIRED, "true")?;
        }
        host.desktop_initialized = true;
        host.desktop_startup = false;
        let work = host
            .maintain_desktop_services()
            .await
            .ok_or(RuntimeError::Unavailable)?;
        let running = tokio::spawn(work.run());
        // Wait for the attempt to reach provider I/O rather than for the
        // `starting` state, which `prepare_remote_mcp` already published before
        // the detached work ran.
        tokio::time::timeout(
            Duration::from_secs(10),
            probed_seen.wait_for(|count| *count > 0),
        )
        .await
        .map_err(|_| RuntimeError::Unavailable)?
        .map_err(|_| RuntimeError::Unavailable)?;
        let gateway_port = pending_provider_gateway(&host).await?;
        assert_eq!(
            host.remote_mcp
                .status(&host.state, host.active_mcp_url())
                .await?["state"],
            "starting"
        );
        let stopped = tokio::time::Instant::now();
        host.remote_mcp
            .stop(&host.state, host.active_mcp_url())
            .await?;
        assert!(
            stopped.elapsed() < Duration::from_secs(1),
            "stop() waited {:?} for the pending start",
            stopped.elapsed()
        );
        let outcome = tokio::time::timeout(Duration::from_secs(5), running)
            .await
            .map_err(|_| RuntimeError::Unavailable)?
            .map_err(|_| RuntimeError::Unavailable)?;
        assert!(
            matches!(outcome, Err(RuntimeError::Conflict(_))),
            "{outcome:?}"
        );
        assert_eq!(
            host.remote_mcp
                .status(&host.state, host.active_mcp_url())
                .await?["state"],
            "stopped"
        );
        assert_eq!(
            host.state.setting(crate::remote_mcp::DESIRED)?.as_deref(),
            Some("false")
        );
        TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, gateway_port)).await?;
        leftovers.abort();
        host.stop_mcp().await?;
        Ok(())
    }

    #[tokio::test]
    async fn a_finished_mcp_listener_is_not_reported_as_available() -> Result<()> {
        // A listener task that already finished leaves `mcp` populated. The
        // endpoint it used to serve is dead, so the UI and Remote MCP must not
        // be handed that URL.
        let data = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let mut host = ProfileHost::open(data.path())?;
        let workspace = host.state.register_workspace(project.path())?;
        host.state.connection()?.execute(
            "INSERT INTO settings VALUES (?1, ?2)",
            (ACTIVE_WORKSPACES, json!([&workspace.id]).to_string()),
        )?;
        host.start_mcp(&workspace.id).await?;
        assert!(host.active_mcp_url().is_some());
        assert!(host.snapshot()?.mcp_url.is_some());
        let running = host.mcp.as_mut().ok_or(RuntimeError::Unavailable)?;
        running.task.abort();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while host.mcp.as_ref().is_some_and(|mcp| !mcp.task.is_finished()) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the aborted listener never finished"
            );
            tokio::task::yield_now().await;
        }
        assert!(host.active_mcp_url().is_none());
        assert!(host.snapshot()?.mcp_url.is_none());
        host.stop_mcp().await?;
        Ok(())
    }

    #[test]
    fn stdio_command_quotes_paths_for_each_platform() {
        let executable = Path::new(r"C:\Program Files\lnwjud\lnwjud-runtime.exe");
        let data = StdioProfile::Data(PathBuf::from(r"C:\Users\User\AppData\Roaming\lnwjud"));
        let workspace = Path::new(r"C:\Users\User\My Project");
        assert_eq!(
            stdio_command_for(executable, &data, workspace, true).unwrap(),
            r#""C:\Program Files\lnwjud\lnwjud-runtime.exe" --mcp-stdio --data-path "C:\Users\User\AppData\Roaming\lnwjud" --workspace "C:\Users\User\My Project""#
        );
        assert_eq!(
            stdio_command_for(
                Path::new("/opt/lnwjud"),
                &StdioProfile::Data(PathBuf::from("/home/a b")),
                Path::new("/work/p"),
                false
            )
            .unwrap(),
            "'/opt/lnwjud' --mcp-stdio --data-path '/home/a b' --workspace '/work/p'"
        );
    }

    #[test]
    fn a_managed_generation_selects_its_root_instead_of_the_generation() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = dunce::canonicalize(directory.path())?;
        let active = crate::desktop_profile::initialize_isolated(&root, None, None)?;
        assert_ne!(active.data_path, root);
        assert_eq!(
            stdio_profile(&active.data_path),
            StdioProfile::NativeRoot(root.clone())
        );
        let command = stdio_command_for(
            Path::new(r"C:\Program Files\lnwjud\lnwjud-runtime.exe"),
            &stdio_profile(&active.data_path),
            Path::new(r"C:\work\p"),
            true,
        )
        .unwrap();
        assert!(
            command.contains(&format!("--native-profile-root \"{}\"", root.display())),
            "{command}"
        );
        assert!(!command.contains("--data-path"), "{command}");
        Ok(())
    }

    #[test]
    fn a_standalone_data_directory_stays_a_data_path() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let data = dunce::canonicalize(directory.path())?;
        assert_eq!(stdio_profile(&data), StdioProfile::Data(data.clone()));
        // A generation-shaped path under a root without a pointer is not
        // managed by anything, so following it would invent a profile.
        let orphan = data.join("profile-abcd").join("data");
        std::fs::create_dir_all(&orphan)?;
        assert_eq!(stdio_profile(&orphan), StdioProfile::Data(orphan.clone()));
        Ok(())
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn a_stdio_command_keeps_following_the_active_profile_across_an_app_update() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = dunce::canonicalize(directory.path())?;
        let original = crate::desktop_profile::initialize_isolated(&root, None, None)?;
        Store::open(&original.data_path)?;
        let executable = Path::new(r"C:\Program Files\lnwjud\lnwjud-runtime.exe");
        let workspace = Path::new(r"C:\work\p");
        let before = stdio_command_for(
            executable,
            &stdio_profile(&original.data_path),
            workspace,
            true,
        )
        .unwrap();

        let update = crate::desktop_profile::AppUpdateProfile::prepare(&root)?;
        Store::open(update.candidate_path())?;
        update.promote()?;

        let promoted =
            crate::desktop_profile::read_active(&root)?.ok_or(RuntimeError::Unavailable)?;
        // The update moved the live database to a new generation, which is what
        // used to strand every already-configured STDIO client on the old one.
        assert_ne!(promoted.data_path, original.data_path);
        // The command every client already has keeps resolving to the profile
        // the Desktop is running, without the client being reconfigured.
        assert_eq!(
            stdio_command_for(
                executable,
                &stdio_profile(&promoted.data_path),
                workspace,
                true
            )
            .unwrap(),
            before
        );
        assert!(before.contains("--native-profile-root"), "{before}");
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn a_portable_generation_selects_the_portable_root() -> Result<()> {
        let directory = tempfile::tempdir()?;
        // `verify_portable_root` requires the folder Portable itself creates.
        let root = dunce::canonicalize(directory.path())?.join("lnwjud-portable");
        std::fs::create_dir_all(&root)?;
        std::fs::write(root.join("portable-layout.txt"), b"lnwjud-portable-v1")?;
        let active = crate::desktop_profile::initialize_windows_portable(&root)?;
        assert_eq!(
            stdio_profile(&active.data_path),
            StdioProfile::PortableRoot(root.clone())
        );
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn a_portable_launcher_is_not_given_a_second_portable_root() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = dunce::canonicalize(directory.path())?.join("lnwjud-portable");
        std::fs::create_dir_all(&root)?;
        let launcher = root.join("lnwjud-mcp-stdio.cmd");
        std::fs::write(&launcher, b"@echo off\r\n")?;
        let command = launcher_command(
            &launcher,
            &StdioProfile::PortableRoot(root.clone()),
            Path::new("/w"),
        )
        .unwrap();
        assert!(!command.contains("--portable-root"), "{command}");
        assert!(command.contains("--workspace"), "{command}");

        // Any other launcher names no root, so the command has to add one.
        let installed = StdioProfile::NativeRoot(root.join("lnwjud-native"));
        let command = launcher_command(&launcher, &installed, Path::new("/w")).unwrap();
        assert!(command.contains("--native-profile-root"), "{command}");
        Ok(())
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

#[test]
fn a_factory_reset_drops_the_legacy_migration_receipt_it_would_reimport() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let root = dunce::canonicalize(directory.path())?;
    let active = crate::desktop_profile::initialize_isolated(&root, None, None)?;
    // A profile imported from 5.x records where it came from, and the receipt
    // beside `data/` is what `initialize_legacy()` and `backup::list()` read.
    let legacy = dunce::canonicalize(tempfile::tempdir()?.path())?.to_path_buf();
    let receipt = active
        .data_path
        .parent()
        .ok_or(RuntimeError::Unavailable)?
        .join("prepared.json");
    fs::write(
        &receipt,
        br#"{"preparedDataPath":"p","sourceDataPath":"s"}
"#,
    )?;
    fs::write(
        root.join("active-profile.json"),
        serde_json::to_vec(&crate::desktop_profile::ActiveProfile {
            data_path: active.data_path.clone(),
            source: Some(legacy),
            upgrade_receipt: Some(receipt.clone()),
        })
        .map_err(|_| RuntimeError::Unavailable)?,
    )?;
    let retained = active.data_path.join("user-settings.json");
    fs::write(&retained, b"{}")?;
    fs::write(active.data_path.join(FACTORY_RESET_MARKER), b"pending")?;

    let host = ProfileHost::open(&active.data_path)?;
    drop(host);

    let cleared = crate::desktop_profile::read_active(&root)?.ok_or(RuntimeError::Unavailable)?;
    assert_eq!(cleared.data_path, active.data_path);
    assert!(cleared.source.is_none(), "{cleared:?}");
    assert!(cleared.upgrade_receipt.is_none(), "{cleared:?}");
    assert!(!receipt.try_exists()?);
    // The receipt is what re-imported the 5.x Remote MCP transport, the ngrok
    // authtoken and the legacy backup list into the freshly reset profile.
    assert!(crate::profiles::prepared_source(&active.data_path)?.is_none());
    assert!(!retained.try_exists()?);
    Ok(())
}

#[test]
fn a_factory_reset_clears_the_startup_registration_only_for_a_verified_marker() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let data = dunce::canonicalize(directory.path())?;
    let retained = data.join("user-settings.json");
    fs::write(&retained, b"{}")?;
    let cleared = std::cell::Cell::new(0);
    let forget = || cleared.set(cleared.get() + 1);

    apply_factory_reset_with(&data, forget)?;
    assert_eq!(cleared.get(), 0);
    assert!(retained.try_exists()?);

    fs::write(data.join(FACTORY_RESET_MARKER), b"pending")?;
    apply_factory_reset_with(&data, forget)?;
    assert_eq!(cleared.get(), 1);
    assert!(!retained.try_exists()?);
    assert!(!data.join(FACTORY_RESET_MARKER).try_exists()?);
    Ok(())
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn an_unactivated_update_preview_keeps_the_startup_markers_for_the_real_profile() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let root = dunce::canonicalize(directory.path())?;
    crate::desktop_profile::initialize_isolated(&root, None, None)?;
    let staging = crate::desktop_profile::AppUpdateProfile::prepare(&root)?;
    let candidate_data = staging.candidate_path().to_path_buf();
    let retained = candidate_data.join("user-settings.json");
    fs::write(&retained, b"{}")?;
    fs::write(candidate_data.join(FACTORY_RESET_MARKER), b"pending")?;

    let preview = ProfileHost::open(&candidate_data)?;
    // The user can still refuse this update, so the copy must not consume the
    // factory reset (or a scheduled restore) that belongs to the live profile.
    assert!(preview.pending_app_update_profile);
    assert!(retained.try_exists()?);
    assert!(candidate_data.join(FACTORY_RESET_MARKER).try_exists()?);
    drop(preview);

    staging.promote()?;
    let activated = ProfileHost::open(&candidate_data)?;
    assert!(!activated.pending_app_update_profile);
    assert!(!retained.try_exists()?);
    assert!(!candidate_data.join(FACTORY_RESET_MARKER).try_exists()?);
    Ok(())
}

#[test]
fn the_update_preview_allowlist_covers_only_read_only_requests() {
    for allowed in [
        DesktopRequest::Snapshot { request_id: 1 },
        DesktopRequest::GetActivitySummary { request_id: 2 },
        DesktopRequest::GetNativeToolCatalog { request_id: 3 },
        DesktopRequest::GetLogSnapshot { request_id: 4 },
        DesktopRequest::GetLogEvents {
            request_id: 5,
            after_id: None,
            epoch: None,
        },
        DesktopRequest::DesktopView {
            request_id: 6,
            page: Page::Doctor,
            workspace_id: None,
        },
    ] {
        assert!(preview_allows(&allowed), "request {}", allowed.id());
    }
    for rejected in [
        DesktopRequest::SetLocale {
            request_id: 7,
            locale: Locale::En,
        },
        DesktopRequest::PrepareAppUpdate { request_id: 8 },
        DesktopRequest::SetNativeToolAvailability {
            request_id: 9,
            name: "browser".to_owned(),
            enabled: None,
        },
        DesktopRequest::StopMcp { request_id: 10 },
    ] {
        assert!(!preview_allows(&rejected), "request {}", rejected.id());
    }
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
        DesktopRequest::GetNativeToolCatalog { request_id: 4 },
        DesktopRequest::GetLogSnapshot { request_id: 5 },
        DesktopRequest::DesktopView {
            request_id: 6,
            page: Page::Doctor,
            workspace_id: None,
        },
    ] {
        let (reply, resumes) = candidate.desktop_request(request).await;
        assert!(reply.get("value").is_some(), "{reply:?}");
        assert!(!resumes);
    }
    let (reply, _) = candidate
        .desktop_request(DesktopRequest::SetLocale {
            request_id: 7,
            locale: Locale::En,
        })
        .await;
    assert_eq!(reply["error"]["code"], "CONFLICT");
    assert!(!candidate.desktop_initialized);
    assert!(candidate.desktop_startup);
    assert!(candidate.pending_app_update_profile);
    staging.promote()?;
    // Promotion happens from the renderer handshake, so the first request that
    // is no longer a preview completes activation exactly once.
    let (reply, resumes) = candidate
        .desktop_request(DesktopRequest::SetLocale {
            request_id: 8,
            locale: Locale::En,
        })
        .await;
    assert_eq!(reply["value"], true);
    assert!(resumes);
    assert!(!candidate.pending_app_update_profile);
    assert!(!candidate.desktop_startup);
    assert_eq!(candidate.state.setting(UI_LOCALE)?.as_deref(), Some("en"));
    let (_, resumes) = candidate
        .desktop_request(DesktopRequest::Snapshot { request_id: 9 })
        .await;
    assert!(!resumes);
    Ok(())
}
