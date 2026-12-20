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
    // Revalidate the installed helper per request, once for the entire listing.
    #[serde(skip)]
    desktop_available: std::cell::OnceCell<bool>,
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
            desktop_available: Default::default(),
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
        let group = ToolGroup::for_tool(database, name)?;
        let (eligible, default_enabled) = if let Some(group) = &group {
            (
                group.supported && (!group.requires_opt_in || group.enabled),
                group.enabled,
            )
        } else if !cfg!(windows)
            && matches!(name, "audio" | "file_dialog" | "clipboard" | "notification")
        {
            (false, false)
        } else if name == "compare_screenshot" {
            (true, true)
        } else if cfg!(target_os = "linux")
            && matches!(
                name,
                "capture_ui_state"
                    | "visual_context"
                    | "form_context"
                    | "layout_metadata"
                    | "debug_ui"
            )
        {
            // The Linux AT-SPI bridge does not yet restrict trees to a single window.
            (false, false)
        } else if super::desktop::handles(name) {
            (
                *self
                    .desktop_available
                    .get_or_init(super::desktop_bridge::available),
                true,
            )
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
            group,
        })
    }
}

struct Availability {
    preference: &'static str,
    eligible: bool,
    exposed: bool,
    group: Option<ToolGroup>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolGroup {
    id: &'static str,
    enabled: bool,
    supported: bool,
    requires_opt_in: bool,
}

impl ToolGroup {
    fn for_tool(database: &Connection, name: &str) -> Result<Option<Self>> {
        if name.starts_with("ecc_") {
            let enabled = setting_from(database, "ecc_enabled")?
                .as_deref()
                .and_then(crate::store::parse_flag)
                .unwrap_or(false);
            return Ok(Some(Self {
                id: "ecc",
                enabled,
                supported: true,
                requires_opt_in: true,
            }));
        }
        let Some(provider) = optional_tools::provider(name) else {
            return Ok(None);
        };
        Ok(Some(Self {
            id: provider.key(),
            enabled: optional_tools::enabled_from(database, provider)?,
            supported: provider.supported(),
            requires_opt_in: provider == optional_tools::Provider::Codex
                || optional_tools::browser_inspect::handles(name)
                || super::wsl::permission(name).is_some()
                || super::documents::permission(name).is_some(),
        }))
    }
}

pub(super) fn tools(database: &Connection) -> Result<Vec<Tool>> {
    let preferences = Preferences::read(database)?;
    let mut tools = Vec::new();
    for tool in catalog() {
        if preferences.effective(database, tool.name.as_ref())?.exposed {
            tools.push(tool.published.clone());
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
    drop(database);
    let notified = store.mcp_catalog.notify_tools_changed();
    Ok(json!({
        "item": item,
        "localRuntimeApplied": true,
        "mcpListChangedEmitted": notified > 0,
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
    let is_desktop = super::desktop::handles(name);
    let unsupported = state.group.as_ref().is_some_and(|group| !group.supported);
    let needs_setup = state.group.is_some() && !state.eligible && !unsupported;
    let delivery = if unsupported {
        "unsupported"
    } else if needs_setup || (is_desktop && !state.eligible) {
        "dependency_gated"
    } else if !state.exposed {
        if provider.is_some() && state.preference == "default" {
            "dependency_gated"
        } else {
            "feature_disabled"
        }
    } else if decision == Some("DENY") {
        "blocked_by_safety_policy"
    } else if provider.is_some() || is_desktop {
        "dependency_gated"
    } else {
        "operational"
    };
    // Readiness answers "can this tool run on this host at all?"; exposure is
    // the user's separate on/off choice. Reporting a tool the user switched off
    // as `disabled` readiness made `toolControlCanEnable`
    // (`systemEligible && readiness === 'ready'`) false, which locked the tool's
    // own switch with "Setup first" and left "Use default" as the only way back —
    // a control that does not exist for eligible default-off optional tools.
    let (readiness, readiness_reason) = if unsupported {
        ("unsupported", Some("unsupported_platform"))
    } else if decision == Some("DENY") {
        ("blocked", Some("permission_denied"))
    } else if needs_setup {
        ("needs_setup", Some("setup_required"))
    } else if !state.eligible {
        ("disabled", Some("feature_disabled"))
    } else {
        ("ready", None)
    };
    let category = match provider {
        None if is_desktop => "browser_desktop",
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
    let mut item = json!({
        "name": name, "origin": "lnwjud", "title": name, "category": category,
        "shortDescription": description, "longDescription": description,
        "declaredPermission": permission.map_or("UNKNOWN", policy::Permission::label),
        "profileDecision": decision.unwrap_or("UNKNOWN"),
        "riskMode": "fixed", "readiness": readiness, "deliveryState": delivery,
        "available": state.eligible,
        "userPreference": state.preference, "systemEligible": state.eligible,
        "effectiveExposed": state.exposed, "stale": false, "checkedAt": null,
        "supportsCancel": null, "supportsDryRun": null,
        "requirements": [], "remediationIds": [],
        "inputSchema": tool.input_schema.as_ref(),
        "searchText": [name, description],
    });
    if let Some(group) = state.group {
        item["toolGroup"] = json!(group);
    }
    // Omitted rather than null: the renderer only treats a present value as a
    // reason and validates the string against a fixed set.
    if let Some(reason) = readiness_reason {
        item["readinessReason"] = json!(reason);
    }
    Ok(item)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row<'a>(catalog: &'a Value, name: &str) -> &'a Value {
        catalog["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == name)
            .unwrap_or_else(|| panic!("missing tool {name}"))
    }

    #[test]
    fn catalog_distinguishes_group_setup_from_individual_opt_in() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let catalog = desktop_catalog(&store)?;
        assert!(row(&catalog, "read_file").get("toolGroup").is_none());
        for (name, id) in [
            ("codex_status", "codex"),
            ("agent_swarm_run", "codex"),
            ("browser_debug_context", "browser"),
            ("office_status", "office"),
            ("wsl_exec", "wsl"),
            ("ecc_status", "ecc"),
        ] {
            let item = row(&catalog, name);
            let supported = id != "wsl" || cfg!(windows);
            assert_eq!(
                item["toolGroup"],
                json!({"id":id, "enabled":false, "supported":supported, "requiresOptIn":true}),
                "{name}"
            );
            assert_eq!(item["effectiveExposed"], false, "{name}");
            assert_eq!(item["systemEligible"], false, "{name}");
            if supported {
                assert_eq!(item["readiness"], "needs_setup", "{name}");
                assert_eq!(item["readinessReason"], "setup_required", "{name}");
            } else {
                assert_eq!(item["readiness"], "unsupported");
                assert_eq!(item["readinessReason"], "unsupported_platform");
            }
        }
        assert!(set_preference(&store, "codex_status", Some(true)).is_err());
        let response = set_preference(&store, "browser_open_url", Some(true))?;
        let browser = &response["item"];
        assert_eq!(browser["effectiveExposed"], true);
        assert_eq!(
            browser["toolGroup"],
            json!({"id":"browser", "enabled":false, "supported":true, "requiresOptIn":false})
        );
        Ok(())
    }

    #[test]
    fn group_changes_preserve_tool_overrides_and_permission_denials() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let codex = optional_tools::Provider::Codex;
        optional_tools::set_enabled(&store, codex, true)?;
        let off = set_preference(&store, "codex_status", Some(false))?;
        assert_eq!(off["item"]["toolGroup"]["enabled"], true);
        assert_eq!(off["item"]["readiness"], "ready");
        optional_tools::set_enabled(&store, codex, false)?;
        let catalog = desktop_catalog(&store)?;
        assert_eq!(row(&catalog, "codex_status")["readiness"], "needs_setup");
        optional_tools::set_enabled(&store, codex, true)?;
        {
            let database = store.connection()?;
            write_setting(&database, "permission_profile", "custom")?;
            write_setting(
                &database,
                "custom_permission_profile",
                r#"{"execute":"DENY"}"#,
            )?;
            write_setting(&database, "ecc_enabled", "true")?;
        }
        let catalog = desktop_catalog(&store)?;
        let status = row(&catalog, "codex_status");
        assert_eq!(status["userPreference"], "disabled");
        assert_eq!(status["effectiveExposed"], false);
        assert_eq!(status["toolGroup"]["enabled"], true);
        assert_eq!(row(&catalog, "codex_run")["readiness"], "blocked");
        assert_eq!(
            row(&catalog, "codex_run")["readinessReason"],
            "permission_denied"
        );
        assert_eq!(row(&catalog, "ecc_status")["toolGroup"]["enabled"], true);
        assert_eq!(row(&catalog, "ecc_status")["effectiveExposed"], true);
        Ok(())
    }

    /// Readiness used to encode the user's exposure choice, so switching a tool
    /// off reported `disabled` readiness. The renderer's own switch gate
    /// (`toolControlCanEnable` = `systemEligible && readiness === 'ready'`) then
    /// locked that switch behind "Setup first" and left "Use default" — a
    /// control that does not exist for an eligible default-on tool — as the only
    /// way back.
    #[test]
    fn switching_a_tool_off_keeps_its_readiness_and_only_stops_exposing_it() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let response = set_preference(&store, "read_file", Some(false))?;
        let item = &response["item"];
        assert_eq!(item["userPreference"], "disabled");
        assert_eq!(item["effectiveExposed"], false);
        assert_eq!(item["systemEligible"], true);
        assert_eq!(item["readiness"], "ready");
        assert_eq!(item["deliveryState"], "feature_disabled");
        assert!(item.get("readinessReason").is_none());
        Ok(())
    }

    /// The renderer validates `readiness` and `readinessReason` against fixed
    /// sets and treats any present reason as meaningful, so a reason must
    /// accompany exactly the values that are not `ready`.
    #[test]
    fn every_catalog_item_carries_a_reason_only_when_it_is_not_ready() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let catalog = desktop_catalog(&store)?;
        let items = catalog["items"].as_array().expect("catalog items");
        assert!(!items.is_empty());
        for item in items {
            let readiness = item["readiness"].as_str().expect("readiness");
            assert!(
                matches!(
                    readiness,
                    "ready" | "needs_setup" | "disabled" | "blocked" | "unsupported"
                ),
                "unexpected readiness {readiness}"
            );
            assert_eq!(
                item.get("readinessReason").is_none(),
                readiness == "ready",
                "{} carries the wrong readinessReason",
                item["name"]
            );
        }
        Ok(())
    }
}
