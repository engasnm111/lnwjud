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
    save_with_launch_at_startup(store, settings, apply_launch_at_startup)
}

/// Stores the preferences, then applies the Startup registration.
///
/// The registry write is not transactional with the database, so order is the
/// only thing that keeps the two consistent. Writing it inside the loop leaves
/// a host starting at login for a save that a later key rejects; committing
/// first means the stored preference is exactly what the registry reflects.
fn save_with_launch_at_startup(
    store: &Store,
    settings: Map<String, Value>,
    apply_launch_at_startup: impl Fn(bool) -> Result<()>,
) -> Result<SaveSettings> {
    // A stored port that no longer parses is masked as the automatic default by
    // `configured_mcp_port`, so a save that keeps that default compared equal
    // and skipped the key: the unparseable row survived every save. Force the
    // port write whenever the raw value cannot be parsed, unless the
    // environment owns the setting anyway.
    let force_port_repair = std::env::var_os("LNWJUD_MCP_PORT").is_none()
        && store
            .setting("mcp_http_port")?
            .is_some_and(|raw| parse_integer(&raw, 0, u32::from(u16::MAX)).is_none());
    let previous_port = desktop_views::configured_mcp_port(store).unwrap_or_default();
    let mut database = store.connection()?;
    let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let initial = read(&transaction, previous_port)?;
    let mut mcp_port = previous_port;
    let mut pending_launch_at_startup = None;
    let mut tools_changed = false;
    for (key, value) in settings {
        let previous = initial
            .get(&key)
            .ok_or_else(|| RuntimeError::Input(format!("Unrecognized Desktop setting: {key}")))?;
        let forced = key == "mcpHttpPort" && force_port_repair;
        if !forced && previous == &value {
            continue;
        }
        match key.as_str() {
            "engineeringHarnessDiagnostic" => {
                return Err(RuntimeError::Input(
                    "Engineering diagnostics are read-only. Refresh the settings before saving."
                        .to_owned(),
                ));
            }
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
                if fields.get("allowedExecutables").is_none_or(|value| {
                    value.as_array().is_none_or(|items| {
                        items.iter().any(|item| {
                            item.as_str().is_none_or(|value| {
                                value.trim().is_empty()
                                    || value.len() > 1024
                                    || value.chars().any(char::is_control)
                            })
                        })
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
                tools_changed = true;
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
                if roots
                    .iter()
                    .any(|path| path.contains(';') || path.chars().any(char::is_control))
                {
                    return Err(RuntimeError::Input(
                        "Enter each capability root separately".to_owned(),
                    ));
                }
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
                    if parsed.len() != 1
                        || entry.contains(';')
                        || entry.chars().any(char::is_control)
                        || (entry.contains(':')
                            && !(entry.starts_with('[') && entry.ends_with(']')))
                    {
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
            "eccEnabled" => {
                write_setting(
                    &transaction,
                    "ecc_enabled",
                    if checked_boolean(&key, &value)? {
                        "true"
                    } else {
                        "false"
                    },
                )?;
                tools_changed = true;
            }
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
                // Reject an unsupported host while the transaction is still
                // open, so the preference is not committed without its
                // registration.
                launch_at_startup_supported()?;
                pending_launch_at_startup = Some(enabled);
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
                validate_extensions(&value)?;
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
    drop(database);
    if tools_changed {
        store.mcp_catalog.notify_tools_changed();
    }
    if let Some(enabled) = pending_launch_at_startup {
        apply_launch_at_startup(enabled)?;
    }
    Ok(result)
}

fn validate_extensions(value: &Value) -> Result<()> {
    let invalid = || {
        RuntimeError::Input(
            "Invalid extension settings. Check the mode, unique server names, commands and lists."
                .to_owned(),
        )
    };
    let valid_text = |v: &Value| v.as_str().is_some_and(|s| !s.contains('\0'));
    let fields = value.as_object().ok_or_else(invalid)?;
    // The Hub sends compact settings. Only an empty object explicitly resets
    // to defaults. A missing mode on a nonempty object must not enable all.
    if fields.is_empty() {
        return Ok(());
    }
    let lists = [
        "disabledServers",
        "enabledServers",
        "disabledSkillRoots",
        "extraSkillRoots",
    ];
    if !matches!(value["mode"].as_str(), Some("allowlist" | "enable_all"))
        || fields.keys().any(|k| {
            !lists.contains(&k.as_str()) && !matches!(k.as_str(), "mode" | "extraMcpServers")
        })
    {
        return Err(invalid());
    }
    for field in lists {
        let Some(entries) = fields.get(field) else {
            continue;
        };
        if entries.as_array().is_none_or(|list| {
            list.iter()
                .any(|v| !valid_text(v) || v.as_str().is_none_or(|s| s.trim().is_empty()))
        }) {
            return Err(invalid());
        }
    }
    let Some(servers) = fields.get("extraMcpServers") else {
        return Ok(());
    };
    let mut names = HashSet::new();
    for server in servers.as_array().ok_or_else(invalid)? {
        let name = server["name"].as_str().ok_or_else(invalid)?.trim();
        if name.is_empty()
            || !names.insert(name.to_lowercase())
            || server.as_object().is_none_or(|fields| {
                fields.keys().any(|k| {
                    !matches!(
                        k.as_str(),
                        "name" | "command" | "type" | "cwd" | "args" | "env"
                    )
                })
            })
            || !valid_text(&server["name"])
            || !valid_text(&server["command"])
            || ["type", "cwd"]
                .iter()
                .any(|field| server.get(*field).is_some_and(|v| !valid_text(v)))
            || server["command"]
                .as_str()
                .is_none_or(|s| s.trim().is_empty())
            || server.get("args").is_some_and(|a| {
                a.as_array()
                    .is_none_or(|values| !values.iter().all(valid_text))
            })
            || server.get("env").is_some_and(|e| {
                e.as_object().is_none_or(|env| {
                    env.iter()
                        .any(|(k, v)| k.is_empty() || k.contains(['=', '\0']) || !valid_text(v))
                })
            })
        {
            return Err(invalid());
        }
    }
    Ok(())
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

/// Whether this host can register the application to start at login.
#[cfg(windows)]
fn launch_at_startup_supported() -> Result<()> {
    Ok(())
}

#[cfg(not(windows))]
fn launch_at_startup_supported() -> Result<()> {
    Err(RuntimeError::Input(
        "Start with the host is only implemented for the Windows desktop".to_owned(),
    ))
}

/// `HKCU` key that holds the login Startup entries.
#[cfg(windows)]
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
/// The Startup value this runtime owns.
#[cfg(windows)]
const RUN_VALUE: &str = "lnwjud";
/// The value the 5.x Electron build registered through
/// `app.setLoginItemSettings`. It survives the upgrade and keeps booting the
/// old app beside this one.
#[cfg(windows)]
const LEGACY_RUN_VALUE: &str = "electron.app.lnwjud";

/// Whether an existing Startup command belongs to this installation.
///
/// Ownership is decided by the executable the command launches, never by the
/// value name: a profile imported from Setup into Portable still carries
/// `launchAtStartup = true`, and deleting the Setup installation's entry would
/// silently disable its autostart.
#[cfg(windows)]
fn run_entry_is_owned(existing: Option<&str>, install_root: Option<&Path>) -> bool {
    let (Some(command), Some(root)) = (existing, install_root) else {
        return false;
    };
    let Some(image) = extract_run_executable(command) else {
        return false;
    };
    let image = dunce::canonicalize(image).unwrap_or_else(|_| image.to_path_buf());
    crate::windows_processes::contained_image(&image, root)
}

/// What `sync_installed_launch_at_startup` does with the current entry.
#[cfg(windows)]
#[derive(Debug, PartialEq, Eq)]
enum RunEntryAction {
    /// Write the entry: it is missing, stale, or owned by this installation.
    Write,
    /// The entry already launches this installation.
    Keep,
    /// Another installation owns the entry; never overwrite it.
    Foreign,
}

#[cfg(windows)]
fn run_entry_action(
    existing: Option<&str>,
    expected: &str,
    install_root: Option<&Path>,
) -> RunEntryAction {
    match existing {
        // An uninstall deletes the entry while the preference survives, and
        // `save()` skips a value that did not change, so a missing entry has
        // to be recreated here.
        None => RunEntryAction::Write,
        Some(existing) if existing == expected => RunEntryAction::Keep,
        Some(existing) if run_entry_is_owned(Some(existing), install_root) => RunEntryAction::Write,
        Some(_) => RunEntryAction::Foreign,
    }
}

/// Deletes one Startup value, but only when it belongs to this installation.
#[cfg(windows)]
fn remove_owned_run_value(key: &winreg::RegKey, value: &str, install_root: Option<&Path>) {
    let existing = key.get_value::<String, _>(value).ok();
    if run_entry_is_owned(existing.as_deref(), install_root) {
        let _ = key.delete_value(value);
    }
}

#[cfg(windows)]
fn apply_launch_at_startup(enabled: bool) -> Result<()> {
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};

    let current = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN_KEY)?.0;
    let desktop = desktop_executable()?;
    let install_root = installation_root_from_desktop(&desktop);
    if enabled {
        let launcher = portable_executable_for(&desktop, portable_executable_arg().as_deref());
        let command = desktop_startup_command_for(&desktop, launcher.as_deref())?;
        current.set_value(RUN_VALUE, &command)?;
        // The old Electron entry would start beside this one on the same login.
        remove_owned_run_value(&current, LEGACY_RUN_VALUE, install_root.as_deref());
    } else {
        remove_owned_run_value(&current, RUN_VALUE, install_root.as_deref());
        remove_owned_run_value(&current, LEGACY_RUN_VALUE, install_root.as_deref());
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn sync_installed_launch_at_startup(store: &Store) {
    use winreg::{
        RegKey,
        enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE},
    };

    let enabled = store
        .setting("launch_at_startup")
        .ok()
        .flatten()
        .as_deref()
        .and_then(parse_flag)
        .unwrap_or(false);
    if !enabled {
        return;
    }
    let Ok(desktop) = desktop_executable() else {
        return;
    };
    let Some(install_root) = installation_root_from_desktop(&desktop) else {
        return;
    };
    let launcher = resolve_portable_executable(store, &desktop);
    let Ok(expected) = desktop_startup_command_for(&desktop, launcher.as_deref()) else {
        return;
    };
    let Ok(run_key) = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(RUN_KEY, KEY_QUERY_VALUE | KEY_SET_VALUE)
    else {
        return;
    };
    let existing = run_key.get_value::<String, _>(RUN_VALUE).ok();
    if run_entry_action(existing.as_deref(), &expected, Some(install_root.as_path()))
        == RunEntryAction::Write
    {
        let _ = run_key.set_value(RUN_VALUE, &expected);
    }
    remove_owned_run_value(&run_key, LEGACY_RUN_VALUE, Some(install_root.as_path()));
}

#[cfg(not(windows))]
fn apply_launch_at_startup(_enabled: bool) -> Result<()> {
    Err(RuntimeError::Input(
        "Start with the host is only implemented for the Windows desktop".to_owned(),
    ))
}

/// Remove the startup registration this installation owns.
///
/// A factory reset wipes the profile that stored `launchAtStartup`, so a
/// surviving `Run\lnwjud` would start the reset Desktop hidden in the tray with
/// no setting left to explain or turn it off. Ownership is still decided by the
/// executable the command launches, so a foreign entry is left alone.
#[cfg(windows)]
pub(super) fn forget_launch_at_startup() {
    use winreg::{
        RegKey,
        enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE},
    };

    let Ok(desktop) = desktop_executable() else {
        return;
    };
    let Some(install_root) = installation_root_from_desktop(&desktop) else {
        return;
    };
    let Ok(run_key) = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(RUN_KEY, KEY_QUERY_VALUE | KEY_SET_VALUE)
    else {
        return;
    };
    for value in [RUN_VALUE, LEGACY_RUN_VALUE] {
        remove_owned_run_value(&run_key, value, Some(install_root.as_path()));
    }
}

#[cfg(not(windows))]
pub(super) fn forget_launch_at_startup() {}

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
fn desktop_startup_command_for(
    desktop: &Path,
    portable_executable: Option<&Path>,
) -> Result<String> {
    let desktop = dunce::canonicalize(desktop).unwrap_or_else(|_| desktop.to_path_buf());
    let portable_root = installation_root_from_desktop(&desktop)
        .filter(|root| crate::windows_deploy::portable_layout(root).unwrap_or(false));
    // Only a Portable install has a launcher to name; `format_windows_startup_command`
    // drops the argument when there is no portable root to pair it with.
    let portable_executable = portable_root.as_deref().and(portable_executable);
    Ok(format_windows_startup_command(
        &desktop,
        portable_root.as_deref(),
        portable_executable,
    ))
}

/// Persisted Portable launcher of this installation.
///
/// `lnwjud-Portable-<version>.exe` is not part of the installation layout — the
/// user keeps it wherever it should create `lnwjud-portable\` — so its path is
/// only known from the process that launched the Desktop.
#[cfg(windows)]
const PORTABLE_EXECUTABLE_SETTING: &str = "native_portable_executable";

/// Resolve the Portable launcher to embed in the startup command.
///
/// The live `--portable-executable` wins and is remembered, because a login
/// launch starts the Desktop directly: without the remembered path that
/// instance has no Portable update target and is offered the Setup installer
/// instead. Both sources are verified against this installation root, so a
/// stale or foreign path never reaches the Registry.
#[cfg(windows)]
fn resolve_portable_executable(store: &Store, desktop: &Path) -> Option<std::path::PathBuf> {
    if let Some(launcher) = portable_executable_for(desktop, portable_executable_arg().as_deref()) {
        remember_portable_executable(store, &launcher);
        return Some(launcher);
    }
    let persisted = store.setting(PORTABLE_EXECUTABLE_SETTING).ok().flatten()?;
    portable_executable_for(desktop, Some(Path::new(&persisted)))
}

#[cfg(windows)]
fn remember_portable_executable(store: &Store, launcher: &Path) {
    let launcher = launcher.to_string_lossy().into_owned();
    if store
        .setting(PORTABLE_EXECUTABLE_SETTING)
        .ok()
        .flatten()
        .as_deref()
        == Some(launcher.as_str())
    {
        return;
    }
    if let Ok(connection) = store.connection() {
        let _ = write_setting(&connection, PORTABLE_EXECUTABLE_SETTING, &launcher);
    }
}

/// Keep a launcher only when it really belongs to this installation.
#[cfg(windows)]
fn portable_executable_for(desktop: &Path, candidate: Option<&Path>) -> Option<std::path::PathBuf> {
    let candidate = candidate?;
    let root = installation_root_from_desktop(desktop)?;
    crate::app_updates::windows::supports_portable(candidate, &root)
        .then(|| dunce::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf()))
}

/// `--portable-executable` of this process, in either CLI spelling.
#[cfg(windows)]
fn portable_executable_arg() -> Option<std::path::PathBuf> {
    parse_portable_executable(std::env::args_os().skip(1))
}

#[cfg(any(windows, test))]
fn parse_portable_executable(
    args: impl IntoIterator<Item = std::ffi::OsString>,
) -> Option<std::path::PathBuf> {
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy();
        if let Some(inline) = text.strip_prefix("--portable-executable=") {
            return (!inline.is_empty()).then(|| std::path::PathBuf::from(inline));
        }
        if text == "--portable-executable" {
            return args.next().map(std::path::PathBuf::from);
        }
    }
    None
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
fn format_windows_startup_command(
    desktop: &Path,
    portable_root: Option<&Path>,
    portable_executable: Option<&Path>,
) -> String {
    let Some(root) = portable_root else {
        return format!("\"{}\"", desktop.display());
    };
    let mut command = format!(
        "\"{}\" --portable-root \"{}\"",
        desktop.display(),
        root.display()
    );
    // The Desktop declares `--portable-executable` as requiring
    // `--portable-root`, so a launcher on its own is dropped rather than
    // producing a command line that exits during argument parsing at login.
    if let Some(launcher) = portable_executable {
        command.push_str(&format!(
            " --portable-executable \"{}\"",
            launcher.display()
        ));
    }
    command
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

    #[cfg(windows)]
    #[test]
    fn the_startup_entry_is_only_touched_when_this_installation_owns_it() {
        let root = Path::new(r"C:\Program Files\lnwjud-fixture");
        let legacy = r#""C:\Program Files\lnwjud-fixture\lnwjud.exe""#;
        let foreign = r#""C:\Program Files\lnwjud-foreign\lnwjud.exe""#;
        let expected =
            r#""C:\Program Files\lnwjud-fixture\native\releases\rel\desktop\lnwjud.exe""#;

        assert!(run_entry_is_owned(Some(legacy), Some(root)));
        assert!(!run_entry_is_owned(Some(foreign), Some(root)));
        // Without a known installation root nothing can be proven to be ours.
        assert!(!run_entry_is_owned(Some(legacy), None));
        assert!(!run_entry_is_owned(None, Some(root)));

        // An uninstall removes the value while the preference survives, and
        // `save()` skips unchanged values, so a missing entry is recreated.
        assert_eq!(
            run_entry_action(None, expected, Some(root)),
            RunEntryAction::Write
        );
        assert_eq!(
            run_entry_action(Some(expected), expected, Some(root)),
            RunEntryAction::Keep
        );
        // A stale path inside this installation (an older release slot) is ours.
        assert_eq!(
            run_entry_action(Some(legacy), expected, Some(root)),
            RunEntryAction::Write
        );
        // A different installation keeps its own autostart.
        assert_eq!(
            run_entry_action(Some(foreign), expected, Some(root)),
            RunEntryAction::Foreign
        );
        // A command whose executable cannot be read is not evidence of
        // ownership, so it stays untouched instead of being overwritten.
        assert_eq!(
            run_entry_action(Some(""), expected, Some(root)),
            RunEntryAction::Foreign
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_legacy_electron_entry_only_matches_this_install_root() {
        let root = Path::new(r"C:\Program Files\lnwjud-fixture");
        // 5.x registered `electron.app.lnwjud` for the executable that 6.x
        // preserves for rollback, so that exact image is the one to migrate.
        assert!(run_entry_is_owned(
            Some(r#""C:\Program Files\lnwjud-fixture\lnwjud.exe" --hidden"#),
            Some(root)
        ));
        assert!(!run_entry_is_owned(
            Some(r#""C:\Program Files\lnwjud-foreign\lnwjud.exe""#),
            Some(root)
        ));
        assert!(!run_entry_is_owned(
            Some(r#""C:\Program Files\lnwjud-fixture\lnwjud.exe""#),
            Some(Path::new(r"C:\Program Files\lnwjud-fixture\native"))
        ));
    }

    #[test]
    fn extension_hub_accepts_compact_allowlist_and_explicit_reset() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path())?;
        let save_extensions = |value| {
            let mut fields = Map::new();
            fields.insert("extensions".into(), value);
            save(&store, fields)
        };
        save_extensions(json!({
            "mode":"allowlist","enabledServers":["fixture"],"extraMcpServers":[
                {"name":"fixture","command":"node","args":["fixture.js"],"type":"stdio","env":{}},
                {"name":"disabled","command":"node"}
            ]
        }))?;
        let configured = read(&*store.connection()?, 0)?;
        let value = &configured["extensions"];
        assert_eq!(value["mode"], "allowlist");
        assert_eq!(value["enabledServers"], json!(["fixture"]));
        assert_eq!(value["extraMcpServers"][0]["cwd"], "");
        assert_eq!(value["extraMcpServers"][1]["args"], json!([]));
        for invalid in [
            json!({"mode":"allowlist","enabledServrs":["fixture"]}),
            json!({"enabledServers":["fixture"]}),
            json!({"mode":"allowlist","disabledServers":null}),
            json!({"mode":"allowlist","extraMcpServers":[{"name":"test","command":"node","env":null}]}),
            json!({"mode":"allowlist","extraMcpServers":[{"name":"test","command":"node","cwdd":""}]}),
        ] {
            assert!(save_extensions(invalid).is_err());
            assert_eq!(read(&*store.connection()?, 0)?, configured);
        }
        save_extensions(json!({}))?;
        assert_eq!(
            read(&*store.connection()?, 0)?["extensions"],
            extensions(None)
        );
        Ok(())
    }

    #[test]
    fn invalid_preferences_cannot_silently_change_scope_or_drop_extension_entries() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path())?;
        let configured = json!({"mode":"allowlist","enabledServers":["example"],"disabledServers":[],"extraSkillRoots":[],"disabledSkillRoots":[],"extraMcpServers":[]});
        let mut fields = Map::new();
        fields.insert("extensions".into(), configured.clone());
        save(&store, fields)?;
        let initial = read(&*store.connection()?, 0)?;
        assert_eq!(initial["extensions"], configured);
        let mut invalid_permission = initial["customPermission"].clone();
        invalid_permission
            .as_object_mut()
            .unwrap()
            .remove("allowedExecutables");
        invalid_permission["typo"] = json!([]);
        let mut invalid_mode = configured.clone();
        invalid_mode["mode"] = json!("mistyped");
        let mut duplicate = configured.clone();
        let server =
            json!({"name":"example","command":"test","args":[],"type":"stdio","cwd":"","env":{}});
        duplicate["extraMcpServers"] = json!([server, server]);
        for (key, value) in [
            ("customPermission", invalid_permission),
            ("extensions", invalid_mode),
            ("extensions", duplicate),
            ("engineeringHarnessDiagnostic", json!("fabricated")),
            ("capabilityRoots", json!(["one;two"])),
            ("mcpAllowedHostnames", json!(["localhost:80"])),
            ("mcpAllowedHostnames", json!(["host;host"])),
        ] {
            let mut fields = Map::new();
            fields.insert("closeBehavior".into(), json!("quit"));
            fields.insert(key.into(), value);
            assert!(save(&store, fields).is_err(), "{key}");
            assert_eq!(read(&*store.connection()?, 0)?, initial);
        }
        Ok(())
    }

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
            format_windows_startup_command(&installed_exe, None, None),
            format!("\"{}\"", installed_exe.display())
        );

        let portable_root = Path::new("portable-root");
        let portable_exe = portable_root
            .join("native")
            .join("releases")
            .join("6.0.3-aaa-bbb")
            .join("desktop")
            .join("lnwjud.exe");
        let formatted = format_windows_startup_command(&portable_exe, Some(portable_root), None);
        assert_eq!(
            formatted,
            format!(
                "\"{}\" --portable-root \"{}\"",
                portable_exe.display(),
                portable_root.display()
            )
        );
        assert_eq!(
            extract_run_executable(&formatted),
            Some(portable_exe.as_path())
        );
        assert_eq!(extract_run_executable("\"\""), None);
    }

    /// A login launch starts the Desktop directly, so the only way it can keep
    /// updating itself is the launcher path baked into the Run command. Without
    /// it that instance reports itself as a Setup install and hands the user an
    /// installer that cannot replace a portable layout.
    #[test]
    fn a_logon_launch_carries_the_portable_launcher_only_beside_a_portable_root() {
        let portable_root = Path::new("portable-root");
        let desktop = portable_root
            .join("native")
            .join("releases")
            .join("6.0.3-aaa-bbb")
            .join("desktop")
            .join("lnwjud.exe");
        let launcher = Path::new("downloads").join("lnwjud-Portable-6.0.3.exe");
        let formatted =
            format_windows_startup_command(&desktop, Some(portable_root), Some(&launcher));
        assert_eq!(
            formatted,
            format!(
                "\"{}\" --portable-root \"{}\" --portable-executable \"{}\"",
                desktop.display(),
                portable_root.display(),
                launcher.display()
            )
        );
        // The owned-key guard reads the executable out of the stored value, so
        // the extra argument must not move it.
        assert_eq!(extract_run_executable(&formatted), Some(desktop.as_path()));
        // The Desktop declares `--portable-executable` as requiring
        // `--portable-root`; emitting it alone would exit during parsing.
        assert_eq!(
            format_windows_startup_command(&desktop, None, Some(&launcher)),
            format!("\"{}\"", desktop.display())
        );
    }

    #[test]
    fn the_portable_launcher_argument_is_read_in_both_cli_spellings() {
        let path = r"C:\Users\me\lnwjud-Portable-6.0.3.exe";
        assert_eq!(
            parse_portable_executable(
                [
                    "--portable-root",
                    r"R:\lnwjud-portable",
                    "--portable-executable",
                    path
                ]
                .map(std::ffi::OsString::from)
            ),
            Some(std::path::PathBuf::from(path))
        );
        assert_eq!(
            parse_portable_executable(
                [format!("--portable-executable={path}")].map(std::ffi::OsString::from)
            ),
            Some(std::path::PathBuf::from(path))
        );
        assert_eq!(
            parse_portable_executable(["--portable-root"].map(std::ffi::OsString::from)),
            None
        );
        assert_eq!(
            parse_portable_executable(["--portable-executable="].map(std::ffi::OsString::from)),
            None
        );
        assert_eq!(
            parse_portable_executable(["--portable-executable"].map(std::ffi::OsString::from)),
            None
        );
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

pub(crate) fn extensions(value: Option<&str>) -> Value {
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
    // A migrated profile contains a name-keyed object. Desktop saves edits as
    // an array. Decode both without dropping entries on the next settings read.
    let servers: Vec<_> = match fields.get("extraMcpServers") {
        Some(Value::Object(map)) => map
            .iter()
            .filter_map(|(name, config)| extension_server(name, config))
            .collect(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|config| extension_server(config.get("name")?.as_str()?, config))
            .collect(),
        _ => Vec::new(),
    };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rejected_save_never_writes_the_startup_registration() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let store = Store::open(fixture.path())?;
        let applied = std::cell::Cell::new(0u32);
        let rejected = save_with_launch_at_startup(
            &store,
            Map::from_iter([
                ("launchAtStartup".to_owned(), Value::Bool(true)),
                // Below the supported 5..=60 range, so validation rejects the
                // save after the Startup key was already recorded as pending.
                ("mcpPollWaitSeconds".to_owned(), json!(1)),
            ]),
            |_| {
                applied.set(applied.get() + 1);
                Ok(())
            },
        );

        assert!(rejected.is_err());
        assert_eq!(applied.get(), 0);
        assert!(store.setting("launch_at_startup")?.is_none());
        Ok(())
    }

    #[test]
    fn saving_the_default_port_repairs_an_unparseable_stored_value() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let store = Store::open(fixture.path())?;
        {
            let connection = store.connection()?;
            crate::store::write_setting(&connection, "mcp_http_port", "not-a-port")?;
        }
        assert!(desktop_views::configured_mcp_port(&store).is_err());

        // Settings saves send back the port the dialog displayed. The broken row
        // was masked as the automatic 0, so the value compared equal and the key
        // was skipped, leaving the unparseable row in place forever.
        save_with_launch_at_startup(
            &store,
            Map::from_iter([("mcpHttpPort".to_owned(), json!(0))]),
            |_| Ok(()),
        )?;

        assert_eq!(store.setting("mcp_http_port")?.as_deref(), Some("0"));
        assert_eq!(
            store.setting("mcp_http_port_auto_migration_v1")?.as_deref(),
            Some("1")
        );
        assert_eq!(desktop_views::configured_mcp_port(&store)?, 0);
        Ok(())
    }

    #[test]
    fn an_unchanged_port_save_still_skips_the_stored_row() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let store = Store::open(fixture.path())?;
        {
            let connection = store.connection()?;
            crate::store::write_setting(&connection, "mcp_http_port", "7000")?;
        }

        save_with_launch_at_startup(
            &store,
            Map::from_iter([("mcpHttpPort".to_owned(), json!(7_000))]),
            |_| Ok(()),
        )?;

        // Nothing changed, so the repair path must not run and the migration
        // marker must stay unwritten.
        assert_eq!(store.setting("mcp_http_port")?.as_deref(), Some("7000"));
        assert!(store.setting("mcp_http_port_auto_migration_v1")?.is_none());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn a_registry_failure_cannot_roll_back_the_stored_preference() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let store = Store::open(fixture.path())?;
        let attempts = std::cell::Cell::new(0u32);
        let failed = save_with_launch_at_startup(
            &store,
            Map::from_iter([("launchAtStartup".to_owned(), Value::Bool(true))]),
            |_| {
                attempts.set(attempts.get() + 1);
                Err(RuntimeError::Unavailable)
            },
        );

        assert!(failed.is_err());
        assert_eq!(attempts.get(), 1);
        // The transaction committed before the registry was touched, so the
        // preference stays stored and `sync_installed_launch_at_startup`
        // repairs the registration on the next launch.
        assert_eq!(store.setting("launch_at_startup")?.as_deref(), Some("true"));
        Ok(())
    }
}
