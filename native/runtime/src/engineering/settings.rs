use std::collections::BTreeMap;

use rusqlite::Connection;
use serde_json::{Map, Value, json};

use super::{
    GLOBAL_SETTINGS, GlobalSettings, WORKSPACE_SETTINGS, WorkspaceMode, WorkspaceOverride,
};
use crate::{
    Result, RuntimeError,
    store::{setting_from, write_setting},
};

const GLOBAL_LIMIT: usize = 16 * 1024;
const WORKSPACE_LIMIT: usize = 64 * 1024;

pub(crate) fn desktop_preferences(database: &Connection) -> Result<Value> {
    let global = setting_from(database, GLOBAL_SETTINGS)?;
    let (global, diagnostic) = parse_global_settings(global.as_deref());
    let workspaces = setting_from(database, WORKSPACE_SETTINGS)?;
    Ok(json!({
        "engineeringHarness": global,
        "engineeringHarnessDiagnostic": diagnostic,
        "engineeringHarnessWorkspaceOverrides": parse_workspace_overrides(workspaces.as_deref()),
    }))
}

pub(crate) fn save_global_settings(database: &Connection, value: &Value) -> Result<()> {
    let serialized = value.to_string();
    let (_, diagnostic) = parse_global_settings(Some(&serialized));
    if diagnostic.is_some() {
        return Err(RuntimeError::Input(
            "Invalid Engineering Harness settings".to_owned(),
        ));
    }
    write_setting(database, GLOBAL_SETTINGS, &serialized)
}

pub(crate) fn save_workspace_overrides(database: &Connection, value: &Value) -> Result<()> {
    let serialized = value.to_string();
    if serialized.len() > WORKSPACE_LIMIT || decode_workspace_overrides(value).is_none() {
        return Err(RuntimeError::Input(
            "Invalid Engineering Harness workspace overrides".to_owned(),
        ));
    }
    write_setting(database, WORKSPACE_SETTINGS, &serialized)
}

pub(super) fn parse_global_settings(
    stored: Option<&str>,
) -> (GlobalSettings, Option<&'static str>) {
    let Some(stored) = stored.filter(|text| !text.trim().is_empty()) else {
        return (GlobalSettings::default(), None);
    };
    match decode_global_settings(stored) {
        Ok(settings) => (settings, None),
        Err(diagnostic) => (GlobalSettings::default(), Some(diagnostic)),
    }
}

fn decode_global_settings(stored: &str) -> std::result::Result<GlobalSettings, &'static str> {
    if stored.len() > GLOBAL_LIMIT {
        return Err("invalid_shape");
    }
    let value: Value = serde_json::from_str(stored).map_err(|_| "invalid_json")?;
    let fields = value.as_object().ok_or("invalid_shape")?;
    if fields.get("schemaVersion").and_then(Value::as_u64) != Some(1) {
        return Err("unsupported_schema_version");
    }
    if !has_only_keys(
        fields,
        &[
            "schemaVersion",
            "enabled",
            "profile",
            "applyTo",
            "autoProjectAssessment",
            "custom",
            "hostedCi",
            "allowNoGit",
            "workerTarget",
        ],
    ) || !fields.get("custom").is_none_or(valid_custom)
        || !fields
            .get("hostedCi")
            .is_none_or(|value| matches!(value.as_str(), Some("required" | "local_only")))
        || !fields.get("allowNoGit").is_none_or(Value::is_boolean)
        || !fields.get("workerTarget").is_none_or(valid_worker)
    {
        return Err("invalid_shape");
    }
    serde_json::from_value(value).map_err(|_| "invalid_shape")
}

fn has_only_keys(fields: &Map<String, Value>, allowed: &[&str]) -> bool {
    fields.keys().all(|key| allowed.contains(&key.as_str()))
}

fn valid_custom(value: &Value) -> bool {
    value.as_object().is_some_and(|fields| {
        has_only_keys(
            fields,
            &["analysis", "review", "validation", "docsImpactCheck"],
        ) && matches!(value["analysis"].as_str(), Some("focused" | "cross_file"))
            && matches!(value["review"].as_str(), Some("risk_based" | "always"))
            && matches!(value["validation"].as_str(), Some("risk_based" | "strict"))
            && value["docsImpactCheck"].is_boolean()
    })
}

fn valid_worker(value: &Value) -> bool {
    value.as_object().is_some_and(|fields| {
        has_only_keys(
            fields,
            &["accountId", "worker", "environment", "trafficPercent"],
        ) && value["accountId"]
            .as_str()
            .is_some_and(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
            && value["worker"].as_str().is_some_and(valid_worker_name)
            && value["environment"].as_str().is_some_and(valid_worker_name)
            && value["trafficPercent"]
                .as_f64()
                .is_some_and(|percent| percent > 0.0 && percent <= 100.0)
    })
}

fn valid_worker_name(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(super) fn parse_workspace_overrides(
    stored: Option<&str>,
) -> BTreeMap<String, WorkspaceOverride> {
    stored
        .filter(|text| text.len() <= WORKSPACE_LIMIT)
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .and_then(|value| decode_workspace_overrides(&value))
        .unwrap_or_default()
}

fn decode_workspace_overrides(value: &Value) -> Option<BTreeMap<String, WorkspaceOverride>> {
    let fields = value.as_object().filter(|fields| fields.len() <= 256)?;
    fields
        .iter()
        .map(|(id, entry)| {
            let fields = entry.as_object()?;
            if id.trim().is_empty()
                || id.encode_utf16().count() > 128
                || !has_only_keys(fields, &["mode", "profile"])
                || fields.get("profile").is_some_and(Value::is_null)
            {
                return None;
            }
            let parsed = serde_json::from_value::<WorkspaceOverride>(entry.clone()).ok()?;
            (parsed.mode != WorkspaceMode::Inherit).then(|| (id.clone(), parsed))
        })
        .collect()
}
