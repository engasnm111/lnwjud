use std::{
    io::{self, Write},
    path::Path,
};

use rfd::{AsyncFileDialog, AsyncMessageDialog, MessageButtons, MessageDialogResult, MessageLevel};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tauri::{
    App, AppHandle, Manager, WebviewWindow, async_runtime,
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent},
};
use tempfile::NamedTempFile;

use crate::{
    MAIN_WINDOW,
    bridge::{IpcError, IpcResult, RuntimeSession},
};

const TRAY_OPEN: &str = "tray-open";
const TRAY_LOGS: &str = "tray-logs";
const TRAY_QUIT: &str = "tray-quit";

pub struct SystemTray {
    icon: TrayIcon,
    open: MenuItem<tauri::Wry>,
    quit: MenuItem<tauri::Wry>,
}

impl SystemTray {
    pub fn install(app: &App) -> tauri::Result<Self> {
        let open = MenuItem::with_id(app, TRAY_OPEN, "เปิดหน้า", true, None::<&str>)?;
        let logs = MenuItem::with_id(app, TRAY_LOGS, "Live Logs", true, None::<&str>)?;
        let quit = MenuItem::with_id(app, TRAY_QUIT, "ปิดโปรแกรม", true, None::<&str>)?;
        let menu = Menu::with_items(app, &[&open, &logs, &quit])?;
        let image = app
            .default_window_icon()
            .ok_or_else(|| tauri::Error::AssetNotFound("Desktop application icon".to_owned()))?;
        let icon = TrayIconBuilder::with_id("lnwjud")
            .icon(image.clone())
            .menu(&menu)
            .tooltip("lnwjud — ทำงานเบื้องหลัง")
            .show_menu_on_left_click(false)
            .on_menu_event(|app, event| match event.id().as_ref() {
                TRAY_OPEN => request_show(app),
                TRAY_LOGS => {
                    // Opening Live Logs during the preview would read a runtime
                    // that has deliberately not started its services yet.
                    if staged_preview_pending(app) {
                        return;
                    }
                    let app = app.clone();
                    async_runtime::spawn(async move {
                        if let Err(error) = crate::open_log_viewer(&app).await {
                            eprintln!("lnwjud Live Logs: {error}");
                        }
                    });
                }
                TRAY_QUIT => {
                    // The update worker is waiting for this process to promote
                    // the copied profile; quitting now fails the update and
                    // rolls the installation back.
                    if staged_preview_pending(app) {
                        return;
                    }
                    crate::quit(app, 0)
                }
                _ => {}
            })
            .on_tray_icon_event(|tray, event| {
                if matches!(
                    event,
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    }
                ) {
                    request_show(tray.app_handle());
                }
            })
            .build(app)?;
        Ok(Self { icon, open, quit })
    }

    pub fn set_english(&self, english: bool) {
        let (open, quit, tooltip) = if english {
            ("Open lnwjud", "Quit", "lnwjud — running in background")
        } else {
            ("เปิดหน้า", "ปิดโปรแกรม", "lnwjud — ทำงานเบื้องหลัง")
        };
        let _ = self.open.set_text(open);
        let _ = self.quit.set_text(quit);
        let _ = self.icon.set_tooltip(Some(tooltip));
    }
}

/// Whether a staged app update is previewing a copied profile that has not been
/// promoted yet.
fn staged_preview_pending(app: &AppHandle) -> bool {
    app.try_state::<crate::Desktop>()
        .is_some_and(|desktop| desktop.staged_preview_pending())
}

/// Show the main window for a tray click or a second launch.
///
/// A staged update builds its window hidden and only reveals it after the copied
/// profile is promoted; exposing it earlier would render panels whose services
/// are intentionally not running yet. The click is not lost:
/// `show_after_update` records it, and the renderer's activation loop reveals
/// the window as soon as promotion completes.
fn request_show(app: &AppHandle) {
    #[cfg(any(windows, target_os = "linux"))]
    if let Some(desktop) = app.try_state::<crate::Desktop>()
        && !crate::request_window_show(&desktop.show_after_update, || {
            desktop.staged_preview_pending()
        })
    {
        return;
    }
    show_main_window(app);
}

pub(crate) fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        #[cfg(target_os = "linux")]
        {
            // GTK only honours focus once the compositor has processed the map
            // request, so the call above is dropped for a window that was
            // hidden. Queue another one behind the current loop iteration.
            let focus = window.clone();
            let _ = window.run_on_main_thread(move || {
                let _ = focus.set_focus();
            });
        }
    }
}

pub enum FilePicker {
    TunnelClient,
    WorkflowData,
}

impl FilePicker {
    pub async fn choose(self, parent: &WebviewWindow) -> IpcResult<Value> {
        let picker = AsyncFileDialog::new().set_parent(parent);
        let (dialog, field) = match self {
            Self::TunnelClient => {
                let dialog = if cfg!(windows) {
                    picker
                        .set_title("Select tunnel-client.exe")
                        .add_filter("OpenAI Secure MCP Tunnel client", &["exe"])
                } else {
                    picker.set_title("Select tunnel-client")
                };
                (dialog, "clientPath")
            }
            Self::WorkflowData => (
                picker
                    .set_title("Select Excel / CSV data file")
                    .add_filter("Excel and CSV", &["xlsx", "csv"])
                    .add_filter("JSON mappings", &["json"])
                    .add_filter("All files", &["*"]),
                "filePath",
            ),
        };
        let choice = dialog.pick_file().await;
        let path = choice
            .as_ref()
            .map(|choice| {
                choice.path().to_str().ok_or_else(|| {
                    IpcError::new("INVALID_INPUT", "The selected path is not valid Unicode")
                })
            })
            .transpose()?;
        Ok(json!({(field): path}))
    }
}

pub async fn export_work_log(
    parent: &WebviewWindow,
    runtime: &RuntimeSession,
    request: Value,
) -> IpcResult<Value> {
    let row_ids = request["rowIds"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if row_ids.is_empty() || row_ids.len() > 5000 {
        return Err(IpcError::new(
            "INVALID_INPUT",
            "Invalid IPC payload: rowIds",
        ));
    }
    let locale = request["locale"].as_str().unwrap_or("en");
    let document = runtime
        .request(Map::from_iter([
            ("command".to_owned(), Value::from("exportWorkLog")),
            ("rowIds".to_owned(), json!(row_ids)),
            ("locale".to_owned(), Value::from(locale)),
        ]))
        .await?;
    let Some(contents) = document.as_str() else {
        return Err(IpcError::new(
            "INTERNAL_ERROR",
            "Could not render the work log",
        ));
    };
    let choice = AsyncFileDialog::new()
        .set_parent(parent)
        .set_title("Export lnwjud work log")
        .set_file_name("lnwjud-work-log.log")
        .add_filter("Log file", &["log"])
        .add_filter("Text file", &["txt"])
        .save_file()
        .await;
    let Some(choice) = choice else {
        return Ok(json!({ "exported": false }));
    };
    let path = choice.path().to_path_buf();
    let contents = contents.to_owned();
    async_runtime::spawn_blocking(move || save_text_file(&path, &contents))
        .await
        .map_err(|_| IpcError::new("INTERNAL_ERROR", "Could not save the work log"))?
        .map_err(|error| IpcError::new("IO_ERROR", error.to_string()))?;
    Ok(json!({ "exported": true }))
}

pub async fn capture_incident(
    parent: &WebviewWindow,
    runtime: &RuntimeSession,
) -> IpcResult<Value> {
    let document = runtime
        .request(Map::from_iter([(
            "command".to_owned(),
            Value::from("captureIncident"),
        )]))
        .await?;
    let classification = document["classification"]
        .as_str()
        .unwrap_or("user_reported")
        .to_owned();
    let captured_at = document["capturedAt"].as_str().map(str::to_owned);
    let mut text = serde_json::to_string_pretty(&document)
        .map_err(|_| IpcError::new("INTERNAL_ERROR", "Could not render the incident report"))?;
    text.push('\n');
    let choice = AsyncFileDialog::new()
        .set_parent(parent)
        .set_title("Export lnwjud incident report")
        .set_file_name("lnwjud-incident.json")
        .add_filter("JSON", &["json"])
        .save_file()
        .await;
    let Some(choice) = choice else {
        return Ok(json!({
            "exported": false,
            "cancelled": true,
            "classification": classification,
            "capturedAt": null,
        }));
    };
    let path = choice.path().to_path_buf();
    async_runtime::spawn_blocking(move || save_text_file(&path, &text))
        .await
        .map_err(|_| IpcError::new("INTERNAL_ERROR", "Could not save the incident report"))?
        .map_err(|error| IpcError::new("IO_ERROR", error.to_string()))?;
    Ok(json!({
        "exported": true,
        "cancelled": false,
        "classification": classification,
        "capturedAt": captured_at,
    }))
}

fn save_text_file(path: &Path, contents: &str) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Choose a local file",
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Choose a file name"))?;
    let mut file = NamedTempFile::new_in(parent)?;
    file.write_all(contents.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

pub async fn factory_reset(parent: &WebviewWindow, runtime: &RuntimeSession) -> IpcResult<Value> {
    let (title, message, detail, confirm) = if runtime.english() {
        (
            "Reset lnwjud",
            "Erase all lnwjud data on this device and start again like a fresh installation?",
            "This deletes the database, settings, registered projects, saved keys and secrets, Tunnel profile, backups, logs, cache, recovery data, and first-run state. Your actual project folders are not deleted. lnwjud closes and the next launch starts fresh.",
            "Erase everything and start over",
        )
    } else {
        (
            "รีเซ็ต lnwjud เป็นค่าเริ่มต้น",
            "ล้างข้อมูล lnwjud ทั้งหมดบนเครื่องนี้และเริ่มใหม่เหมือนติดตั้งครั้งแรก?",
            "การรีเซ็ตจะลบฐานข้อมูล การตั้งค่า โปรเจกต์ที่ลงทะเบียน คีย์และ secret, Tunnel profile, backups, logs, cache, ข้อมูลกู้คืน และ First-run state ทั้งหมด ไม่ลบโฟลเดอร์โปรเจกต์จริงของคุณ เมื่อเสร็จ lnwjud จะปิดลง และเปิดครั้งถัดไปจะเริ่มใหม่",
            "ล้างทั้งหมดและเริ่มใหม่",
        )
    };
    if AsyncMessageDialog::new()
        .set_parent(parent)
        .set_title(title)
        .set_description(format!("{message}\n\n{detail}\n\n[{confirm}]"))
        .set_level(MessageLevel::Warning)
        .set_buttons(MessageButtons::YesNo)
        .show()
        .await
        != MessageDialogResult::Yes
    {
        return Ok(json!({ "accepted": false }));
    }
    runtime
        .request(Map::from_iter([
            ("command".to_owned(), Value::from("factoryReset")),
            ("userConfirmed".to_owned(), Value::Bool(true)),
        ]))
        .await
}

pub async fn confirm_recovery_restore(
    parent: &WebviewWindow,
    runtime: &RuntimeSession,
    mut request: Map<String, Value>,
) -> IpcResult<Value> {
    let invalid = || IpcError::new("INVALID_INPUT", "Invalid recovery restore request");
    let workspace = request
        .get("workspaceId")
        .and_then(Value::as_str)
        .ok_or_else(invalid)?;
    let checkpoint = request.get("command").and_then(Value::as_str) == Some("restoreCheckpoint");
    let id = request
        .get(if checkpoint {
            "checkpointId"
        } else {
            "recoveryId"
        })
        .and_then(Value::as_str)
        .ok_or_else(invalid)?;
    let summary = runtime
        .request(Map::from_iter([
            ("command".to_owned(), Value::from("getRecoverySummary")),
            ("workspaceId".to_owned(), Value::from(workspace)),
        ]))
        .await?;
    let item = summary[if checkpoint {
        "checkpoints"
    } else {
        "trashItems"
    }]
    .as_array()
    .and_then(|items| {
        items.iter().find(|item| {
            item[if checkpoint { "id" } else { "recoveryId" }].as_str() == Some(id)
                && item["workspaceId"].as_str() == Some(workspace)
        })
    })
    .ok_or_else(|| IpcError::new("NOT_FOUND", "Recovery item is no longer available"))?;
    let paths = if checkpoint {
        item["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|file| file["path"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        item["relativePath"].as_str().unwrap_or_default().to_owned()
    };
    if paths.is_empty() {
        return Err(invalid());
    }
    let (title, description) = if runtime.english() {
        (
            "Confirm file recovery",
            format!(
                "Restore the selected recovery item in workspace {workspace}? Existing file content may be replaced.\n\n{paths}"
            ),
        )
    } else {
        (
            "ยืนยันการกู้คืนไฟล์",
            format!("กู้คืนรายการที่เลือกในโปรเจกต์ {workspace} หรือไม่? เนื้อหาไฟล์ปัจจุบันอาจถูกแทนที่\n\n{paths}"),
        )
    };
    if AsyncMessageDialog::new()
        .set_parent(parent)
        .set_title(title)
        .set_description(description)
        .set_level(MessageLevel::Warning)
        .set_buttons(MessageButtons::YesNo)
        .show()
        .await
        != MessageDialogResult::Yes
    {
        return Err(IpcError::new(
            "CANCELLED",
            if runtime.english() {
                "Recovery cancelled"
            } else {
                "ยกเลิกการกู้คืน"
            },
        ));
    }
    request.insert("userConfirmed".to_owned(), Value::Bool(true));
    runtime.request(request).await
}

pub async fn schedule_backup_restore(
    parent: &WebviewWindow,
    runtime: &RuntimeSession,
    backup_id: String,
) -> IpcResult<Value> {
    let inspected = runtime
        .request(Map::from_iter([
            ("command".to_owned(), Value::from("prepareBackupRestore")),
            ("backupId".to_owned(), Value::from(backup_id.clone())),
        ]))
        .await?;
    let sha256 = inspected["sha256"]
        .as_str()
        .filter(|value| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let sha256 = sha256
        .filter(|_| inspected["backupId"].as_str() == Some(backup_id.as_str()))
        .ok_or_else(|| IpcError::new("INTERNAL_ERROR", "Could not verify the selected backup"))?;
    let (title, description) = if runtime.english() {
        (
            "Restore lnwjud database?",
            format!(
                "Restarting lnwjud will restore {backup_id} and replace the current database. lnwjud will save an emergency backup first."
            ),
        )
    } else {
        (
            "กู้คืนฐานข้อมูล lnwjud หรือไม่",
            format!(
                "เมื่อเริ่ม lnwjud ใหม่ ระบบจะใช้ {backup_id} แทนฐานข้อมูลปัจจุบัน และจะสร้างสำเนาสำรองฉุกเฉินก่อนกู้คืน"
            ),
        )
    };
    if AsyncMessageDialog::new()
        .set_parent(parent)
        .set_title(title)
        .set_description(description)
        .set_level(MessageLevel::Warning)
        .set_buttons(MessageButtons::YesNo)
        .show()
        .await
        != MessageDialogResult::Yes
    {
        return Ok(json!({ "scheduled": false, "restartRequired": false }));
    }
    runtime
        .request(Map::from_iter([
            (
                "command".to_owned(),
                Value::from("scheduleNativeBackupRestore"),
            ),
            ("backupId".to_owned(), Value::from(backup_id)),
            ("expectedSha256".to_owned(), Value::from(sha256)),
            ("userConfirmed".to_owned(), Value::Bool(true)),
        ]))
        .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExportRequest {
    #[serde(rename = "command")]
    _command: String,
    source: String,
    workspace_id: Option<String>,
    session_id: Option<String>,
    #[serde(rename = "locale")]
    _locale: Option<String>,
    file_path: String,
    query: Option<String>,
    lines: Vec<LogReference>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LogReference {
    line_id: u64,
    correlation_ref: Option<String>,
}

pub async fn export_logs(
    parent: &WebviewWindow,
    runtime: &RuntimeSession,
    request: Map<String, Value>,
) -> IpcResult<Value> {
    let invalid = || IpcError::new("INVALID_INPUT", "Invalid log export request");
    let request: ExportRequest =
        serde_json::from_value(Value::Object(request)).map_err(|_| invalid())?;
    if !matches!(request.source.as_str(), "mcp" | "tunnel" | "process")
        || request.file_path.len() > 4096
        || request
            .query
            .as_ref()
            .is_some_and(|query| query.len() > 1024)
        || request.lines.is_empty()
        || request.lines.len() > 1000
        || request.lines.iter().any(|line| {
            line.correlation_ref
                .as_ref()
                .is_some_and(|value| value.len() > 512)
        })
    {
        return Err(invalid());
    }
    let source = request.source;
    let payload = json!({
        "command": "renderLogExport",
        "source": source,
        "workspaceId": request.workspace_id,
        "sessionId": request.session_id,
        "lineIds": request.lines.into_iter().map(|line| line.line_id).collect::<Vec<_>>(),
    });
    let Value::Object(payload) = payload else {
        return Err(invalid());
    };
    let value = runtime.request(payload).await?;
    let Value::String(contents) = value else {
        return Err(IpcError::new(
            "INTERNAL_ERROR",
            "Could not read the selected log lines",
        ));
    };
    let choice = AsyncFileDialog::new()
        .set_parent(parent)
        .set_title("Export lnwjud logs")
        .set_file_name(format!("lnwjud-{source}-logs.log"))
        .add_filter("Log file", &["log"])
        .add_filter("Text file", &["txt"])
        .save_file()
        .await;
    let Some(choice) = choice else {
        return Ok(json!({ "exported": false }));
    };
    let path = choice.path().to_path_buf();
    let write_error = |error: io::Error| IpcError::new("IO_ERROR", error.to_string());
    async_runtime::spawn_blocking(move || save_log_file(&path, &contents))
        .await
        .map_err(|_| IpcError::new("INTERNAL_ERROR", "Could not save the log file"))?
        .map_err(write_error)?;
    Ok(json!({ "exported": true }))
}

fn save_log_file(path: &Path, contents: &str) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Choose a local log file",
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Choose a log file name"))?;
    let mut file = NamedTempFile::new_in(parent)?;
    file.write_all(contents.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}
