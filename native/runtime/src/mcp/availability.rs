use std::collections::BTreeMap;

use rmcp::model::Tool;
use rusqlite::{Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{catalog, policy};
use crate::{
    Result, RuntimeError, optional_tools,
    store::{Store, setting_from, write_setting},
};

const KEY: &str = "tool_availability_v1";

#[derive(Deserialize, Serialize)]
struct Preferences {
    version: u8,
    generation: u64,
    overrides: BTreeMap<String, Value>,
}

impl Preferences {
    fn read(database: &Connection) -> Result<Self> {
        let stored = setting_from(database, KEY)?
            .and_then(|saved| serde_json::from_str::<Self>(&saved).ok())
            .filter(|saved| saved.version == 1);
        Ok(stored.unwrap_or(Self {
            version: 1,
            generation: 0,
            overrides: BTreeMap::new(),
        }))
    }

    fn preference(&self, name: &str) -> &'static str {
        let preference = self.overrides.get(name).or_else(|| {
            (name == "read_many_files")
                .then(|| self.overrides.get("read_files"))
                .flatten()
        });
        match preference.and_then(Value::as_str) {
            Some("enabled") => "enabled",
            Some("disabled") => "disabled",
            _ => "default",
        }
    }

    fn effective(&self, database: &Connection, name: &str) -> Result<Availability> {
        let preference = self.preference(name);
        let (eligible, default_enabled) = if let Some(provider) = optional_tools::provider(name) {
            let enabled = optional_tools::enabled_from(database, provider)?;
            let eligible =
                provider.supported() && (provider != optional_tools::Provider::Codex || enabled);
            (eligible, enabled)
        } else {
            (true, true)
        };
        let exposed = eligible
            && match preference {
                "enabled" => true,
                "disabled" => false,
                _ => default_enabled,
            };
        Ok(Availability {
            preference,
            eligible,
            exposed,
        })
    }
}

struct Availability {
    preference: &'static str,
    eligible: bool,
    exposed: bool,
}

pub(super) fn tools(database: &Connection) -> Result<Vec<Tool>> {
    let preferences = Preferences::read(database)?;
    let mut tools = Vec::new();
    for tool in catalog() {
        if preferences.effective(database, tool.name.as_ref())?.exposed {
            tools.push(tool.clone());
        }
    }
    Ok(tools)
}

pub(super) fn require_available(database: &Connection, name: &str) -> Result<()> {
    if !Preferences::read(database)?
        .effective(database, name)?
        .exposed
    {
        return Err(RuntimeError::Denied(
            "This tool is disabled in Desktop Settings".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn desktop_catalog(store: &Store) -> Result<Value> {
    let database = store.connection()?;
    let preferences = Preferences::read(&database)?;
    let policy = policy::Policy::read(&database, "desktop-mcp-http")?;
    let items = catalog()
        .iter()
        .map(|tool| desktop_item(&database, &preferences, &policy, tool))
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({ "items": items }))
}

pub(super) fn set_preference(store: &Store, name: &str, enabled: Option<bool>) -> Result<Value> {
    let tool = catalog()
        .iter()
        .find(|tool| tool.name == name)
        .ok_or_else(|| RuntimeError::NotFound("MCP tool is not available".to_owned()))?;
    let mut database = store.connection()?;
    let tx = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut preferences = Preferences::read(&tx)?;
    if let Some(enabled) = enabled {
        let old = preferences.effective(&tx, name)?;
        if enabled && !old.eligible {
            return Err(RuntimeError::Denied(
                "This tool requires a supported and configured provider".to_owned(),
            ));
        }
        preferences.overrides.insert(
            name.to_owned(),
            json!(if enabled { "enabled" } else { "disabled" }),
        );
    } else {
        preferences.overrides.remove(name);
    }
    preferences.generation = preferences.generation.saturating_add(1);
    let encoded = serde_json::to_string(&preferences).map_err(|_| RuntimeError::Unavailable)?;
    write_setting(&tx, KEY, &encoded)?;
    let policy = policy::Policy::read(&tx, "desktop-mcp-http")?;
    let item = desktop_item(&tx, &preferences, &policy, tool)?;
    tx.commit()?;
    Ok(json!({
        "item": item,
        "localRuntimeApplied": true,
        "mcpListChangedEmitted": null,
        "clientReconnectRequired": true,
        "chatgptActionRefreshMayBeRequired": true,
        "hostSyncMessage": null,
    }))
}

fn desktop_item(
    database: &Connection,
    prefs: &Preferences,
    policy: &policy::Policy,
    tool: &Tool,
) -> Result<Value> {
    let name = tool.name.as_ref();
    let description = tool.description.as_deref().unwrap_or_default();
    let state = prefs.effective(database, name)?;
    let provider = optional_tools::provider(name);
    let permission = policy::classification(name, &Map::new());
    let decision = permission.map(|permission| policy.profile_decision(permission));
    let (readiness, delivery) = if provider.is_some_and(|provider| !provider.supported()) {
        ("unsupported", "unsupported")
    } else if !state.exposed {
        (
            "disabled",
            if provider.is_some() && state.preference == "default" {
                "dependency_gated"
            } else {
                "feature_disabled"
            },
        )
    } else if decision == Some("DENY") {
        ("blocked", "blocked_by_safety_policy")
    } else {
        (
            "ready",
            if provider.is_some() {
                "dependency_gated"
            } else {
                "operational"
            },
        )
    };
    let category = match provider {
        Some(optional_tools::Provider::Browser) => "browser_desktop",
        Some(optional_tools::Provider::Office) => "office_media",
        Some(optional_tools::Provider::Wsl) => "process",
        Some(optional_tools::Provider::Codex) => "agent_goals",
        None => match name.split('_').next().unwrap_or_default() {
            "workspace" => "workspace",
            "read" | "write" | "edit" | "restore" => "files",
            "search" => "search_context",
            "git" => "git",
            "engineering" | "goal" | "checkpoint" | "finish" | "run" => "agent_goals",
            _ => "system",
        },
    };
    Ok(json!({
        "name": name, "origin": "lnwjud", "title": name, "category": category,
        "shortDescription": description, "longDescription": description,
        "declaredPermission": permission.map_or("UNKNOWN", policy::Permission::label),
        "profileDecision": decision.unwrap_or("UNKNOWN"),
        "riskMode": "fixed", "readiness": readiness, "deliveryState": delivery,
        "available": provider.is_none() || state.eligible,
        "userPreference": state.preference, "systemEligible": state.eligible,
        "effectiveExposed": state.exposed, "stale": false, "checkedAt": null,
        "supportsCancel": null, "supportsDryRun": null,
        "requirements": [], "remediationIds": [],
        "inputSchema": tool.input_schema.as_ref(),
        "searchText": [name, description],
    }))
}
