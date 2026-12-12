//! Project-local configuration and composed reads. Stored data cannot replace
//! a native handler, change permissions or introduce executable callbacks.
use super::{
    McpHost, ToolContract, decode_tool, policy::Permission, schema_tool, workspace_files::read_tool,
};
use crate::{
    Result, RuntimeError,
    store::{setting_from, write_setting},
};
use rusqlite::TransactionBehavior;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

#[derive(JsonSchema, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Scope {
    workspace_id: Option<String>,
}
#[derive(JsonSchema, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Batch {
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 12))]
    calls: Vec<Call>,
    #[serde(default)]
    stop_on_error: bool,
}
#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    id: String,
    tool: String,
    #[serde(default)]
    arguments: Map<String, Value>,
}
#[derive(JsonSchema, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Recipe {
    workspace_id: Option<String>,
    name: String,
    prompt: Option<String>,
    dry_run: Option<bool>,
}
#[derive(JsonSchema, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Profile {
    workspace_id: Option<String>,
    profile: Map<String, Value>,
    dry_run: Option<bool>,
}
#[derive(JsonSchema, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Hook {
    workspace_id: Option<String>,
    name: String,
    event: String,
    tool: Option<String>,
}
#[derive(JsonSchema, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Remove {
    workspace_id: Option<String>,
    name: String,
    user_confirmed: bool,
}
#[derive(JsonSchema, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Schema {
    workspace_id: Option<String>,
    id: String,
    version: String,
    schema: Map<String, Value>,
}
#[derive(JsonSchema, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Mode {
    workspace_id: Option<String>,
    mode: String,
}
#[derive(JsonSchema, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Invalidate {
    workspace_id: Option<String>,
    expected_generation: String,
}
#[derive(JsonSchema, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Clear {
    workspace_id: Option<String>,
    user_confirmed: bool,
}
macro_rules! registry {
    ($($name:literal, $kind:ident, $ty:ty, $doc:literal, $handler:ident;)+) => {
        pub(super) fn tools()->Vec<ToolContract>{
            vec![$(if Permission::$kind == Permission::Read {read_tool::<$ty>($name,$doc)} else {schema_tool::<$ty>($name,$doc)}),+]
        }
        pub(super) fn permission(name:&str)->Option<Permission> {
            match name {$($name=>Some(Permission::$kind),)+_=>None}
        }
        pub(super) fn invoke(host:&McpHost,name:&str,args:Map<String,Value>)->Result<Value>{
            match name {$($name=>{
                let request=decode_tool::<$ty>(name,args)?;
                host.check_workspace(request.workspace_id.as_deref())?;
                $handler(host,request)
            },)+_=>Err(input("Unknown workbench tool"))}
        }
    }
}
registry! {
    "tool_batch",Read,Batch,"Run 1-12 supported non-recursive project reads. Each child is independently authorized and reports its own result.",batch;
    "recipe_list",Read,Scope,"List built-in project recipes and which are currently available.",recipes;
    "recipe_catalog",Read,Scope,"Inspect the tools and input schemas required by each built-in project recipe.",recipe_catalog;
    "recipe_describe",Read,Recipe,"Inspect the exact ordered project reads for a recipe without running them.",describe;
    "recipe_run",Read,Recipe,"Run the bounded project reads of one recipe, or preview with dryRun. No commands or writes.",run;
    "project_profile_get",Read,Scope,"Read saved planning preferences for the current project.",profile;
    "project_profile_set",Write,Profile,"Preview or save non-executable project planning preferences. Permissions are unaffected.",set_profile;
    "hook_list",Read,Scope,"Read configured beforeTool and afterTool event filters and their latest matching native audit events.",hooks;
    "hook_register",Write,Hook,"Subscribe to non-executable MCP audit events for this project and connection type.",add_hook;
    "hook_remove",Write,Remove,"Remove one project event subscription after confirmation.",remove_hook;
    "tool_schema_register",Write,Schema,"Register a versioned data-only object schema in the project. It cannot replace tools or register code.",add_schema;
    "response_mode",Write,Mode,"Choose compact or full results for tool_batch and recipe_run in this project.",set_mode;
    "cache_stats",Read,Scope,"Report native project index generation, bytes and entry count.",stats;
    "cache_invalidate",Write,Invalidate,"Invalidate a cached project index only if the supplied generation is still current.",invalidate;
    "cache_clear",Write,Clear,"Drop this project's cached index after confirmation. Files, sessions and history are retained.",clear;
}

fn input(message: &str) -> RuntimeError {
    RuntimeError::Input(message.into())
}
fn checked(value: &str) -> Result<&str> {
    if !(1..=96).contains(&value.len())
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    {
        return Err(input(
            "Use a short identifier consisting of letters, digits, dots, dashes or underscores",
        ));
    }
    Ok(value)
}

fn key(host: &McpHost, group: &str) -> String {
    format!(
        "mcp_workbench_v1:{}:{}:{}",
        host.files.workspace().id,
        host.actor,
        group
    )
}
fn read_map(host: &McpHost, group: &str) -> Result<Map<String, Value>> {
    serde_json::from_str(
        host.store
            .setting(&key(host, group))?
            .as_deref()
            .unwrap_or("{}"),
    )
    .map_err(|_| RuntimeError::Unavailable)
}
fn change(
    host: &McpHost,
    group: &str,
    edit: impl FnOnce(&mut Map<String, Value>) -> Result<Value>,
) -> Result<Value> {
    let mut db = host.store.connection()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let slot = key(host, group);
    let mut data: Map<String, Value> =
        serde_json::from_str(setting_from(&tx, &slot)?.as_deref().unwrap_or("{}"))
            .map_err(|_| RuntimeError::Unavailable)?;
    let result = edit(&mut data)?;
    let encoded = serde_json::to_string(&data).map_err(|_| RuntimeError::Unavailable)?;
    if data.len() > 48
        || encoded.len() > 128 * 1024
        || crate::files::contains_credentials(encoded.as_bytes())
    {
        return Err(input(
            "Project configuration is too large or contains credentials",
        ));
    }
    write_setting(&tx, &slot, &encoded)?;
    tx.commit()?;
    Ok(result)
}
fn set_mode(host: &McpHost, req: Mode) -> Result<Value> {
    if !matches!(req.mode.as_str(), "compact" | "full") {
        return Err(input("Use compact or full"));
    }
    change(host, "mode", |data| {
        data.insert("mode".into(), json!(req.mode));
        Ok(json!({"mode":req.mode,"appliesTo":["tool_batch","recipe_run"]}))
    })
}
fn batch(host: &McpHost, b: Batch) -> Result<Value> {
    if !(1..=12).contains(&b.calls.len()) {
        return Err(input("Choose between one and twelve calls"));
    }
    let mut seen = BTreeSet::new();
    for call in &b.calls {
        if !seen.insert(checked(&call.id)?) {
            return Err(input("Use distinct child IDs"));
        }
    }
    let compact = read_map(host, "mode")?.get("mode").and_then(Value::as_str) == Some("compact");
    let mut results = Vec::new();
    let mut remaining = 512 * 1024;
    let mut failures = 0;
    let planned = b.calls.len();
    for child in b.calls {
        let mut args = child.arguments;
        if super::catalog().iter().any(|t| {
            t.name == child.tool
                && t.input_schema
                    .get("properties")
                    .is_some_and(|p| p.get("workspaceId").is_some())
        }) {
            args.entry("workspaceId")
                .or_insert(json!(host.files.workspace().id));
        }
        let (id, tool) = (child.id, child.tool);
        let outcome = host.read_child(&tool, Value::Object(args));
        match outcome {
            Ok(value) => {
                let bytes = serde_json::to_vec(&value)
                    .map_err(|_| RuntimeError::Unavailable)?
                    .len();
                if bytes > remaining || (compact && bytes > 2048) {
                    results.push(
                        json!({"id":id,"tool":tool,"ok":true,"bytes":bytes,"omitted":true,
                        "keys":value.as_object().map(|v|v.keys().take(32).collect::<Vec<_>>())}),
                    );
                } else {
                    remaining -= bytes;
                    results.push(json!({"id":id,"tool":tool,"ok":true,"result":value}));
                }
            }
            Err(error) => {
                failures += 1;
                results.push(json!({"id":id,"tool":tool,"ok":false,"error":{"code":error.code()}}));
                if b.stop_on_error {
                    break;
                }
            }
        }
    }
    Ok(
        json!({"results":results,"failed":failures,"partialFailure":failures!=0,"skipped":planned-results.len(),"compact":compact}),
    )
}

const RECIPES: &[(&str, &[&str])] = &[
    (
        "bugfix",
        &[
            "workspace_context",
            "git_status",
            "discover_tests",
            "live_logs_query",
        ],
    ),
    (
        "code-review",
        &[
            "git_status",
            "git_diff",
            "affected_modules",
            "discover_tests",
        ],
    ),
    (
        "frontend-debug",
        &["workspace_snapshot", "search_files", "live_logs_query"],
    ),
    (
        "release-check",
        &[
            "health",
            "git_status",
            "git_log",
            "workspace_index_status",
            "discover_tests",
        ],
    ),
];
fn spec(host: &McpHost, name: &str, schemas: bool) -> Result<Value> {
    let steps = RECIPES
        .iter()
        .find(|(id, _)| *id == name)
        .ok_or_else(|| input("Unknown recipe"))?
        .1;
    let visible = host.visible_tools();
    let mut missing = Vec::new();
    let mut contracts = Map::new();
    for &step in steps {
        if let Some(t) = visible.iter().find(|t| t.name == step) {
            if schemas {
                contracts.insert(step.to_owned(), json!(t.input_schema));
            }
        } else {
            missing.push(step);
        }
    }
    let mut recipe =
        json!({"name":name,"steps":steps,"available":missing.is_empty(),"missing":missing});
    if schemas {
        recipe["inputSchemas"] = Value::Object(contracts);
    }
    Ok(recipe)
}
fn recipes(host: &McpHost, _: Scope) -> Result<Value> {
    collection(host, false)
}
fn recipe_catalog(host: &McpHost, _: Scope) -> Result<Value> {
    collection(host, true)
}
fn collection(host: &McpHost, schemas: bool) -> Result<Value> {
    let items = RECIPES
        .iter()
        .map(|(name, _)| spec(host, name, schemas))
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({"recipes":items}))
}
fn describe(host: &McpHost, req: Recipe) -> Result<Value> {
    spec(host, &req.name, true)
}
fn run(host: &McpHost, req: Recipe) -> Result<Value> {
    let mut plan = spec(host, &req.name, false)?;
    let dry = req.dry_run.unwrap_or(false);
    plan["dryRun"] = json!(dry);
    plan["executed"] = json!(false);
    plan["sideEffectsStarted"] = json!(false);
    plan["status"] = json!("planned");
    if dry {
        return Ok(plan);
    }
    if plan["available"] != true {
        return Err(RuntimeError::Denied(
            "A required recipe step is disabled".into(),
        ));
    }
    let mut calls = Vec::new();
    for step in plan["steps"].as_array().ok_or(RuntimeError::Unavailable)? {
        let tool = step.as_str().ok_or(RuntimeError::Unavailable)?.to_owned();
        let args = match tool.as_str() {
            "workspace_context" => {
                json!({"query":req.prompt.as_deref().unwrap_or("test"),"pageSize":5})
            }
            "search_files" => json!({"glob":"**/*.{tsx,jsx,css,html,vue,svelte}","maxResults":25}),
            "git_log" => json!({"maxCommits":5}),
            "live_logs_query" => json!({"limit":10}),
            _ => json!({}),
        };
        calls.push(Call {
            id: tool.clone(),
            tool,
            arguments: args.as_object().cloned().unwrap_or_default(),
        });
    }
    let results = batch(
        host,
        Batch {
            workspace_id: req.workspace_id,
            calls,
            stop_on_error: false,
        },
    )?;
    plan["status"] = json!(if results["failed"] == 0 {
        "completed"
    } else {
        "partial"
    });
    plan["executed"] = json!(true);
    plan["execution"] = results;
    Ok(plan)
}

fn profile(host: &McpHost, _: Scope) -> Result<Value> {
    Ok(json!({"workspaceId":host.files.workspace().id,"profile":read_map(host,"profile")?}))
}
fn set_profile(host: &McpHost, req: Profile) -> Result<Value> {
    if req.profile.is_empty()
        || req.profile.iter().any(|(k, v)| {
            !matches!(
                k.as_str(),
                "language"
                    | "framework"
                    | "packageManager"
                    | "testRunner"
                    | "description"
                    | "runtime"
                    | "preferredLocale"
            ) || !v.as_str().is_some_and(|s| {
                !s.trim().is_empty() && s.len() <= 512 && !s.chars().any(char::is_control)
            })
        })
    {
        return Err(input(
            "Choose text values for language, framework, packageManager, testRunner, description, runtime or preferredLocale",
        ));
    }
    let preview = req.dry_run.unwrap_or(true);
    if preview {
        return Ok(json!({"dryRun":true,"executed":false,"profile":req.profile}));
    }
    change(host, "profile", |data| {
        *data = req.profile;
        Ok(json!({"dryRun":false,"executed":true,"profile":data}))
    })
}
pub(super) fn registered(host: &McpHost) -> Result<Value> {
    Ok(Value::Object(read_map(host, "schemas")?))
}
fn add_schema(host: &McpHost, req: Schema) -> Result<Value> {
    let id = checked(&req.id)?;
    checked(&req.version)?;
    if super::catalog().iter().any(|item| item.name == id)
        || req.schema.get("type") != Some(&json!("object"))
        || !req.schema.get("properties").is_some_and(Value::is_object)
        || serde_json::to_string(&req.schema)
            .map_err(|_| RuntimeError::Unavailable)?
            .len()
            > 16384
    {
        return Err(input(
            "Choose a new, bounded object schema, separate from native tools",
        ));
    }
    change(host, "schemas", |data| {
        let schema = json!({"id":id,"version":req.version,"schema":req.schema,"executable":false});
        if data
            .get(id)
            .is_some_and(|old| old["version"] == req.version && old != &schema)
        {
            return Err(RuntimeError::Conflict(
                "Use a new schema version for a different definition".into(),
            ));
        }
        data.insert(id.to_owned(), schema.clone());
        Ok(json!({"registered":true,"schema":schema}))
    })
}
fn add_hook(host: &McpHost, req: Hook) -> Result<Value> {
    checked(&req.name)?;
    if !matches!(req.event.as_str(), "beforeTool" | "afterTool")
        || req
            .tool
            .as_deref()
            .is_some_and(|name| !host.visible_tools().iter().any(|item| item.name == name))
    {
        return Err(input(
            "Choose beforeTool or afterTool and an available tool name",
        ));
    }
    let hook = json!({"name":req.name,"event":req.event,"tool":req.tool,"created":time::OffsetDateTime::now_utc().unix_timestamp()});
    change(host, "hooks", |data| {
        data.insert(req.name, hook.clone());
        Ok(json!({"registered":true,"hook":hook}))
    })
}
fn remove_hook(host: &McpHost, req: Remove) -> Result<Value> {
    if !req.user_confirmed {
        return Err(input("Confirm hook removal"));
    }
    change(host, "hooks", |data| {
        let removed = data.remove(&req.name).is_some();
        Ok(json!({"removed":removed,"name":req.name}))
    })
}
fn hooks(host: &McpHost, _: Scope) -> Result<Value> {
    let mut hooks = read_map(host, "hooks")?;
    if !hooks.is_empty() {
        let history = host.read_child(
            "live_logs_query",
            json!({"workspaceId":host.files.workspace().id,"limit":200}),
        )?;
        let events = history["events"]
            .as_array()
            .ok_or(RuntimeError::Unavailable)?;
        for hook in hooks.values_mut() {
            let phase = if hook["event"] == "beforeTool" {
                "started"
            } else {
                "completed"
            };
            let matches: Vec<_> = events
                .iter()
                .filter(|item| {
                    item["sessionId"] == host.session_id()
                        && item["phase"] == phase
                        && (hook["tool"].is_null() || item["toolName"] == hook["tool"])
                        && item["timestamp"]
                            .as_str()
                            .and_then(|s| {
                                time::OffsetDateTime::parse(
                                    s,
                                    &time::format_description::well_known::Rfc3339,
                                )
                                .ok()
                            })
                            .is_some_and(|t| {
                                t.unix_timestamp() >= hook["created"].as_i64().unwrap_or(i64::MAX)
                            })
                })
                .take(10)
                .collect();
            hook["matches"] = json!(matches);
        }
    }
    Ok(
        json!({"hooks":hooks.into_values().collect::<Vec<_>>(),"lifecycleEvents":["beforeTool","afterTool"]}),
    )
}
fn stats(host: &McpHost, _: Scope) -> Result<Value> {
    let snapshot = host.read_child(
        "workspace_index_status",
        json!({"workspaceId":host.files.workspace().id}),
    )?;
    let count = snapshot["snapshot"]["entries"]
        .as_array()
        .map_or(0, Vec::len);
    let bytes = if snapshot["indexed"] == true {
        serde_json::to_vec(&snapshot["snapshot"])
            .map_err(|_| RuntimeError::Unavailable)?
            .len()
    } else {
        0
    };
    Ok(
        json!({"entries":count,"bytes":bytes,"indexed":snapshot["indexed"],"generation":snapshot["generation"],"scope":"workspace-index"}),
    )
}
fn invalidate(host: &McpHost, req: Invalidate) -> Result<Value> {
    evict(host, Some(req.expected_generation))
}
fn clear(host: &McpHost, req: Clear) -> Result<Value> {
    if !req.user_confirmed {
        return Err(input("Confirm index cache removal"));
    }
    evict(host, None)
}
fn evict(host: &McpHost, expected: Option<String>) -> Result<Value> {
    super::tool_allowed(&host.store, "workspace_index")?;
    let key = super::workspace_files::index::setting_key(&host.files);
    let previous = host.store.setting(&key)?;
    if let Some(expected) = expected {
        let current = stats(host, Scope { workspace_id: None })?;
        if current["generation"] != expected {
            return Err(RuntimeError::Conflict("Index generation changed".into()));
        }
    }
    let cleared = if let Some(old) = previous {
        let removed = host.store.connection()?.execute(
            "DELETE FROM settings WHERE key=?1 AND value=?2",
            rusqlite::params![key, old],
        )?;
        if removed == 0 {
            return Err(RuntimeError::Conflict(
                "Index was refreshed concurrently".into(),
            ));
        }
        true
    } else {
        false
    };
    Ok(json!({"cleared":cleared,"scope":"workspace-index"}))
}
