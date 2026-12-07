#![allow(clippy::items_after_test_module)]

use std::{
    collections::HashSet,
    path::{Component, Path},
};

use rusqlite::{Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{
    Result, RuntimeError, desktop_views, engineering, optional_tools,
    profile_ipc::{MAX_STDIO_ROOT_BYTES, MAX_STDIO_ROOTS, STDIO_ALLOWED_ROOTS, STDIO_STRICT_ROOTS},
    store::{Store, parse_integer, setting_from, write_setting},
};

pub(super) use crate::store::parse_flag;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DataControls {
    permission_profile: String,
    unrestricted: bool,
    allow_ai_delete: bool,
    destructive_delete_policy: Value,
    stdio_permission_profile: String,
    stdio_strict_roots: bool,
    stdio_allowed_roots: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SaveSettings {
    settings: Value,
    restart_required: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ProfileName {
    Safe,
    Balanced,
    Full,
    Custom,
}

impl ProfileName {
    fn setting(self) -> &'static str {
        match self {
            Self::Safe => "safe",
            Self::Balanced => "balanced",
            Self::Full => "full",
            Self::Custom => "custom",
        }
    }
}

#[derive(Serialize)]
pub(super) struct DesktopProfileSetting {
    profile: ProfileName,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct StdioPolicySetting {
    profile: ProfileName,
    strict_roots: bool,
    allowed_roots: Vec<String>,
    restart_required: bool,
}

pub(super) fn set_desktop_profile(
    store: &Store,
    profile: ProfileName,
) -> Result<DesktopProfileSetting> {
    let mut database = store.connection()?;
    let tx = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
    write_setting(&tx, "permission_profile", profile.setting())?;
    if !matches!(profile, ProfileName::Full) {
        write_setting(&tx, "desktop_full_bypass_all", "false")?;
    }
    tx.commit()?;
    Ok(DesktopProfileSetting { profile })
}

pub(super) fn set_stdio_policy(
    store: &Store,
    profile: ProfileName,
    strict_roots: bool,
    allowed_roots: Vec<String>,
) -> Result<StdioPolicySetting> {
    let allowed_roots = validated_stdio_roots(allowed_roots)?;
    if strict_roots && allowed_roots.is_empty() {
        return Err(RuntimeError::Input(
            "Strict root mode requires at least one allowed root".to_owned(),
        ));
    }
    let mut database = store.connection()?;
    let tx = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
    write_setting(&tx, "stdio_permission_profile", profile.setting())?;
    if !matches!(profile, ProfileName::Full) {
        write_setting(&tx, "stdio_full_bypass_all", "false")?;
    }
    write_setting(
        &tx,
        STDIO_STRICT_ROOTS,
        if strict_roots { "true" } else { "false" },
    )?;
    write_setting(&tx, STDIO_ALLOWED_ROOTS, &allowed_roots.join(";"))?;
    tx.commit()?;
    Ok(StdioPolicySetting {
        profile,
        strict_roots,
        allowed_roots,
        restart_required: false,
    })
}

fn validated_stdio_roots(entries: Vec<String>) -> Result<Vec<String>> {
    if entries.len() > MAX_STDIO_ROOTS {
        return Err(RuntimeError::Limit(
            "Too many STDIO allowed roots".to_owned(),
        ));
    }
    let invalid =
        || RuntimeError::Input("Enter each absolute STDIO folder path separately".to_owned());
    let mut seen = HashSet::new();
    let mut roots = Vec::new();
    for entry in &entries {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let path = Path::new(entry);
        if entry.len() > MAX_STDIO_ROOT_BYTES
            || entry.contains([';', '\r', '\n', '\0'])
            || !path.is_absolute()
            || path.components().any(|part| part == Component::ParentDir)
        {
            return Err(invalid());
        }
        let root = match dunce::canonicalize(path) {
            Ok(path) if path.is_dir() => {
                path.into_os_string().into_string().map_err(|_| invalid())?
            }
            Ok(_) => return Err(invalid()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => entry.to_owned(),
            Err(error) => return Err(error.into()),
        };
        if root.len() > MAX_STDIO_ROOT_BYTES || root.contains([';', '\r', '\n', '\0']) {
            return Err(invalid());
        }
        if seen.insert(root.clone()) {
            roots.push(root);
        }
    }
    Ok(roots)
}

pub(super) fn set_unrestricted(store: &Store, enabled: bool) -> Result<Value> {
    let database = store.connection()?;
    let previous = boolean(&database, "unrestricted_mode", false)?;
    write_setting(
        &database,
        "unrestricted_mode",
        if enabled { "true" } else { "false" },
    )?;
    Ok(json!({ "unrestricted": enabled, "restartRequired": previous != enabled }))
}

const DESTRUCTIVE_POLICY_SETTING: &str = "destructive_auto_approval_policy";
const AI_DELETE_SETTING: &str = "allow_ai_delete";
const DESTRUCTIVE_APPROVAL_KEYS: [&str; 9] = [
    "delete_file",
    "git_rm",
    "git_clean",
    "git_reset_restore",
    "shell_rm_unlink",
    "shell_rmdir",
    "shell_del_erase",
    "wsl_rm_unlink",
    "wsl_rmdir",
];

fn default_destructive_policy() -> Value {
    let approvals = DESTRUCTIVE_APPROVAL_KEYS
        .iter()
        .map(|key| (key.to_string(), Value::Bool(false)))
        .collect::<Map<_, _>>();
    json!({
        "protectCriticalFiles": true,
        "recoverableDelete": true,
        "approvals": approvals,
    })
}

fn stored_destructive_policy(database: &Connection) -> Result<Value> {
    let stored = setting_from(database, DESTRUCTIVE_POLICY_SETTING)?
        .and_then(|value| serde_json::from_str::<Value>(&value).ok())
        .filter(|value| validate_destructive_policy(value).is_ok())
        .unwrap_or_else(default_destructive_policy);
    Ok(stored)
}

fn validate_destructive_policy(value: &Value) -> Result<()> {
    let object = value
        .as_object()
        .ok_or_else(|| RuntimeError::Input("Invalid destructive delete policy".to_owned()))?;
    if object.len() != 3
        || !matches!(object.get("protectCriticalFiles"), Some(Value::Bool(_)))
        || !matches!(object.get("recoverableDelete"), Some(Value::Bool(_)))
    {
        return Err(RuntimeError::Input(
            "Invalid destructive delete policy".to_owned(),
        ));
    }
    let approvals = object
        .get("approvals")
        .and_then(Value::as_object)
        .ok_or_else(|| RuntimeError::Input("Invalid destructive delete policy".to_owned()))?;
    if approvals.len() != DESTRUCTIVE_APPROVAL_KEYS.len()
        || approvals.iter().any(|(key, value)| {
            !DESTRUCTIVE_APPROVAL_KEYS.contains(&key.as_str()) || !value.is_boolean()
        })
    {
        return Err(RuntimeError::Input(
            "Invalid destructive delete policy".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn set_ai_delete_policy(
    store: &Store,
    enabled: Option<bool>,
    policy: Option<Value>,
) -> Result<Value> {
    let mut database = store.connection()?;
    let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut next = match policy {
        Some(policy) => {
            validate_destructive_policy(&policy)?;
            policy
        }
        None => stored_destructive_policy(&transaction)?,
    };
    if let Some(enabled) = enabled {
        next["approvals"]["delete_file"] = Value::Bool(enabled);
    }
    write_setting(&transaction, DESTRUCTIVE_POLICY_SETTING, &next.to_string())?;
    let delete_file = next["approvals"]["delete_file"].as_bool().unwrap_or(false);
    write_setting(&transaction, AI_DELETE_SETTING, &delete_file.to_string())?;
    transaction.commit()?;
    Ok(json!({ "enabled": delete_file, "policy": next }))
}

pub(super) fn snapshot(store: &Store) -> Result<(Value, DataControls)> {
    let mcp_port = desktop_views::configured_mcp_port(store).unwrap_or_default();
    let database = store.connection()?;
    let destructive_delete_policy = stored_destructive_policy(&database)?;
    let allow_ai_delete = destructive_delete_policy["approvals"]["delete_file"] == true;
    Ok((
        read(&database, mcp_port)?,
        DataControls {
            permission_profile: permission_profile(
                setting_from(&database, "permission_profile")?.as_deref(),
                "balanced",
            ),
            unrestricted: boolean(&database, "unrestricted_mode", false)?,
            allow_ai_delete,
            destructive_delete_policy,
            stdio_permission_profile: permission_profile(
                setting_from(&database, "stdio_permission_profile")?
                    .map(|value| value.trim().to_ascii_lowercase())
                    .as_deref(),
                "full",
            ),
            stdio_strict_roots: boolean(&database, STDIO_STRICT_ROOTS, false)?,
            stdio_allowed_roots: path_list(
                setting_from(&database, STDIO_ALLOWED_ROOTS)?.as_deref(),
            ),
        },
    ))
}

fn permission_profile(value: Option<&str>, fallback: &str) -> String {
    value
        .filter(|value| matches!(*value, "safe" | "balanced" | "full" | "custom"))
        .unwrap_or(fallback)
        .to_owned()
}

fn read(database: &Connection, mcp_port: u16) -> Result<Value> {
    let setting = |key| setting_from(database, key);
    let allowed_hostnames = std::env::var("LNWJUD_MCP_ALLOWED_HOSTNAMES")
        .ok()
        .or(setting("mcp_allowed_hostnames")?);
    let mut settings = json!({
        "customPermission": custom_permission(setting("custom_permission_profile")?.as_deref()),
        "desktopFullBypassAll": boolean(database, "desktop_full_bypass_all", false)?,
        "stdioFullBypassAll": boolean(database, "stdio_full_bypass_all", false)?,
        "mcpCallTimeoutMs": integer(database, "mcp_call_timeout_ms", 60_000, 1_000, 3_600_000)?,
        "mcpIdleTimeoutMs": integer(database, "mcp_idle_timeout_ms", 300_000, 30_000, 86_400_000)?,
        "processTimeoutMs": integer(database, "process_timeout_ms", 3_600_000, 1_000, 14_400_000)?,
        "mcpPollWaitSeconds": integer(database, "mcp_poll_wait_seconds", 5, 5, 60)?,
        "shellSynchronousWaitSeconds": integer(database, "shell_synchronous_wait_seconds", 60, 5, 60)?,
        "capabilityRoots": path_list(setting("capability_roots")?.as_deref()),
        "pdfProviderPath": setting("pdf_provider_path")?.as_deref().map(str::trim).unwrap_or_default(),
        "lspCommands": string_record(setting("lsp_commands")?.as_deref()),
        "mcpHttpPort": mcp_port,
        "mcpAllowedHostnames": hostname_list(allowed_hostnames.as_deref()),
        "codexToolsEnabled": optional_tools::enabled_from(database, optional_tools::Provider::Codex)?,
        "eccEnabled": boolean(database, "ecc_enabled", false)?,
        "ponytailMode": ponytail(setting("ponytail_mode")?.as_deref()),
        "updateAutoCheck": boolean(database, "update_auto_check", true)?,
        "updateCheckOnStartup": boolean(database, "update_check_on_startup", true)?,
        "updateIntervalMinutes": integer(database, "update_interval_minutes", 30, 5, 1440)?,
        "updateAutoDownload": boolean(database, "update_auto_download", true)?,
        "closeBehavior": if setting("close_behavior")?.as_deref() == Some("quit") { "quit" } else { "tray" },
        "launchAtStartup": boolean(database, "launch_at_startup", false)?,
        "startMinimized": boolean(database, "start_minimized", false)?,
        "tunnelAutoReconnect": boolean(database, "tunnel_auto_reconnect", false)?,
        "tunnelMaxAutoRestarts": setting("tunnel_max_auto_restarts")?
            .as_deref()
            .map(|value| parse_integer(value, 0, 50).unwrap_or(5))
            .unwrap_or(0),
        "recoveryRetentionDays": integer(database, "recovery_retention_days", 30, 0, 3650)?,
        "extensions": extensions(setting("extensions")?.as_deref()),
    });
    let engineering = engineering::desktop_preferences(database)?;
    settings
        .as_object_mut()
        .ok_or(RuntimeError::Unavailable)?
        .append(
            &mut engineering
                .as_object()
                .cloned()
                .ok_or(RuntimeError::Unavailable)?,
        );
    Ok(settings)
}

pub(super) fn save(store: &Store, settings: Map<String, Value>) -> Result<SaveSettings> {
    let previous_port = desktop_views::configured_mcp_port(store).unwrap_or_default();
    let mut database = store.connection()?;
    let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let initial = read(&transaction, previous_port)?;
    let mut mcp_port = previous_port;
    for (key, value) in settings {
        let previous = initial
            .get(&key)
            .ok_or_else(|| RuntimeError::Input(format!("Unrecognized Desktop setting: {key}")))?;
        if previous == &value || key == "engineeringHarnessDiagnostic" {
            continue;
        }
        match key.as_str() {
            "desktopFullBypassAll" | "stdioFullBypassAll" => {
                let enabled = checked_boolean(&key, &value)?;
                let (name, profile_key) = if key == "desktopFullBypassAll" {
                    ("desktop_full_bypass_all", "permission_profile")
                } else {
                    ("stdio_full_bypass_all", "stdio_permission_profile")
                };
                if enabled && setting_from(&transaction, profile_key)?.as_deref() != Some("full") {
                    write_setting(&transaction, profile_key, "full")?;
                }
                write_setting(&transaction, name, if enabled { "true" } else { "false" })?;
            }
            "customPermission" => {
                let fields = value.as_object().ok_or_else(|| {
                    RuntimeError::Input("Invalid custom permission profile".to_owned())
                })?;
                if fields.len() != 5
                    || ["read", "write", "execute", "dangerous"]
                        .iter()
                        .any(|name| {
                            !matches!(
                                fields.get(*name).and_then(Value::as_str),
                                Some("ALLOW" | "ASK" | "DENY")
                            )
                        })
                {
                    return Err(RuntimeError::Input(
                        "Invalid custom permission decisions".to_owned(),
                    ));
                }
                if fields.get("allowedExecutables").is_some_and(|value| {
                    value.as_array().is_none_or(|items| {
                        items
                            .iter()
                            .any(|item| item.as_str().is_none_or(|value| value.len() > 1024))
                    })
                }) {
                    return Err(RuntimeError::Input(
                        "Invalid executable allowlist".to_owned(),
                    ));
                }
                write_setting(
                    &transaction,
                    "custom_permission_profile",
                    &value.to_string(),
                )?;
            }
            "engineeringHarness" => engineering::save_global_settings(&transaction, &value)?,
            "engineeringHarnessWorkspaceOverrides" => {
                engineering::save_workspace_overrides(&transaction, &value)?;
            }
            "tunnelAutoReconnect" => {
                let reconnect = checked_boolean(&key, &value)?;
                write_setting(
                    &transaction,
                    "tunnel_auto_reconnect",
                    &reconnect.to_string(),
                )?;
            }
            "updateAutoCheck" | "updateCheckOnStartup" => {
                let name = if key == "updateAutoCheck" {
                    "update_auto_check"
                } else {
                    "update_check_on_startup"
                };
                write_setting(
                    &transaction,
                    name,
                    &checked_boolean(&key, &value)?.to_string(),
                )?;
            }
            "updateIntervalMinutes" => {
                let minutes = checked_integer(&key, &value, 5, 1_440)?;
                write_setting(
                    &transaction,
                    "update_interval_minutes",
                    &minutes.to_string(),
                )?;
            }
            "closeBehavior" => {
                let behavior = value
                    .as_str()
                    .filter(|behavior| matches!(*behavior, "tray" | "quit"))
                    .ok_or_else(|| {
                        RuntimeError::Input("Choose tray or quit for the close behavior".to_owned())
                    })?;
                write_setting(&transaction, "close_behavior", behavior)?;
            }
            "codexToolsEnabled" => {
                let enabled = checked_boolean(&key, &value)?;
                optional_tools::set_enabled_from(
                    &transaction,
                    optional_tools::Provider::Codex,
                    enabled,
                )?;
            }
            "mcpHttpPort" => {
                if std::env::var_os("LNWJUD_MCP_PORT").is_some() {
                    return Err(RuntimeError::Conflict(
                        "The environment overrides the MCP HTTP port".to_owned(),
                    ));
                }
                let port = checked_integer(&key, &value, 0, u16::MAX)?;
                mcp_port = if port == 5_000 { 0 } else { port };
                write_setting(&transaction, "mcp_http_port", &mcp_port.to_string())?;
                write_setting(&transaction, "mcp_http_port_auto_migration_v1", "1")?;
            }
            "mcpCallTimeoutMs" => write_setting(
                &transaction,
                "mcp_call_timeout_ms",
                &checked_u64(&key, &value, 1_000, 3_600_000)?.to_string(),
            )?,
            "mcpIdleTimeoutMs" => write_setting(
                &transaction,
                "mcp_idle_timeout_ms",
                &checked_u64(&key, &value, 30_000, 86_400_000)?.to_string(),
            )?,
            "processTimeoutMs" => write_setting(
                &transaction,
                "process_timeout_ms",
                &checked_u64(&key, &value, 1_000, 14_400_000)?.to_string(),
            )?,
            "mcpPollWaitSeconds" => write_setting(
                &transaction,
                "mcp_poll_wait_seconds",
                &checked_integer(&key, &value, 5, 60)?.to_string(),
            )?,
            "shellSynchronousWaitSeconds" => write_setting(
                &transaction,
                "shell_synchronous_wait_seconds",
                &checked_integer(&key, &value, 5, 60)?.to_string(),
            )?,
            "capabilityRoots" => {
                let roots = checked_string_list(&key, &value, 64)?;
                write_setting(&transaction, "capability_roots", &roots.join(";"))?;
            }
            "pdfProviderPath" => {
                let path = checked_string(&key, &value, 4096)?;
                write_setting(&transaction, "pdf_provider_path", path.trim())?;
            }
            "lspCommands" => {
                let commands = checked_string_record(&key, &value, 64)?;
                write_setting(
                    &transaction,
                    "lsp_commands",
                    &Value::Object(commands).to_string(),
                )?;
            }
            "mcpAllowedHostnames" => {
                let entries = checked_string_list(&key, &value, 64)?;
                let mut normalized = Vec::new();
                for entry in entries {
                    let parsed = hostname_list(Some(&entry));
                    if parsed.len() != 1 {
                        return Err(RuntimeError::Input(format!(
                            "The {key} preference contains an invalid hostname"
                        )));
                    }
                    if !normalized.contains(&parsed[0]) {
                        normalized.push(parsed[0].clone());
                    }
                }
                write_setting(&transaction, "mcp_allowed_hostnames", &normalized.join(";"))?;
            }
            "eccEnabled" => write_setting(
                &transaction,
                "ecc_enabled",
                if checked_boolean(&key, &value)? {
                    "true"
                } else {
                    "false"
                },
            )?,
            "ponytailMode" => {
                let mode = value
                    .as_str()
                    .filter(|mode| matches!(*mode, "off" | "lite" | "full" | "ultra"))
                    .ok_or_else(|| RuntimeError::Input("Invalid ponytail mode".to_owned()))?;
                write_setting(&transaction, "ponytail_mode", mode)?;
            }
            "updateAutoDownload" => write_setting(
                &transaction,
                "update_auto_download",
                if checked_boolean(&key, &value)? {
                    "true"
                } else {
                    "false"
                },
            )?,
            "launchAtStartup" => {
                let enabled = checked_boolean(&key, &value)?;
                apply_launch_at_startup(enabled)?;
                write_setting(
                    &transaction,
                    "launch_at_startup",
                    if enabled { "true" } else { "false" },
                )?;
            }
            "startMinimized" => write_setting(
                &transaction,
                "start_minimized",
                if checked_boolean(&key, &value)? {
                    "true"
                } else {
                    "false"
                },
            )?,
            "tunnelMaxAutoRestarts" => write_setting(
                &transaction,
                "tunnel_max_auto_restarts",
                &checked_integer(&key, &value, 0, 50)?.to_string(),
            )?,
            "recoveryRetentionDays" => write_setting(
                &transaction,
                "recovery_retention_days",
                &checked_integer(&key, &value, 0, 3650)?.to_string(),
            )?,
            "extensions" => {
                if !value.is_object() {
                    return Err(RuntimeError::Input(
                        "The extensions preference requires an object".to_owned(),
                    ));
                }
                write_setting(&transaction, "extensions", &value.to_string())?;
            }
            _ => {
                return Err(RuntimeError::Denied(format!(
                    "This desktop runtime cannot apply this setting yet: {key}"
                )));
            }
        }
    }
    let result = SaveSettings {
        settings: read(&transaction, mcp_port)?,
        restart_required: mcp_port != previous_port,
    };
    transaction.commit()?;
    Ok(result)
}

fn checked_boolean(key: &str, value: &Value) -> Result<bool> {
    value.as_bool().ok_or_else(|| {
        RuntimeError::Input(format!("The {key} preference requires a Boolean value"))
    })
}

fn checked_string<'a>(key: &str, value: &'a Value, maximum: usize) -> Result<&'a str> {
    value
        .as_str()
        .filter(|value| value.len() <= maximum)
        .ok_or_else(|| RuntimeError::Input(format!("The {key} preference requires text")))
}

fn checked_string_list(key: &str, value: &Value, maximum: usize) -> Result<Vec<String>> {
    let items = value.as_array().ok_or_else(|| {
        RuntimeError::Input(format!(
            "The {key} preference requires a list of text values"
        ))
    })?;
    if items.len() > maximum {
        return Err(RuntimeError::Limit(format!(
            "The {key} preference has too many entries"
        )));
    }
    items
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::trim)
                .filter(|value| !value.is_empty() && value.len() <= 4096)
                .map(str::to_owned)
                .ok_or_else(|| {
                    RuntimeError::Input(format!(
                        "The {key} preference contains an invalid text entry"
                    ))
                })
        })
        .collect()
}

fn checked_string_record(key: &str, value: &Value, maximum: usize) -> Result<Map<String, Value>> {
    let entries = value.as_object().ok_or_else(|| {
        RuntimeError::Input(format!("The {key} preference requires a text record"))
    })?;
    if entries.len() > maximum {
        return Err(RuntimeError::Limit(format!(
            "The {key} preference has too many entries"
        )));
    }
    entries
        .iter()
        .map(|(name, value)| {
            value
                .as_str()
                .filter(|value| value.len() <= 4096)
                .map(|value| (name.clone(), Value::String(value.to_owned())))
                .ok_or_else(|| {
                    RuntimeError::Input(format!(
                        "The {key} preference contains an invalid text value"
                    ))
                })
        })
        .collect()
}

#[cfg(windows)]
fn apply_launch_at_startup(enabled: bool) -> Result<()> {
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};

    let current = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Run")?
        .0;
    if enabled {
        let desktop = desktop_executable()?;
        let command = desktop_startup_command_for(&desktop)?;
        current.set_value("lnwjud", &command)?;
    } else if current.get_value::<String, _>("lnwjud").is_ok() {
        current.delete_value("lnwjud")?;
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn sync_installed_launch_at_startup(store: &Store) {
    use winreg::{
        RegKey,
        enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE},
    };

    if store.setting("launch_at_startup").ok().flatten().as_deref() != Some("true") {
        return;
    }
    let Ok(desktop) = desktop_executable() else {
        return;
    };
    let Some(install_root) = installation_root_from_desktop(&desktop) else {
        return;
    };
    let Ok(expected) = desktop_startup_command_for(&desktop) else {
        return;
    };
    let Ok(run_key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
        KEY_QUERY_VALUE | KEY_SET_VALUE,
    ) else {
        return;
    };
    let Ok(existing) = run_key.get_value::<String, _>("lnwjud") else {
        return;
    };
    let Some(existing_exe) = extract_run_executable(&existing) else {
        return;
    };
    let existing_exe = dunce::canonicalize(existing_exe).unwrap_or_else(|_| existing_exe.to_path_buf());
    if existing != expected
        && crate::windows_processes::contained_image(&existing_exe, &install_root)
    {
        let _ = run_key.set_value("lnwjud", &expected);
    }
}

#[cfg(not(windows))]
fn apply_launch_at_startup(_enabled: bool) -> Result<()> {
    Err(RuntimeError::Input(
        "Start with the host is only implemented for the Windows desktop".to_owned(),
    ))
}

#[cfg(windows)]
fn desktop_executable() -> Result<std::path::PathBuf> {
    let current = std::env::current_exe()?;
    let directory = current.parent().ok_or_else(|| RuntimeError::Unavailable)?;
    for candidate in [
        directory.join("lnwjud.exe"),
        directory.join("desktop").join("lnwjud.exe"),
    ] {
        if candidate.is_file() {
            return Ok(dunce::canonicalize(&candidate).unwrap_or(candidate));
        }
    }
    Err(RuntimeError::Input(
        "The desktop executable could not be located for Start with the host".to_owned(),
    ))
}

#[cfg(windows)]
fn desktop_startup_command_for(desktop: &Path) -> Result<String> {
    let desktop = dunce::canonicalize(desktop).unwrap_or_else(|_| desktop.to_path_buf());
    let portable_root = installation_root_from_desktop(&desktop)
        .filter(|root| crate::windows_deploy::portable_layout(root).unwrap_or(false));
    Ok(format_windows_startup_command(
        &desktop,
        portable_root.as_deref(),
    ))
}

#[cfg(any(windows, test))]
fn installation_root_from_desktop(desktop: &Path) -> Option<std::path::PathBuf> {
    let dir = desktop.parent()?;
    let slot = dir.parent()?;
    let releases = slot.parent()?;
    let native = releases.parent()?;
    if !dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("desktop"))
        || !releases
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("releases"))
        || !native
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("native"))
    {
        return None;
    }
    native.parent().map(Path::to_path_buf)
}

#[cfg(any(windows, test))]
fn format_windows_startup_command(desktop: &Path, portable_root: Option<&Path>) -> String {
    match portable_root {
        Some(root) => format!(
            "\"{}\" --portable-root \"{}\"",
            desktop.display(),
            root.display()
        ),
        None => format!("\"{}\"", desktop.display()),
    }
}

#[cfg(any(windows, test))]
fn extract_run_executable(command: &str) -> Option<&Path> {
    let trimmed = command.trim_start();
    let executable = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split_once('"')?.0
    } else {
        trimmed.split_whitespace().next()?
    };
    (!executable.is_empty()).then(|| Path::new(executable))
}

#[cfg(test)]
mod policy_tests {
    use std::fs;

    use super::*;
    use crate::profile_ipc::require_stdio_workspace_allowed;

    #[test]
    fn destructive_preferences_round_trip_without_losing_other_flags() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path())?;
        let mut policy = default_destructive_policy();
        policy["approvals"]["git_rm"] = json!(true);
        policy["approvals"]["shell_rmdir"] = json!(true);
        let saved = set_ai_delete_policy(&store, Some(true), Some(policy.clone()))?;
        policy["approvals"]["delete_file"] = json!(true);
        assert_eq!(saved["policy"], policy);
        assert_eq!(saved["enabled"], true);
        drop(store);
        let reopened = Store::open(dir.path())?;
        let (_, controls) = snapshot(&reopened)?;
        assert!(controls.allow_ai_delete);
        assert_eq!(controls.destructive_delete_policy, policy);
        assert!(set_ai_delete_policy(&reopened, None, Some(json!({}))).is_err());
        let (_, after_invalid) = snapshot(&reopened)?;
        assert_eq!(after_invalid.destructive_delete_policy, policy);
        set_ai_delete_policy(&reopened, Some(false), None)?;
        policy["approvals"]["delete_file"] = json!(false);
        let (_, after_toggle) = snapshot(&reopened)?;
        assert!(!after_toggle.allow_ai_delete);
        assert_eq!(after_toggle.destructive_delete_policy, policy);
        assert_eq!(
            reopened.setting(AI_DELETE_SETTING)?.as_deref(),
            Some("false")
        );
        Ok(())
    }

    #[test]
    fn narrowing_profiles_clears_the_migrated_bypass_flags() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path())?;
        let connection = store.connection()?;
        write_setting(&connection, "desktop_full_bypass_all", "true")?;
        write_setting(&connection, "stdio_full_bypass_all", "true")?;
        drop(connection);
        set_desktop_profile(&store, ProfileName::Safe)?;
        set_stdio_policy(&store, ProfileName::Balanced, false, Vec::new())?;
        assert_eq!(
            store.setting("permission_profile")?.as_deref(),
            Some("safe")
        );
        assert_eq!(
            store.setting("stdio_permission_profile")?.as_deref(),
            Some("balanced")
        );
        assert_eq!(
            store.setting("desktop_full_bypass_all")?.as_deref(),
            Some("false")
        );
        assert_eq!(
            store.setting("stdio_full_bypass_all")?.as_deref(),
            Some("false")
        );
        Ok(())
    }

    #[test]
    fn full_bypass_enables_the_full_profile_and_persists() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path())?;
        let mut requested = Map::new();
        requested.insert("desktopFullBypassAll".to_owned(), json!(true));
        save(&store, requested)?;
        assert_eq!(
            store.setting("permission_profile")?.as_deref(),
            Some("full")
        );
        assert_eq!(
            store.setting("desktop_full_bypass_all")?.as_deref(),
            Some("true")
        );
        set_desktop_profile(&store, ProfileName::Safe)?;
        assert_eq!(
            store.setting("desktop_full_bypass_all")?.as_deref(),
            Some("false")
        );
        Ok(())
    }

    #[test]
    fn stdio_root_rules_never_admit_a_broader_project_or_overwrite_on_error() -> Result<()> {
        let setup = tempfile::tempdir()?;
        let registered = setup.path().join("project");
        let inner = registered.join("subfolder");
        let other = setup.path().join("project-copy");
        fs::create_dir_all(&inner)?;
        fs::create_dir_all(&other)?;
        let registered = dunce::canonicalize(registered)?;
        let inner = dunce::canonicalize(inner)?;
        let other = dunce::canonicalize(other)?;
        let store = Store::open(&setup.path().join("data"))?;
        let as_text = |path: &Path| path.as_os_str().to_string_lossy().into_owned();

        set_stdio_policy(&store, ProfileName::Balanced, true, vec![as_text(&inner)])?;
        assert!(require_stdio_workspace_allowed(&store, &registered).is_err());
        require_stdio_workspace_allowed(&store, &inner)?;
        assert!(set_stdio_policy(&store, ProfileName::Full, true, vec![]).is_err());
        assert!(
            set_stdio_policy(&store, ProfileName::Full, true, vec!["relative".into()]).is_err()
        );
        assert_eq!(
            store.setting("stdio_permission_profile")?.as_deref(),
            Some("balanced")
        );
        assert!(require_stdio_workspace_allowed(&store, &registered).is_err());
        set_stdio_policy(&store, ProfileName::Safe, true, vec![as_text(&registered)])?;
        require_stdio_workspace_allowed(&store, &registered)?;
        assert!(require_stdio_workspace_allowed(&store, &other).is_err());
        set_stdio_policy(&store, ProfileName::Safe, false, vec![])?;
        require_stdio_workspace_allowed(&store, &other)?;
        Ok(())
    }

    #[test]
    fn windows_startup_command_formats_installed_and_portable_modes() {
        let installed_root = Path::new("installed-root");
        let installed_exe = installed_root
            .join("native")
            .join("releases")
            .join("6.0.3-aaa-bbb")
            .join("desktop")
            .join("lnwjud.exe");
        assert_eq!(
            installation_root_from_desktop(&installed_exe).as_deref(),
            Some(installed_root)
        );
        assert_eq!(
            format_windows_startup_command(&installed_exe, None),
            format!("\"{}\"", installed_exe.display())
        );

        let portable_root = Path::new("portable-root");
        let portable_exe = portable_root
            .join("native")
            .join("releases")
            .join("6.0.3-aaa-bbb")
            .join("desktop")
            .join("lnwjud.exe");
        let formatted = format_windows_startup_command(&portable_exe, Some(portable_root));
        assert_eq!(
            formatted,
            format!(
                "\"{}\" --portable-root \"{}\"",
                portable_exe.display(),
                portable_root.display()
            )
        );
        assert_eq!(extract_run_executable(&formatted), Some(portable_exe.as_path()));
        assert_eq!(extract_run_executable("\"\""), None);
    }
}

fn checked_integer(key: &str, value: &Value, minimum: u16, maximum: u16) -> Result<u16> {
    value
        .as_u64()
        .and_then(|number| u16::try_from(number).ok())
        .filter(|number| (minimum..=maximum).contains(number))
        .ok_or_else(|| {
            RuntimeError::Input(format!(
                "{key} must be an integer between {minimum} and {maximum}"
            ))
        })
}

fn checked_u64(key: &str, value: &Value, minimum: u64, maximum: u64) -> Result<u64> {
    value
        .as_u64()
        .filter(|number| (minimum..=maximum).contains(number))
        .ok_or_else(|| {
            RuntimeError::Input(format!(
                "{key} must be an integer between {minimum} and {maximum}"
            ))
        })
}

fn boolean(database: &Connection, key: &str, default: bool) -> Result<bool> {
    Ok(setting_from(database, key)?
        .as_deref()
        .and_then(parse_flag)
        .unwrap_or(default))
}

fn integer(
    database: &Connection,
    key: &str,
    default: u32,
    minimum: u32,
    maximum: u32,
) -> Result<u32> {
    Ok(setting_from(database, key)?
        .as_deref()
        .and_then(|value| parse_integer(value, minimum, maximum))
        .unwrap_or(default))
}

fn path_list(value: Option<&str>) -> Vec<String> {
    let mut seen = HashSet::new();
    value
        .unwrap_or_default()
        .split([';', '\r', '\n'])
        .map(str::trim)
        .filter(|path| !path.is_empty() && seen.insert(path.to_lowercase()))
        .map(str::to_owned)
        .collect()
}

fn hostname_list(value: Option<&str>) -> Vec<String> {
    let mut seen = HashSet::new();
    path_list(value)
        .into_iter()
        .filter(|entry| !entry.contains(['*', '/', '?', '#', '@', '\\']))
        .filter_map(|entry| reqwest::Url::parse(&format!("http://{entry}")).ok())
        .filter(|url| url.port().is_none())
        .filter_map(|url| url.host_str().map(str::to_ascii_lowercase))
        .filter(|hostname| seen.insert(hostname.clone()))
        .collect()
}

fn object_setting(value: Option<&str>) -> Map<String, Value> {
    value
        .and_then(|value| serde_json::from_str::<Map<String, Value>>(value).ok())
        .unwrap_or_default()
}

fn string_record(value: Option<&str>) -> Map<String, Value> {
    object_setting(value)
        .into_iter()
        .filter_map(|(key, value)| {
            let key = key.trim().to_lowercase();
            let value = value.as_str()?.trim();
            (!key.is_empty() && !value.is_empty()).then(|| (key, value.into()))
        })
        .collect()
}

fn custom_permission(value: Option<&str>) -> Value {
    let fields = object_setting(value);
    let mut seen = HashSet::new();
    let allowed = string_array(fields.get("allowedExecutables"))
        .map(str::trim)
        .filter(|value| !value.is_empty() && seen.insert(*value))
        .collect::<Vec<_>>();
    let decision = |key, default| {
        fields
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| matches!(*value, "ALLOW" | "ASK" | "DENY"))
            .unwrap_or(default)
    };
    json!({
        "read": decision("read", "ALLOW"),
        "write": decision("write", "ASK"),
        "execute": decision("execute", "ASK"),
        "dangerous": decision("dangerous", "DENY"),
        "allowedExecutables": allowed,
    })
}

fn ponytail(value: Option<&str>) -> &'static str {
    match value {
        Some("lite") => "lite",
        Some("full") => "full",
        Some("ultra") => "ultra",
        _ => "off",
    }
}

fn extensions(value: Option<&str>) -> Value {
    let fields = object_setting(value);
    let mode = if fields.get("mode").and_then(Value::as_str) == Some("allowlist") {
        "allowlist"
    } else {
        "enable_all"
    };
    let list = |key| {
        string_array(fields.get(key))
            .filter(|entry| !entry.trim().is_empty())
            .collect::<Vec<_>>()
    };
    let servers = fields
        .get("extraMcpServers")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(name, config)| extension_server(name, config))
        .collect::<Vec<_>>();
    json!({
        "mode": mode,
        "disabledServers": list("disabledServers"),
        "enabledServers": list("enabledServers"),
        "disabledSkillRoots": list("disabledSkillRoots"),
        "extraSkillRoots": list("extraSkillRoots"),
        "extraMcpServers": servers,
    })
}

fn extension_server(name: &str, config: &Value) -> Option<Value> {
    let text = |key| config.get(key).and_then(Value::as_str).unwrap_or_default();
    let command = text("command");
    if command.trim().is_empty() {
        return None;
    }
    let mut args = string_array(config.get("args")).collect::<Vec<_>>();
    repair_serena_arguments(name, command, &mut args);
    let env: Map<String, Value> = config
        .get("env")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(_, value)| value.is_string())
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    Some(json!({
        "name": name,
        "command": command,
        "args": args,
        "cwd": text("cwd"),
        "type": text("type"),
        "env": env,
    }))
}

fn repair_serena_arguments(name: &str, command: &str, args: &mut Vec<&str>) {
    let executable = command
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default();
    if !name.trim().eq_ignore_ascii_case("serena")
        || !["serena", "serena.exe"]
            .iter()
            .any(|candidate| executable.eq_ignore_ascii_case(candidate))
        || !args.contains(&"start-mcp-server")
    {
        return;
    }
    for index in (0..args.len()).rev() {
        if matches!(
            args[index],
            "--enable-web-dashboard"
                | "--enable-gui-log-window"
                | "--open-web-dashboard"
                | "--trace-lsp-communication"
        ) && args
            .get(index + 1)
            .is_none_or(|next| next.starts_with("--"))
        {
            args.insert(index + 1, "false");
        }
    }
}

fn string_array(value: Option<&Value>) -> impl Iterator<Item = &str> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}
