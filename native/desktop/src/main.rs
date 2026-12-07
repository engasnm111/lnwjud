#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod bridge;
mod cli;
mod shell;

use std::{
    error::Error,
    path::PathBuf,
    process::ExitCode,
    sync::atomic::{AtomicBool, Ordering},
};

use clap::Parser;
use lnwjud_runtime::app_updates::{self, SetupLink};
use serde_json::{Map, Value};
use tauri::{
    AppHandle, Context, Emitter, Manager, RunEvent, State, Url, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, WindowEvent, Wry, async_runtime,
    utils::config::{AppDirectoriesOverride, Color},
    webview::{NewWindowResponse, PermissionResponse},
};
use tokio::sync::{Mutex, OnceCell, Semaphore};

use bridge::{IpcError, IpcResult, RuntimeSession};
use cli::Args;
use shell::{FilePicker, SystemTray};

const MAIN_WINDOW: &str = "main";
const LOG_WINDOW: &str = "log-viewer";
const MAXIMIZED_EVENT: &str = "desktop-window-maximized";
const APP_ENTRY: &str = "index.html";
#[cfg(windows)]
const APP_ORIGIN: (&str, &str) = ("http", "tauri.localhost");
#[cfg(not(windows))]
const APP_ORIGIN: (&str, &str) = ("tauri", "localhost");

struct Desktop {
    profile: cli::Profile,
    runtime: RuntimeSession,
    instance_guard: std::sync::Mutex<Option<lnwjud_runtime::profile_ipc::DesktopInstanceGuard>>,
    tray: Option<SystemTray>,
    tray_english: AtomicBool,
    ready_file: Option<PathBuf>,
    snapshot_succeeded: AtomicBool,
    ready: OnceCell<()>,
    checking_updates: Semaphore,
    installing_update: AtomicBool,
    importing_profile: Mutex<()>,
    automatic_update_supported: bool,
    #[cfg(windows)]
    portable_update_executable: Option<PathBuf>,
    #[cfg(any(windows, target_os = "linux"))]
    staged_update_profile: Option<PathBuf>,
    #[cfg(any(windows, target_os = "linux"))]
    show_after_update: AtomicBool,
    picking_file: Semaphore,
    log_window: Mutex<()>,
    maximized: AtomicBool,
    cleaned_up: AtomicBool,
}

impl Desktop {
    fn refresh_tray_locale(&self) {
        if let Some(tray) = &self.tray {
            let english = self.runtime.english();
            if self.tray_english.swap(english, Ordering::Relaxed) != english {
                tray.set_english(english);
            }
        }
    }

    async fn renderer_ready(&self) -> IpcResult<()> {
        if !self.snapshot_succeeded.load(Ordering::Acquire) {
            return Err(IpcError::new(
                "CONFLICT",
                "The desktop profile is still starting",
            ));
        }
        self.ready
            .get_or_try_init(|| async {
                if let Some(path) = self.ready_file.clone() {
                    async_runtime::spawn_blocking(move || cli::write_new(&path, b"ready"))
                        .await
                        .map_err(|_| {
                            IpcError::new("INTERNAL_ERROR", "Could not signal renderer readiness")
                        })?
                        .map_err(|error| IpcError::new("INTERNAL_ERROR", error.to_string()))?;
                }
                Ok(())
            })
            .await
            .copied()
    }
}

#[allow(unused_variables)]
fn current_release_flavor(desktop: &Desktop) -> app_updates::ReleaseFlavor {
    #[cfg(windows)]
    {
        if desktop.portable_update_executable.is_some() {
            app_updates::ReleaseFlavor::WindowsPortable
        } else {
            app_updates::ReleaseFlavor::WindowsSetup
        }
    }
    #[cfg(target_os = "macos")]
    {
        if cfg!(target_arch = "aarch64") {
            app_updates::ReleaseFlavor::MacOsArm64
        } else {
            app_updates::ReleaseFlavor::MacOsX64
        }
    }
    #[cfg(target_os = "linux")]
    {
        let appimage =
            app_updates::appimage::supported() || std::env::var_os("APPIMAGE").is_some();
        match (appimage, cfg!(target_arch = "aarch64")) {
            (true, true) => app_updates::ReleaseFlavor::LinuxAppImageArm64,
            (true, false) => app_updates::ReleaseFlavor::LinuxAppImageX64,
            (false, true) => app_updates::ReleaseFlavor::LinuxDebArm64,
            (false, false) => app_updates::ReleaseFlavor::LinuxDebX64,
        }
    }
}

enum ShellCommand {
    Minimize,
    ToggleMaximize,
    IsMaximized,
    Close,
    StartDrag,
    RendererReady,
    CheckAppUpdate,
    AppUpdateCapability,
    InstallAppUpdate(String),
    OpenAppRelease(String),
    OpenExternalSetupPage(SetupLink),
    ChooseFile(FilePicker),
    OpenLogViewer,
    ScheduleRestoreBackup(String),
    RestoreRecovery(Map<String, Value>),
    FactoryReset,
    ExportWorkLog(Value),
    CaptureIncident,
    GetPortableMigrationStatus,
    DismissPortableMigrationPrompt,
    ImportExistingProfileIntoPortable(PathBuf),
}

impl ShellCommand {
    fn from_request(name: &str, request: &Map<String, Value>) -> IpcResult<Option<Self>> {
        let invalid = || IpcError::new("INVALID_INPUT", "Invalid desktop command fields");
        let command = match name {
            "windowMinimize" => Self::Minimize,
            "windowToggleMaximize" => Self::ToggleMaximize,
            "windowIsMaximized" => Self::IsMaximized,
            "windowClose" => Self::Close,
            "windowStartDrag" => Self::StartDrag,
            "rendererReady" => Self::RendererReady,
            "checkAppUpdate" => Self::CheckAppUpdate,
            "appUpdateCapability" => Self::AppUpdateCapability,
            "installAppUpdate" if request.len() == 2 => {
                let version = request
                    .get("version")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty() && s.len() <= 64)
                    .ok_or_else(invalid)?;
                return Ok(Some(Self::InstallAppUpdate(version.to_owned())));
            }
            "installAppUpdate" => return Err(invalid()),
            "chooseTunnelClientPath" => Self::ChooseFile(FilePicker::TunnelClient),
            "chooseWorkflowDataFile" => Self::ChooseFile(FilePicker::WorkflowData),
            "openLogViewer" => Self::OpenLogViewer,
            "factoryReset" => Self::FactoryReset,
            "getPortableMigrationStatus" => Self::GetPortableMigrationStatus,
            "dismissPortableMigrationPrompt" => Self::DismissPortableMigrationPrompt,
            "importExistingProfileIntoPortable" if request.len() == 2 => {
                let source = request
                    .get("sourcePath")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty() && s.len() <= 4096)
                    .ok_or_else(invalid)?;
                return Ok(Some(Self::ImportExistingProfileIntoPortable(PathBuf::from(
                    source,
                ))));
            }
            "importExistingProfileIntoPortable" => return Err(invalid()),
            "exportWorkLog" => {
                if request.len() != 3
                    || !request
                        .get("rowIds")
                        .and_then(Value::as_array)
                        .is_some_and(|rows| {
                            !rows.is_empty()
                                && rows.len() <= 5000
                                && rows.iter().all(|row| {
                                    row.as_str()
                                        .is_some_and(|id| !id.is_empty() && id.len() <= 1024)
                                })
                        })
                    || !matches!(
                        request.get("locale").and_then(Value::as_str),
                        Some("th" | "en")
                    )
                {
                    return Err(invalid());
                }
                return Ok(Some(Self::ExportWorkLog(Value::Object(request.clone()))));
            }
            "captureIncident" => Self::CaptureIncident,
            "scheduleRestoreBackup" if request.len() == 2 => {
                let id = request
                    .get("backupId")
                    .and_then(Value::as_str)
                    .filter(|id| {
                        !id.is_empty()
                            && id.len() <= 128
                            && id.bytes().all(|byte| {
                                byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
                            })
                    })
                    .ok_or_else(invalid)?;
                return Ok(Some(Self::ScheduleRestoreBackup(id.to_owned())));
            }
            "restoreRecoveryItem" | "restoreCheckpoint" => {
                let id_key = if name == "restoreRecoveryItem" {
                    "recoveryId"
                } else {
                    "checkpointId"
                };
                let valid_id = |key: &str| {
                    request.get(key).and_then(Value::as_str).is_some_and(|id| {
                        !id.is_empty()
                            && id.len() <= 128
                            && id.bytes().all(|byte| {
                                byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
                            })
                    })
                };
                if request.len() != 3 || !valid_id("workspaceId") || !valid_id(id_key) {
                    return Err(invalid());
                }
                return Ok(Some(Self::RestoreRecovery(request.clone())));
            }
            "openAppRelease" if request.len() == 2 => {
                let version = request
                    .get("version")
                    .and_then(Value::as_str)
                    .filter(|version| version.len() <= 64)
                    .ok_or_else(invalid)?;
                return Ok(Some(Self::OpenAppRelease(version.to_owned())));
            }
            "openExternalSetupPage" if request.len() == 2 => {
                let target = request
                    .get("target")
                    .and_then(Value::as_str)
                    .filter(|target| target.len() <= 32)
                    .ok_or_else(invalid)?;
                let target = serde_json::from_value(Value::String(target.to_owned()))
                    .map_err(|_| invalid())?;
                return Ok(Some(Self::OpenExternalSetupPage(target)));
            }
            "openAppRelease" | "openExternalSetupPage" | "scheduleRestoreBackup" => {
                return Err(invalid());
            }
            _ => return Ok(None),
        };
        if request.len() != 1 {
            return Err(invalid());
        }
        Ok(Some(command))
    }

    async fn invoke(self, window: &WebviewWindow, desktop: &Desktop) -> IpcResult<Value> {
        let error = |error: tauri::Error| IpcError::new("WINDOW_ERROR", error.to_string());
        match self {
            Self::Minimize => window.minimize().map_err(error)?,
            Self::StartDrag => window.start_dragging().map_err(error)?,
            Self::Close => window.close().map_err(error)?,
            Self::IsMaximized => return window.is_maximized().map(Value::Bool).map_err(error),
            Self::ToggleMaximize => {
                let maximize = !window.is_maximized().map_err(error)?;
                if maximize {
                    window.maximize().map_err(error)?;
                } else {
                    window.unmaximize().map_err(error)?;
                }
                return Ok(Value::Bool(maximize));
            }
            Self::RendererReady => {
                desktop.renderer_ready().await?;
                #[cfg(any(windows, target_os = "linux"))]
                if let Some(path) = &desktop.staged_update_profile {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
                    loop {
                        if lnwjud_runtime::desktop_profile::app_update_profile_is_active(path)? {
                            if desktop.show_after_update.load(Ordering::Acquire) {
                                window.show().map_err(|_| {
                                    IpcError::new(
                                        "INTERNAL_ERROR",
                                        "Could not show the updated Desktop",
                                    )
                                })?;
                            }
                            break;
                        }
                        if std::time::Instant::now() >= deadline {
                            return Err(IpcError::new(
                                "CONFLICT",
                                "The updated profile has not been activated",
                            ));
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    }
                }
            }
            Self::CheckAppUpdate => {
                let _check = desktop.checking_updates.try_acquire().map_err(|_| {
                    IpcError::new("CONFLICT", "A release check is already in progress")
                })?;
                let flavor = current_release_flavor(&desktop);
                return Ok(app_updates::latest_for(flavor)
                    .await?
                    .map_or(Value::Null, Value::String));
            }
            Self::AppUpdateCapability => {
                return Ok(Value::Bool(desktop.automatic_update_supported));
            }
            Self::InstallAppUpdate(version) => {
                #[cfg(any(windows, target_os = "linux"))]
                {
                    if !desktop.automatic_update_supported {
                        return Err(IpcError::new(
                            "INVALID_INPUT",
                            "Silent update is unavailable for this desktop package",
                        ));
                    }
                    if let Some(path) = &desktop.staged_update_profile
                        && !lnwjud_runtime::desktop_profile::app_update_profile_is_active(path)?
                    {
                        return Err(IpcError::new(
                            "CONFLICT",
                            "The previous app update has not finished",
                        ));
                    }
                    if desktop.installing_update.swap(true, Ordering::AcqRel) {
                        return Err(IpcError::new(
                            "CONFLICT",
                            "An update is already in progress",
                        ));
                    }
                    let result: IpcResult<PathBuf> = async {
                        let progress = |percent| {
                            let _ = window.emit(
                                "desktop-update-progress",
                                serde_json::json!({ "version": version, "percent": percent }),
                            );
                        };
                        #[cfg(windows)]
                        let staged = match &desktop.portable_update_executable {
                            Some(path) => {
                                app_updates::windows::stage_portable(path, &version, progress)
                                    .await?
                            }
                            None => {
                                app_updates::windows::stage(&version, |percent| progress(percent))
                                    .await?
                            }
                        };
                        #[cfg(target_os = "linux")]
                        let staged = app_updates::appimage::stage(&version, progress).await?;
                        let deadline =
                            std::time::Instant::now() + std::time::Duration::from_secs(60);
                        loop {
                            match desktop
                                .runtime
                                .request(Map::from_iter([(
                                    "command".into(),
                                    Value::from("prepareAppUpdate"),
                                )]))
                                .await
                            {
                                Ok(_) => break,
                                Err(error)
                                    if error.is_conflict()
                                        && std::time::Instant::now() < deadline =>
                                {
                                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                                }
                                Err(error) => return Err(error),
                            }
                        }
                        match staged.launch().await {
                            Ok(marker) => Ok(marker),
                            Err(error) => {
                                let _ = desktop
                                    .runtime
                                    .request(Map::from_iter([(
                                        "command".into(),
                                        Value::from("cancelAppUpdate"),
                                    )]))
                                    .await;
                                Err(error.into())
                            }
                        }
                    }
                    .await;
                    match result {
                        Ok(marker) => {
                            quit_for_update(window.app_handle(), marker);
                            return Ok(serde_json::json!({"accepted": true}));
                        }
                        Err(error) => {
                            desktop.installing_update.store(false, Ordering::Release);
                            return Err(error);
                        }
                    }
                }
                #[cfg(not(any(windows, target_os = "linux")))]
                {
                    let _ = version;
                    return Err(IpcError::new(
                        "INVALID_INPUT",
                        "Silent update is not supported on this platform",
                    ));
                }
            }
            Self::OpenAppRelease(version) => app_updates::open_release(&version).await?,
            Self::OpenExternalSetupPage(target) => app_updates::open_setup(target).await?,
            Self::ChooseFile(picker) => {
                let _picker = desktop.picking_file.try_acquire().map_err(|_| {
                    IpcError::new("CONFLICT", "A desktop file picker is already open")
                })?;
                return picker.choose(window).await;
            }
            Self::OpenLogViewer => {
                open_log_viewer(window.app_handle()).await.map_err(error)?;
                return Ok(serde_json::json!({ "opened": true }));
            }
            Self::ScheduleRestoreBackup(id) => {
                let _dialog = desktop
                    .picking_file
                    .try_acquire()
                    .map_err(|_| IpcError::new("CONFLICT", "A desktop dialog is already open"))?;
                return shell::schedule_backup_restore(window, &desktop.runtime, id).await;
            }
            Self::RestoreRecovery(request) => {
                let _dialog = desktop
                    .picking_file
                    .try_acquire()
                    .map_err(|_| IpcError::new("CONFLICT", "A desktop dialog is already open"))?;
                return shell::confirm_recovery_restore(window, &desktop.runtime, request).await;
            }
            Self::FactoryReset => {
                let _dialog = desktop
                    .picking_file
                    .try_acquire()
                    .map_err(|_| IpcError::new("CONFLICT", "A desktop dialog is already open"))?;
                let value = shell::factory_reset(window, &desktop.runtime).await?;
                if value["accepted"] == true {
                    crate::quit(window.app_handle(), 0);
                }
                return Ok(value);
            }
            Self::ExportWorkLog(request) => {
                let _dialog = desktop
                    .picking_file
                    .try_acquire()
                    .map_err(|_| IpcError::new("CONFLICT", "A desktop dialog is already open"))?;
                return shell::export_work_log(window, &desktop.runtime, request).await;
            }
            Self::CaptureIncident => {
                let _dialog = desktop
                    .picking_file
                    .try_acquire()
                    .map_err(|_| IpcError::new("CONFLICT", "A desktop dialog is already open"))?;
                return shell::capture_incident(window, &desktop.runtime).await;
            }
            Self::GetPortableMigrationStatus => {
                #[cfg(windows)]
                if let Some(root) = desktop.profile.portable_root.clone() {
                    let status = async_runtime::spawn_blocking(move || {
                        lnwjud_runtime::desktop_profile::portable_migration_status(&root)
                    })
                    .await
                    .map_err(|_| {
                        IpcError::new("INTERNAL_ERROR", "Could not inspect portable profile status")
                    })??;
                    return serde_json::to_value(status).map_err(|_| {
                        IpcError::new("INTERNAL_ERROR", "Could not encode portable profile status")
                    });
                }
                return serde_json::to_value(
                    lnwjud_runtime::desktop_profile::PortableMigrationStatus::non_portable(),
                )
                .map_err(|_| {
                    IpcError::new("INTERNAL_ERROR", "Could not encode portable profile status")
                });
            }
            Self::DismissPortableMigrationPrompt => {
                #[cfg(windows)]
                if let Some(root) = desktop.profile.portable_root.clone() {
                    let dismissed = async_runtime::spawn_blocking(move || {
                        lnwjud_runtime::desktop_profile::dismiss_portable_migration_prompt(&root)
                    })
                    .await
                    .map_err(|_| {
                        IpcError::new("INTERNAL_ERROR", "Could not update portable migration state")
                    })??;
                    return Ok(serde_json::json!({ "dismissed": dismissed }));
                }
                return Ok(serde_json::json!({ "dismissed": false }));
            }
            Self::ImportExistingProfileIntoPortable(source_path) => {
                #[cfg(windows)]
                {
                    let Some(root) = desktop.profile.portable_root.clone() else {
                        return Err(IpcError::new(
                            "INVALID_INPUT",
                            "Portable profile import is only available in Windows Portable mode",
                        ));
                    };
                    if desktop.installing_update.load(Ordering::Acquire) {
                        return Err(IpcError::new(
                            "CONFLICT",
                            "Cannot import a profile while an update is being installed",
                        ));
                    }
                    let _import = desktop.importing_profile.try_lock().map_err(|_| {
                        IpcError::new("CONFLICT", "A portable profile import is already in progress")
                    })?;
                    let staged = async_runtime::spawn_blocking(move || {
                        lnwjud_runtime::desktop_profile::stage_portable_profile_import(
                            &root,
                            &source_path,
                            None,
                        )
                    })
                    .await
                    .map_err(|_| {
                        IpcError::new("INTERNAL_ERROR", "Could not stage portable profile import")
                    })??;
                    let result = desktop
                        .runtime
                        .rebind_after_profile_change(move || staged.commit())
                        .await?;
                    desktop.refresh_tray_locale();
                    return serde_json::to_value(result).map_err(|_| {
                        IpcError::new("INTERNAL_ERROR", "Could not encode portable import result")
                    });
                }
                #[cfg(not(windows))]
                {
                    let _ = source_path;
                    return Err(IpcError::new(
                        "INVALID_INPUT",
                        "Portable profile import is only available in Windows Portable mode",
                    ));
                }
            }
        }
        Ok(Value::Null)
    }
}

#[tauri::command]
async fn desktop_request(
    window: WebviewWindow,
    desktop: State<'_, Desktop>,
    request: Value,
) -> IpcResult<Value> {
    if !window
        .url()
        .is_ok_and(|url| trusted_renderer(window.label(), &url))
    {
        return Err(IpcError::new(
            "PERMISSION_DENIED",
            "Desktop origin is not trusted",
        ));
    }
    let invalid_shape = || IpcError::new("INVALID_INPUT", "Expected a desktop command object");
    let Value::Object(request) = request else {
        return Err(invalid_shape());
    };
    let command = request
        .get("command")
        .and_then(Value::as_str)
        .ok_or_else(invalid_shape)?;
    if !renderer_may_request(window.label(), command) {
        return Err(IpcError::new(
            "PERMISSION_DENIED",
            "This window cannot use the requested command",
        ));
    }
    if command == "exportLogs" {
        let _picker = desktop
            .picking_file
            .try_acquire()
            .map_err(|_| IpcError::new("CONFLICT", "A desktop file picker is already open"))?;
        return shell::export_logs(&window, &desktop.runtime, request).await;
    }
    if let Some(command) = ShellCommand::from_request(command, &request)? {
        return command.invoke(&window, &desktop).await;
    }
    let snapshot = command == "snapshot";
    let response = desktop.runtime.request(request).await?;
    desktop.refresh_tray_locale();
    if snapshot {
        desktop.snapshot_succeeded.store(true, Ordering::Release);
    }
    Ok(response)
}

fn renderer_may_request(label: &str, command: &str) -> bool {
    match label {
        MAIN_WINDOW => !matches!(
            command,
            "renderLogExport"
                | "prepareBackupRestore"
                | "scheduleNativeBackupRestore"
                | "prepareAppUpdate"
                | "cancelAppUpdate"
        ),
        LOG_WINDOW => matches!(
            command,
            "snapshot"
                | "getLogSnapshot"
                | "getLogEvents"
                | "resolveActivityTargetDetail"
                | "searchActivityTargetDetails"
                | "loadLogSessionHistory"
                | "clearLogBuffer"
                | "exportLogs"
                | "windowClose"
        ),
        _ => false,
    }
}

fn trusted_renderer(label: &str, url: &Url) -> bool {
    packaged_entry(url)
        && match label {
            MAIN_WINDOW => url.fragment().is_none(),
            LOG_WINDOW => url.fragment() == Some(LOG_WINDOW),
            _ => false,
        }
}

fn packaged_entry(url: &Url) -> bool {
    url.scheme() == APP_ORIGIN.0
        && url.host_str() == Some(APP_ORIGIN.1)
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && matches!(url.path(), "/" | "/index.html")
}

/// A staged start must not fail just because the default profile root cannot
/// be resolved. An unknown default is treated as non-default so the candidate
/// keeps its own WebView data directory instead of inheriting another user's
/// or the installed application's profile.
#[cfg(windows)]
fn staged_webview_needs_own_root(
    staged_root: &std::path::Path,
    default_root: Option<&std::path::Path>,
) -> bool {
    !default_root.is_some_and(|default_root| {
        std::fs::canonicalize(default_root).is_ok_and(|default_root| {
            std::fs::canonicalize(staged_root).is_ok_and(|staged_root| staged_root == default_root)
        })
    })
}

fn packaged_window<'a, M: Manager<Wry>>(
    app: &'a M,
    label: &'static str,
    entry: &str,
) -> WebviewWindowBuilder<'a, Wry, M> {
    WebviewWindowBuilder::new(app, label, WebviewUrl::App(entry.into()))
        .background_color(Color(7, 9, 14, 255))
        .devtools(false)
        .on_navigation(move |url| trusted_renderer(label, url))
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .on_permission_request(|_, _| PermissionResponse::Deny)
        .on_download(|_, _| false)
}

async fn open_log_viewer(app: &AppHandle) -> tauri::Result<()> {
    let desktop = app.state::<Desktop>();
    let _opening = desktop.log_window.lock().await;
    if let Some(window) = app.get_webview_window(LOG_WINDOW) {
        window.show()?;
        window.unminimize()?;
        return window.set_focus();
    }
    let window = packaged_window(app, LOG_WINDOW, "index.html#log-viewer")
        .title("lnwjud — Live Logs")
        .inner_size(960.0, 680.0);
    #[cfg(target_os = "macos")]
    let window = window.incognito(app.config().app.app_directories_override.is_some());
    window.build()?;
    Ok(())
}

fn quit(app: &AppHandle, code: i32) {
    // During staging, normal close must not race the worker handoff.
    if app
        .state::<Desktop>()
        .installing_update
        .load(Ordering::Acquire)
    {
        return;
    }
    quit_with_marker(app, code, None);
}

#[cfg(any(windows, target_os = "linux"))]
fn quit_for_update(app: &AppHandle, marker: PathBuf) {
    quit_with_marker(app, 0, Some(marker));
}

fn quit_with_marker(app: &AppHandle, code: i32, marker: Option<PathBuf>) {
    let Some(task) = app.state::<Desktop>().runtime.begin_shutdown() else {
        return;
    };
    let app = app.clone();
    async_runtime::spawn(async move {
        let code = match task.await {
            Ok(Ok(())) => code,
            Ok(Err(error)) => {
                eprintln!("lnwjud: {error}");
                1
            }
            Err(error) => {
                eprintln!("lnwjud: {error}");
                1
            }
        };
        let code = if code == 0
            && let Some(marker) = marker
        {
            if cli::write_new(&marker, b"ready").is_err() {
                1
            } else {
                0
            }
        } else {
            code
        };
        app.state::<Desktop>()
            .cleaned_up
            .store(true, Ordering::Release);
        app.state::<Desktop>()
            .instance_guard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        app.exit(code);
    });
}

fn run() -> Result<ExitCode, Box<dyn Error>> {
    let args = Args::parse();
    args.validate_paths()?;
    #[cfg(windows)]
    if args.legacy_update_launch {
        app_updates::windows::require_unelevated_desktop()?;
    }
    #[cfg(any(windows, target_os = "linux"))]
    let staged_update_profile = args
        .profile
        .staged_app_profile
        .as_ref()
        .map(|path| lnwjud_runtime::desktop_profile::resolve_app_update_profile(path))
        .transpose()?;
    #[cfg(windows)]
    if staged_update_profile.is_some() {
        app_updates::windows::require_unelevated_desktop()?;
    }
    #[cfg(any(windows, target_os = "linux"))]
    let staged_start = staged_update_profile.is_some();
    #[cfg(not(any(windows, target_os = "linux")))]
    let staged_start = false;
    #[cfg(target_os = "linux")]
    if args.apply_staged_appimage_update {
        if let Err(error) = async_runtime::block_on(app_updates::appimage::apply_staged()) {
            eprintln!("lnwjud: {error}");
            rfd::MessageDialog::new()
                .set_title("lnwjud update")
                .set_description(error.to_string())
                .set_level(rfd::MessageLevel::Error)
                .show();
            return Ok(ExitCode::FAILURE);
        }
        return Ok(ExitCode::SUCCESS);
    }
    #[cfg(windows)]
    if args.apply_staged_app_update || args.apply_staged_portable_update {
        let result = if args.apply_staged_portable_update {
            async_runtime::block_on(app_updates::windows::apply_staged_portable())
        } else {
            async_runtime::block_on(app_updates::windows::apply_staged())
        };
        if let Err(error) = result {
            rfd::MessageDialog::new()
                .set_title("lnwjud update")
                .set_description(error.to_string())
                .set_level(rfd::MessageLevel::Error)
                .show();
            return Ok(ExitCode::FAILURE);
        }
        return Ok(ExitCode::SUCCESS);
    }
    #[cfg(windows)]
    let installed_update_supported =
        args.profile.isolated_root().is_none() && app_updates::windows::supported();
    #[cfg(windows)]
    let portable_update_executable = args.portable_executable.filter(|executable| {
        args.profile
            .portable_root
            .as_ref()
            .is_some_and(|root| app_updates::windows::supports_portable(executable, root))
    });
    #[cfg(windows)]
    let automatic_update_supported =
        installed_update_supported || portable_update_executable.is_some();
    #[cfg(target_os = "linux")]
    let automatic_update_supported =
        args.profile.isolated_root().is_none() && app_updates::appimage::supported();
    #[cfg(not(any(windows, target_os = "linux")))]
    let automatic_update_supported = false;
    let mut context: Context<Wry> = tauri::generate_context!();
    if let Some(path) = &args.desktop_build_info {
        cli::write_build_info(&context, path)?;
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(root) = args.profile.isolated_root() {
        context.config_mut().app.app_directories_override =
            Some(AppDirectoriesOverride::Root(root.join("webview")));
    }
    #[cfg(windows)]
    if args.profile.portable_root.is_none()
        && let Some(root) = staged_update_profile
            .as_deref()
            .and_then(std::path::Path::parent)
            .and_then(std::path::Path::parent)
        && staged_webview_needs_own_root(
            root,
            lnwjud_runtime::desktop_profile::default_root()
                .ok()
                .as_deref(),
        )
    {
        context.config_mut().app.app_directories_override =
            Some(AppDirectoriesOverride::Root(root.join("webview")));
    }
    let executor = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    async_runtime::set(executor.handle().clone());

    if args.ready_file.is_none()
        && args.profile.can_prompt_legacy_choice()
        && let Ok(root) = lnwjud_runtime::desktop_profile::default_root()
    {
        if let lnwjud_runtime::desktop_profile::StartupProfileResolution::MultipleLegacy(
            candidates,
        ) = lnwjud_runtime::desktop_profile::resolve_or_list_legacy_profiles(&root, None, None)?
        {
            match choose_legacy_profile_interactively(&candidates)? {
                Some(chosen) => {
                    lnwjud_runtime::desktop_profile::initialize(&root, Some(&chosen), None)?;
                }
                None => {
                    lnwjud_runtime::desktop_profile::initialize_fresh(&root)?;
                }
            }
        }
    }

    let lock_dir = args.profile.instance_lock_dir()?;
    let mut instance_guard = match executor.block_on(
        lnwjud_runtime::profile_ipc::acquire_or_activate_desktop(&lock_dir),
    )? {
        lnwjud_runtime::profile_ipc::DesktopInstanceOutcome::ActivatedExisting => {
            return Ok(ExitCode::SUCCESS);
        }
        lnwjud_runtime::profile_ipc::DesktopInstanceOutcome::Primary(guard) => guard,
    };

    let app = tauri::Builder::default()
        .setup(move |app| {
            let start_minimized =
                lnwjud_runtime::desktop_profile::start_minimized(&args.profile.resolve()?);
            let tray = match SystemTray::install(app) {
                Ok(tray) => Some(tray),
                Err(error) => {
                    eprintln!("lnwjud tray: {error}");
                    None
                }
            };
            let early_activate = instance_guard.take_pending_activation();
            let activation_rx = instance_guard.take_receiver();
            let hide_on_start = start_minimized && tray.is_some() && !early_activate;
            #[cfg(any(windows, target_os = "linux"))]
            let staged_for_activation = staged_update_profile.clone();
            app.manage(Desktop {
                profile: args.profile.clone(),
                runtime: RuntimeSession::start(args.profile),
                instance_guard: std::sync::Mutex::new(Some(instance_guard)),
                tray,
                tray_english: AtomicBool::new(false),
                ready_file: args.ready_file,
                snapshot_succeeded: AtomicBool::new(false),
                ready: OnceCell::new(),
                checking_updates: Semaphore::new(1),
                installing_update: AtomicBool::new(false),
                importing_profile: Mutex::new(()),
                automatic_update_supported,
                #[cfg(windows)]
                portable_update_executable,
                #[cfg(any(windows, target_os = "linux"))]
                staged_update_profile,
                #[cfg(any(windows, target_os = "linux"))]
                show_after_update: AtomicBool::new(!hide_on_start),
                picking_file: Semaphore::new(1),
                log_window: Mutex::new(()),
                maximized: AtomicBool::new(false),
                cleaned_up: AtomicBool::new(false),
            });
            let window = packaged_window(app, MAIN_WINDOW, APP_ENTRY)
                .title("lnwjud")
                .inner_size(1280.0, 800.0)
                .visible(!hide_on_start && !staged_start);
            #[cfg(windows)]
            let window = window.decorations(false);
            #[cfg(target_os = "macos")]
            let window = window
                .title_bar_style(tauri::TitleBarStyle::Overlay)
                .hidden_title(true)
                .traffic_light_position(tauri::LogicalPosition::new(12.0, 12.0))
                .incognito(app.config().app.app_directories_override.is_some());
            window.build()?;
            if let Some(mut rx) = activation_rx {
                let app_handle = app.handle().clone();
                async_runtime::spawn(async move {
                    while rx.recv().await.is_some() {
                        #[cfg(any(windows, target_os = "linux"))]
                        if let Some(path) = &staged_for_activation
                            && !lnwjud_runtime::desktop_profile::app_update_profile_is_active(path)
                                .unwrap_or(false)
                        {
                            app_handle
                                .state::<Desktop>()
                                .show_after_update
                                .store(true, Ordering::Release);
                            continue;
                        }
                        shell::show_main_window(&app_handle);
                    }
                });
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != MAIN_WINDOW {
                return;
            }
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    api.prevent_close();
                    let desktop = window.state::<Desktop>();
                    if desktop.snapshot_succeeded.load(Ordering::Acquire)
                        && desktop.tray.is_some()
                        && desktop.runtime.close_to_tray()
                        && window.hide().is_ok()
                    {
                        return;
                    }
                    quit(window.app_handle(), 0);
                }
                WindowEvent::Resized(_) => {
                    let desktop = window.state::<Desktop>();
                    if let Ok(maximized) = window.is_maximized()
                        && desktop.maximized.swap(maximized, Ordering::Relaxed) != maximized
                    {
                        let _ = window.emit(MAXIMIZED_EVENT, maximized);
                    }
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![desktop_request])
        .build(context)?;

    let code = app.run_return(|app, event| {
        if let RunEvent::ExitRequested { api, code, .. } = event
            && !app.state::<Desktop>().cleaned_up.load(Ordering::Acquire)
        {
            api.prevent_exit();
            quit(app, code.unwrap_or(0));
        }
    });
    Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)))
}

fn ready_file_from_args<I: IntoIterator<Item = std::ffi::OsString>>(args: I) -> Option<PathBuf> {
    let mut args = args.into_iter();
    while let Some(argument) = args.next() {
        if argument == "--ready-file" {
            return args.next().map(PathBuf::from);
        }
        if let Some(value) = argument
            .to_str()
            .and_then(|argument| argument.strip_prefix("--ready-file="))
        {
            return Some(PathBuf::from(value));
        }
    }
    std::env::var_os("LNWJUD_DESKTOP_READY").map(PathBuf::from)
}

fn main() -> ExitCode {
    let ready = ready_file_from_args(std::env::args_os());
    if let Some(ready) = ready.clone() {
        let marker = ready.with_extension("error");
        std::panic::set_hook(Box::new(move |info| {
            let detail = if let Some(text) = info.payload().downcast_ref::<&str>() {
                (*text).to_owned()
            } else if let Some(text) = info.payload().downcast_ref::<String>() {
                text.clone()
            } else {
                "Desktop panicked".to_owned()
            };
            let _ = std::fs::write(
                &marker,
                format!(
                    "panic: {detail}\nlocation: {}\n",
                    info.location()
                        .map(|location| location.to_string())
                        .unwrap_or_else(|| "unknown".to_owned())
                ),
            );
            eprintln!("lnwjud panic: {detail}");
        }));
    }
    match run() {
        Ok(code) => code,
        Err(error) => {
            // The fixture-facing ready file is the only deterministic channel
            // for a packaged Desktop error; leave its diagnostic next to it.
            if let Some(ready) = ready {
                let _ =
                    cli::write_new(&ready.with_extension("error"), error.to_string().as_bytes());
            } else {
                #[cfg(windows)]
                rfd::MessageDialog::new()
                    .set_title("lnwjud")
                    .set_description(error.to_string())
                    .set_level(rfd::MessageLevel::Error)
                    .set_buttons(rfd::MessageButtons::Ok)
                    .show();
            }
            eprintln!("lnwjud: {error}");
            ExitCode::FAILURE
        }
    }
}

fn choose_legacy_profile_interactively(
    candidates: &[lnwjud_runtime::profiles::LegacyProfileSummary],
) -> Result<Option<PathBuf>, Box<dyn Error>> {
    use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
    let summary = candidates
        .iter()
        .enumerate()
        .map(|(index, item)| {
            format!(
                "{}. {} ({} workspaces, {} settings)",
                index + 1,
                item.data_path.display(),
                item.workspace_count,
                item.settings_count
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    if candidates.len() == 2 {
        let first_btn = format!("Use #1 ({} ws)", candidates[0].workspace_count);
        let second_btn = format!("Use #2 ({} ws)", candidates[1].workspace_count);
        let fresh_btn = "Start Fresh".to_owned();
        let result = MessageDialog::new()
            .set_title("lnwjud — Choose profile to migrate")
            .set_description(format!(
                "Multiple existing lnwjud profiles were found. Choose which profile to import, or start a fresh empty profile:\n\n{summary}"
            ))
            .set_level(MessageLevel::Info)
            .set_buttons(MessageButtons::YesNoCancelCustom(
                first_btn.clone(),
                second_btn.clone(),
                fresh_btn.clone(),
            ))
            .show();
        return match result {
            MessageDialogResult::Custom(choice) if choice == first_btn => {
                Ok(Some(candidates[0].data_path.clone()))
            }
            MessageDialogResult::Custom(choice) if choice == second_btn => {
                Ok(Some(candidates[1].data_path.clone()))
            }
            MessageDialogResult::Yes => Ok(Some(candidates[0].data_path.clone())),
            MessageDialogResult::No => Ok(Some(candidates[1].data_path.clone())),
            MessageDialogResult::Custom(choice) if choice == fresh_btn => Ok(None),
            _ => Err("Profile selection was cancelled. No existing data was changed.".into()),
        };
    }

    for (index, candidate) in candidates.iter().enumerate() {
        let import_btn = format!("Import #{}", index + 1);
        let next_btn = if index + 1 < candidates.len() {
            "Next option".to_owned()
        } else {
            "Cancel".to_owned()
        };
        let fresh_btn = "Start Fresh".to_owned();
        let result = MessageDialog::new()
            .set_title("lnwjud — Choose profile to migrate")
            .set_description(format!(
                "Multiple existing lnwjud profiles were found:\n\n{summary}\n\nCandidate #{}:\n{}",
                index + 1,
                candidate.data_path.display()
            ))
            .set_level(MessageLevel::Info)
            .set_buttons(MessageButtons::YesNoCancelCustom(
                import_btn.clone(),
                next_btn.clone(),
                fresh_btn.clone(),
            ))
            .show();
        match result {
            MessageDialogResult::Custom(choice) if choice == import_btn => {
                return Ok(Some(candidate.data_path.clone()));
            }
            MessageDialogResult::Yes => return Ok(Some(candidate.data_path.clone())),
            MessageDialogResult::Custom(choice) if choice == fresh_btn => return Ok(None),
            MessageDialogResult::Custom(choice)
                if choice == next_btn && index + 1 < candidates.len() =>
            {
                continue;
            }
            MessageDialogResult::No if index + 1 < candidates.len() => continue,
            _ => return Err("Profile selection was cancelled. No existing data was changed.".into()),
        }
    }
    Err("No legacy profile was selected.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_packaged_entry_may_navigate() {
        let (scheme, host) = APP_ORIGIN;
        for path in ["/", "/index.html", "/index.html#settings"] {
            assert!(packaged_entry(
                &Url::parse(&format!("{scheme}://{host}{path}")).unwrap()
            ));
        }
        for url in [
            format!("{scheme}://{host}/other.html"),
            format!("{scheme}://{host}/?remote=1"),
            format!("{scheme}://{host}:19876/index.html"),
            format!("{scheme}://user@{host}/index.html"),
            format!("{scheme}://{host}.example.com/"),
            format!("https://{host}/"),
            "file:///index.html".to_owned(),
            "http://localhost:5173/".to_owned(),
        ] {
            assert!(!packaged_entry(&Url::parse(&url).unwrap()), "{url}");
        }
    }

    #[test]
    fn log_viewer_has_its_own_route_and_only_log_commands() {
        let (scheme, host) = APP_ORIGIN;
        let main = Url::parse(&format!("{scheme}://{host}/")).unwrap();
        let logs = Url::parse(&format!("{scheme}://{host}/index.html#log-viewer")).unwrap();
        assert!(trusted_renderer(MAIN_WINDOW, &main));
        assert!(trusted_renderer(LOG_WINDOW, &logs));
        assert!(!trusted_renderer(MAIN_WINDOW, &logs));
        assert!(!trusted_renderer(LOG_WINDOW, &main));
        assert!(renderer_may_request(LOG_WINDOW, "getLogSnapshot"));
        assert!(renderer_may_request(LOG_WINDOW, "exportLogs"));
        assert!(renderer_may_request(
            LOG_WINDOW,
            "resolveActivityTargetDetail"
        ));
        assert!(renderer_may_request(
            LOG_WINDOW,
            "searchActivityTargetDetails"
        ));
        assert!(!renderer_may_request(LOG_WINDOW, "setPermissionProfile"));
        assert!(!renderer_may_request(LOG_WINDOW, "renderLogExport"));
        assert!(!renderer_may_request(MAIN_WINDOW, "renderLogExport"));
    }

    #[test]
    #[cfg(windows)]
    fn staged_update_keeps_its_webview_isolated_without_a_resolvable_default_root() {
        let staged = tempfile::tempdir().unwrap();
        assert!(staged_webview_needs_own_root(staged.path(), None));
        assert!(!staged_webview_needs_own_root(
            staged.path(),
            Some(staged.path())
        ));
        let other = tempfile::tempdir().unwrap();
        assert!(staged_webview_needs_own_root(
            staged.path(),
            Some(other.path())
        ));
    }

    #[test]
    fn ready_file_argument_supplies_the_failure_marker_path() {
        use std::ffi::OsString;
        assert_eq!(
            ready_file_from_args([
                OsString::from("lnwjud"),
                OsString::from("--ready-file"),
                OsString::from("C:\\fixture\\ready"),
            ]),
            Some(PathBuf::from("C:\\fixture\\ready"))
        );
        assert_eq!(
            ready_file_from_args([
                OsString::from("lnwjud"),
                OsString::from("--ready-file=C:\\fixture\\ready"),
            ]),
            Some(PathBuf::from("C:\\fixture\\ready"))
        );
        assert_eq!(
            ready_file_from_args([OsString::from("lnwjud")]),
            std::env::var_os("LNWJUD_DESKTOP_READY").map(PathBuf::from)
        );
    }

    #[test]
    fn setup_links_accept_named_destinations_and_reject_urls_or_extra_fields() {
        let request = json!({"command":"openExternalSetupPage","target":"openai_tunnels"});
        assert!(matches!(
            ShellCommand::from_request("openExternalSetupPage", request.as_object().unwrap()),
            Ok(Some(ShellCommand::OpenExternalSetupPage(
                SetupLink::OpenaiTunnels
            )))
        ));
        for target in [
            "git_download",
            "ripgrep_releases",
            "windows_optional_features",
        ] {
            let request = json!({"command":"openExternalSetupPage","target":target});
            assert!(matches!(
                ShellCommand::from_request("openExternalSetupPage", request.as_object().unwrap()),
                Ok(Some(ShellCommand::OpenExternalSetupPage(_)))
            ));
        }
        for request in [
            json!({"command":"openExternalSetupPage","target":"https://example.test"}),
            json!({"command":"openExternalSetupPage","target":"openai_tunnels","url":"other"}),
        ] {
            assert!(
                ShellCommand::from_request("openExternalSetupPage", request.as_object().unwrap())
                    .is_err()
            );
        }
    }

    #[test]
    fn work_log_export_accepts_exact_renderer_payload() {
        let valid = json!({"command":"exportWorkLog","rowIds":["audit:call-1"],"locale":"th"});
        assert!(matches!(
            ShellCommand::from_request("exportWorkLog", valid.as_object().unwrap()),
            Ok(Some(ShellCommand::ExportWorkLog(_)))
        ));
        for invalid in [
            json!({"command":"exportWorkLog","rowIds":[],"locale":"th"}),
            json!({"command":"exportWorkLog","rowIds":[42],"locale":"th"}),
            json!({"command":"exportWorkLog","rowIds":["call-1"],"locale":"th","path":"somewhere"}),
        ] {
            assert!(
                ShellCommand::from_request("exportWorkLog", invalid.as_object().unwrap()).is_err()
            );
        }
    }

    #[test]
    fn recovery_requires_the_native_confirmation_boundary() {
        for (command, key) in [
            ("restoreRecoveryItem", "recoveryId"),
            ("restoreCheckpoint", "checkpointId"),
        ] {
            assert!(renderer_may_request(MAIN_WINDOW, command));
            assert!(!renderer_may_request(LOG_WINDOW, command));
            let mut request = Map::from_iter([
                ("command".to_owned(), Value::from(command)),
                ("workspaceId".to_owned(), Value::from("workspace-1")),
                (key.to_owned(), Value::from("item-1")),
            ]);
            assert!(matches!(
                ShellCommand::from_request(command, &request),
                Ok(Some(ShellCommand::RestoreRecovery(_)))
            ));
            request.insert("userConfirmed".to_owned(), Value::Bool(true));
            assert!(ShellCommand::from_request(command, &request).is_err());
        }
    }

    #[test]
    fn one_click_update_accepts_only_a_version_from_the_main_window() {
        assert!(renderer_may_request(MAIN_WINDOW, "installAppUpdate"));
        assert!(!renderer_may_request(LOG_WINDOW, "installAppUpdate"));
        assert!(!renderer_may_request(MAIN_WINDOW, "prepareAppUpdate"));
        assert!(!renderer_may_request(MAIN_WINDOW, "cancelAppUpdate"));
        let valid = json!({"command":"installAppUpdate","version":"6.0.1"});
        assert!(matches!(
            ShellCommand::from_request("installAppUpdate", valid.as_object().unwrap()),
            Ok(Some(ShellCommand::InstallAppUpdate(_)))
        ));
        for invalid in [
            json!({"command":"installAppUpdate"}),
            json!({"command":"installAppUpdate","version":"6.0.1","url":"https://example.invalid/setup.exe"}),
            json!({"command":"installAppUpdate","version":"6.0.1","path":"C:/unverified.exe"}),
        ] {
            assert!(
                ShellCommand::from_request("installAppUpdate", invalid.as_object().unwrap())
                    .is_err()
            );
        }
    }

    #[test]
    fn only_the_main_window_can_request_a_native_backup_confirmation() {
        assert!(renderer_may_request(MAIN_WINDOW, "scheduleRestoreBackup"));
        assert!(!renderer_may_request(LOG_WINDOW, "scheduleRestoreBackup"));
        for internal in ["prepareBackupRestore", "scheduleNativeBackupRestore"] {
            assert!(!renderer_may_request(MAIN_WINDOW, internal));
            assert!(!renderer_may_request(LOG_WINDOW, internal));
        }
        let valid = json!({"command":"scheduleRestoreBackup","backupId":"backup-2026-11-30T00-00-00Z-1234abcd"});
        assert!(matches!(
            ShellCommand::from_request("scheduleRestoreBackup", valid.as_object().unwrap()),
            Ok(Some(ShellCommand::ScheduleRestoreBackup(_)))
        ));
        for invalid in [
            json!({"command":"scheduleRestoreBackup","backupId":"../another-file"}),
            json!({"command":"scheduleRestoreBackup","backupId":"backup-1-1234abcd","userConfirmed":true}),
        ] {
            assert!(
                ShellCommand::from_request("scheduleRestoreBackup", invalid.as_object().unwrap())
                    .is_err()
            );
        }
    }

    #[test]
    fn portable_migration_commands_are_main_window_only_and_validated() {
        for command in [
            "getPortableMigrationStatus",
            "dismissPortableMigrationPrompt",
            "importExistingProfileIntoPortable",
        ] {
            assert!(renderer_may_request(MAIN_WINDOW, command));
            assert!(!renderer_may_request(LOG_WINDOW, command));
        }
        let import_ok = json!({"command":"importExistingProfileIntoPortable","sourcePath":"C:/Users/Test/AppData/Roaming/lnwjud"});
        assert!(matches!(
            ShellCommand::from_request("importExistingProfileIntoPortable", import_ok.as_object().unwrap()),
            Ok(Some(ShellCommand::ImportExistingProfileIntoPortable(_)))
        ));
        for invalid in [
            json!({"command":"importExistingProfileIntoPortable"}),
            json!({"command":"importExistingProfileIntoPortable","sourcePath":""}),
            json!({"command":"importExistingProfileIntoPortable","sourcePath":"C:/a","extra":true}),
            json!({"command":"getPortableMigrationStatus","extra":true}),
        ] {
            let name = invalid["command"].as_str().unwrap();
            assert!(ShellCommand::from_request(name, invalid.as_object().unwrap()).is_err());
        }
    }
}
