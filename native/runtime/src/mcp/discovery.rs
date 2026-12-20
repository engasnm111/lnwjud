use std::collections::{BTreeMap, BTreeSet};

use rmcp::model::Tool;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use super::{
    Empty, PublicationSnapshot, ToolContract, decode_tool, output,
    policy::{Permission, classification},
    schema_tool,
};
use crate::Result;

#[derive(Default)]
pub(super) struct DiscoveryContext<'a> {
    pub transport: Option<&'static str>,
    pub protocol_version: Option<&'a str>,
    pub publication: Option<&'a PublicationSnapshot>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Search {
    #[schemars(length(max = 32768))]
    query: Option<String>,
    #[schemars(length(max = 32768))]
    prompt: Option<String>,
    limit: Option<i64>,
    top_k: Option<i64>,
    category: Option<String>,
    reranker: Option<String>,
    model: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Describe {
    name: Option<String>,
    tool: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SchemaPage {
    #[serde(default)]
    compact: bool,
    #[serde(default)]
    offset: usize,
    #[schemars(range(min = 1, max = 500))]
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Prompt {
    #[schemars(length(max = 32768))]
    prompt: Option<String>,
    #[schemars(length(max = 32768))]
    query: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry<'a> {
    name: &'a str,
    description: &'a str,
    permission: &'static str,
    tags: &'static [&'static str],
    phase: u8,
    primitive: bool,
    parallel_safe: bool,
    delivery_state: &'static str,
}

pub(super) fn tools() -> [ToolContract; 12] {
    [
        schema_tool::<Empty>(
            "health",
            "Check the native runtime and visible tool registry for missing permission mappings or duplicate names.",
        ),
        schema_tool::<Empty>(
            "system_info",
            "Read the runtime platform, architecture and available CPU parallelism without machine or account identifiers.",
        ),
        schema_tool::<Prompt>(
            "execution_plan",
            "Propose an ordered sequence of available tools for a task without executing it.",
        ),
        schema_tool::<Search>(
            "tool_search",
            "Search available tools by name, description and tags.",
        ),
        schema_tool::<Search>(
            "tool_dynamic_filter",
            "Rank a bounded list of available tools for the task.",
        ),
        schema_tool::<Search>(
            "tool_function_find",
            "Find available tools for the requested operation.",
        ),
        schema_tool::<Describe>(
            "tool_describe",
            "Return the published contract for one available tool.",
        ),
        schema_tool::<Empty>("tool_categories", "Count available tools by category."),
        schema_tool::<Empty>(
            "tool_aliases",
            "List shorthand names and their available tools.",
        ),
        schema_tool::<Empty>("capabilities", "Summarize available tool categories."),
        schema_tool::<SchemaPage>(
            "tool_schema_list",
            "List available schemas in name order. Use compact=true for IDs and permissions, with optional offset and limit.",
        ),
        schema_tool::<Prompt>(
            "route_intent",
            "Classify the task with deterministic project routing rules.",
        ),
    ]
}

pub(super) fn handles(name: &str) -> bool {
    matches!(
        name,
        "tool_search"
            | "health"
            | "system_info"
            | "execution_plan"
            | "tool_dynamic_filter"
            | "tool_function_find"
            | "tool_describe"
            | "tool_categories"
            | "tool_aliases"
            | "capabilities"
            | "tool_schema_list"
            | "route_intent"
    )
}

pub(super) fn invoke(
    name: &str,
    arguments: Map<String, Value>,
    tools: &[Tool],
    context: &DiscoveryContext<'_>,
) -> Result<Value> {
    match name {
        "tool_search" | "tool_dynamic_filter" | "tool_function_find" => {
            search(decode_tool(name, arguments)?, tools)
        }
        "tool_describe" => describe(decode_tool(name, arguments)?, tools, context),
        "tool_schema_list" => list_schemas(tools, decode_tool(name, arguments)?, context),
        "route_intent" | "execution_plan" => {
            let args: Prompt = decode_tool(name, arguments)?;
            let intent = route(&normalize(
                args.prompt.or(args.query).as_deref().unwrap_or_default(),
            ));
            if name == "execution_plan" {
                let proposed: &[&str] = match intent.name {
                    "test" => &["workspace_context", "discover_tests", "test_context"],
                    "debug" => &["live_logs_status", "live_logs_query", "workspace_context"],
                    "review" => &["git_status", "git_diff", "affected_modules", "test_context"],
                    "frontend" => &["workspace_context", "window", "computer_use"],
                    "release" => &[
                        "git_status",
                        "git_log",
                        "project_typecheck",
                        "project_test",
                        "project_build",
                    ],
                    _ => &["workspace_info", "workspace_context", "symbol_search"],
                };
                let operations: Vec<_> = proposed
                    .iter()
                    .copied()
                    .filter(|&n| tools.iter().any(|t| t.name == n))
                    .collect();
                return Ok(
                    json!({"route":intent.name,"reasonCodes":intent.reasons,"operations":operations,
                    "omitted":proposed.len()-operations.len(),"sideEffectsStarted":false,"advisory":true,"authorizationUnchanged":true}),
                );
            }
            Ok(json!({
                "route": intent.name, "domain": intent.domain, "confidence": intent.confidence,
                "selectedModel": "deterministic", "reasonCodes": intent.reasons,
                "authorizationUnchanged": true,
            }))
        }
        _ => {
            let _: Empty = decode_tool(name, arguments)?;
            match name {
                "system_info" => Ok(json!({
                    "platform":match std::env::consts::OS {"windows"=>"win32","macos"=>"darwin",other=>other},
                    "architecture":match std::env::consts::ARCH {"x86_64"=>"x64","aarch64"=>"arm64",other=>other},
                    "logicalProcessors":std::thread::available_parallelism().map_or(1,usize::from),
                    "pointerWidth":usize::BITS,"version":env!("CARGO_PKG_VERSION")
                })),
                "health" => {
                    let names = tools
                        .iter()
                        .map(|t| t.name.as_ref())
                        .collect::<BTreeSet<_>>();
                    let unclassified = tools.iter().filter(|t| entry(t).is_none()).count();
                    let digest = catalog_digest(tools)?;
                    let revision = schema_revision(&digest);
                    let publication = context.publication;
                    let served_count = publication.map_or(0, |p| p.list_tools_served_count);
                    let served_at =
                        publication.and_then(|p| p.last_list_tools_served_at.as_deref());
                    let matches_last_served = publication
                        .and_then(|p| p.last_catalog_sha256.as_deref())
                        .map(|last| last == digest);
                    Ok(json!({
                        "status": if !tools.is_empty() && names.len() == tools.len() && unclassified == 0 { "ok" } else { "degraded" },
                        "version": env!("CARGO_PKG_VERSION"),
                        "runtimeContract": "native-v6",
                        "visibleTools": tools.len(),
                        "unclassified": unclassified,
                        "duplicateNames": tools.len() - names.len(),
                        "catalogInputSchemaSha256": digest,
                        "schemaRevision": revision,
                        "listChangedSupported": true,
                        "publishedCatalog": {
                            "status": "available",
                            "publicationTarget": "mcp.tools/list.inputSchema",
                            "catalogInputSchemaSha256": digest,
                            "schemaRevision": revision,
                            "visibleTools": tools.len(),
                            "listToolsServedCount": served_count,
                            "lastListToolsServedAt": served_at,
                            "matchesLastServed": matches_last_served,
                        },
                        "scope": "native_runtime_and_visible_registry",
                    }))
                }
                "tool_categories" => Ok(json!({ "categories": categories(tools) })),
                "capabilities" => Ok(json!({
                    "categories": categories(tools),
                    "totalUpgradeTools": tools.iter().filter_map(entry).filter(|tool| !tool.primitive).count(),
                    "primitiveToolsRemainAvailable": true,
                })),
                "tool_aliases" => {
                    let aliases = [
                        ("read", "read_file"),
                        ("edit", "edit_file"),
                        ("search", "search_text"),
                        ("tree", "workspace_tree"),
                        ("logs", "live_logs_query"),
                        ("tests", "test_context"),
                        ("context", "workspace_context"),
                        ("map", "repo_map"),
                    ]
                    .into_iter()
                    .filter(|(_, name)| tools.iter().any(|tool| tool.name == *name))
                    .collect::<BTreeMap<_, _>>();
                    Ok(json!({ "aliases": aliases, "primitiveToolsRemainAvailable": true }))
                }
                _ => Err(crate::RuntimeError::NotFound(
                    "Tool is not available".to_owned(),
                )),
            }
        }
    }
}

fn entry(tool: &Tool) -> Option<Entry<'_>> {
    let name = tool.name.as_ref();
    let permission = classification(name, &Map::new())?;
    let (phase, tags): (u8, &[&str]) = match name {
        "route_intent" | "execution_plan" => (8, &["router", "intent", "plan"]),
        "health" | "system_info" => (0, &["runtime", "diagnostic", "system"]),
        "window" => (0, &["desktop", "window", "หน้าต่าง"]),
        "input_event" => (0, &["desktop", "input", "keyboard", "mouse", "พิมพ์", "เมาส์"]),
        "accessibility" => (0, &["desktop", "ui", "accessibility", "element"]),
        "vision" | "vision_annotated_capture" => {
            (0, &["desktop", "image", "ocr", "capture", "หน้าจอ"])
        }
        "computer_use" | "ui_target_action" => (19, &["desktop", "ui", "click", "computer", "คลิก"]),
        "dry_run" => (10, &["permission", "preview", "plan"]),
        "import_graph" | "dependency_graph" | "module_graph" | "dependency_context" => {
            (0, &["workspace", "code", "graph", "imports", "dependency"])
        }
        "discover_tests" | "test_context" => (0, &["workspace", "test", "tests", "ทดสอบ"]),
        "symbol_search"
        | "symbol_context"
        | "trace_symbol"
        | "find_definition"
        | "find_references"
        | "call_hierarchy"
        | "find_implementations"
        | "type_search"
        | "context_ranking"
        | "context_expand"
        | "repo_map" => (0, &["workspace", "code", "symbol", "index"]),
        "permission_check" | "permission_profile" => (25, &["permission", "policy"]),
        "tool_schema_list" | "tool_schema_register" => (32, &["schema", "registry"]),
        "capabilities" => (33, &["capability", "discovery"]),
        "tool_search" => (33, &["tool", "search", "discovery"]),
        "tool_dynamic_filter" => (33, &["tool", "search", "router", "filter"]),
        "tool_describe" | "tool_categories" => (33, &["tool", "discovery"]),
        "tool_aliases" => (33, &["tool", "alias", "discovery"]),
        "tool_function_find" => (34, &["tool", "search"]),
        _ => (
            0,
            match name.split('_').next().unwrap_or_default() {
                "workspace" => &["workspace", "project"],
                "read" | "write" | "edit" => &["workspace", "file"],
                "list" | "restore" => &["workspace", "recovery", "file"],
                "search" => &["workspace", "file", "search"],
                "git" => &["workspace", "git"],
                "engineering" => &["engineering", "harness", "goal"],
                "browser" => &["browser", "web", "ui"],
                "office" => &["office", "workbook"],
                "wsl" => &["wsl", "process"],
                "codex" => &["codex", "delegation"],
                _ => &["goal", "continuation"],
            },
        ),
    };
    Some(Entry {
        name,
        description: tool.description.as_deref().unwrap_or_default(),
        permission: permission.label(),
        tags,
        phase,
        primitive: phase == 0,
        parallel_safe: permission == Permission::Read,
        delivery_state: if crate::optional_tools::provider(name).is_some()
            || super::desktop::handles(name)
        {
            "dependency_gated"
        } else {
            "operational"
        },
    })
}

fn categories(tools: &[Tool]) -> Vec<Value> {
    let mut counts = BTreeMap::new();
    for tool in tools.iter().filter_map(entry) {
        for tag in tool.tags {
            *counts.entry(tag).or_insert(0) += 1;
        }
    }
    counts
        .into_iter()
        .map(|(category, tools)| json!({ "category": category, "tools": tools }))
        .collect()
}

// Canonical digest of exactly the visible input schemas, ordered by tool name.
// No client cache observation is claimed. Each transport uses the same registry.
pub(super) fn catalog_digest(tools: &[Tool]) -> Result<String> {
    let mut schemas = Value::Object(
        tools
            .iter()
            .map(|tool| {
                (
                    tool.name.to_string(),
                    Value::Object(tool.input_schema.as_ref().clone()),
                )
            })
            .collect(),
    );
    schemas.sort_all_objects();
    Ok(hex::encode(Sha256::digest(
        serde_json::to_vec(&schemas).map_err(|_| crate::RuntimeError::Unavailable)?,
    )))
}

pub(super) fn schema_revision(catalog_sha256: &str) -> String {
    let short = catalog_sha256.get(..12).unwrap_or(catalog_sha256);
    format!("native-v6:{}:{short}", env!("CARGO_PKG_VERSION"))
}

fn describe(args: Describe, tools: &[Tool], context: &DiscoveryContext<'_>) -> Result<Value> {
    let name = args.name.or(args.tool);
    let resolved = name.as_deref();
    let Some(tool) = tools
        .iter()
        .find(|tool| Some(tool.name.as_ref()) == resolved)
    else {
        return Ok(json!({ "found": false, "name": name }));
    };
    let mut description = output(entry(tool))?;
    let mut schema = Value::Object(tool.input_schema.as_ref().clone());
    schema.sort_all_objects();
    let digest = hex::encode(Sha256::digest(
        serde_json::to_vec(&schema).map_err(|_| crate::RuntimeError::Unavailable)?,
    ));
    let catalog_sha = catalog_digest(tools)?;
    let revision = schema_revision(&catalog_sha);
    let publication = context.publication;
    let served_count = publication.map_or(0, |p| p.list_tools_served_count);
    let served_at = publication.and_then(|p| p.last_list_tools_served_at.as_deref());
    let matches_last_served = publication
        .and_then(|p| p.last_catalog_sha256.as_deref())
        .map(|last| last == catalog_sha);
    let observed = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(|_| crate::RuntimeError::Unavailable)?;
    description["found"] = json!(true);
    description["name"] = json!(name);
    description["schema"] = schema.clone();
    description["inputSchema"] = schema;
    description["authorizationUnchanged"] = json!(true);
    description["contractSource"] = json!("tool-registry");
    description["schemaDiagnostic"] = json!({
        "status": "available",
        "appVersion": env!("CARGO_PKG_VERSION"),
        "toolName": description["name"],
        "schemaSource": "lnwjud_tool_registry",
        "publicationTarget": "mcp.tools/list.inputSchema",
        "digestAlgorithm": "SHA-256",
        "digestFormatVersion": 1,
        "inputMode": "sdk_input",
        "transport": context.transport,
        "protocolVersion": context.protocol_version,
        "inputSchemaSha256": digest,
        "catalogInputSchemaSha256": catalog_sha,
        "schemaRevision": revision,
        "runtimeContract": "native-v6",
        "observedAt": observed,
        "fieldPresence": {
            "engineeringGateUpdates": description["inputSchema"]["properties"].get("engineeringGateUpdates").is_some(),
            "engineeringReviewFindings": description["inputSchema"]["properties"].get("engineeringReviewFindings").is_some(),
        },
        "publishedSchema": {
            "status": "available",
            "publicationTarget": "mcp.tools/list.inputSchema",
            "schemaRevision": revision,
            "inputSchemaSha256": digest,
            "catalogInputSchemaSha256": catalog_sha,
            "visibleTools": tools.len(),
            "listChangedSupported": true,
            "listToolsServedCount": served_count,
            "lastListToolsServedAt": served_at,
            "matchesLastServedCatalog": matches_last_served,
        },
        "connectorSchema": {
            "status": "unavailable",
            "digest": null,
            "reason": "The MCP server cannot inspect a schema cached by a remote client connector. Refresh or reconnect the connector and start a new chat to load the latest server-published revision.",
            "serverPublishedRevision": revision,
            "serverPublishedDigest": digest,
            "serverPublishedCatalogDigest": catalog_sha,
        },
    });
    let contract = output(tool)?;
    for key in ["annotations", "execution", "outputSchema"] {
        if let Some(value) = contract.get(key) {
            description[key] = value.clone();
        }
    }
    Ok(description)
}

fn list_schemas(tools: &[Tool], page: SchemaPage, context: &DiscoveryContext<'_>) -> Result<Value> {
    if page.limit.is_some_and(|n| !(1..=500).contains(&n)) {
        return Err(crate::RuntimeError::Input(
            "Choose a schema page limit from 1 through 500".into(),
        ));
    }
    let mut schemas = Vec::with_capacity(tools.len());
    for tool in tools {
        let Some(entry) = entry(tool) else { continue };
        if page.compact {
            schemas.push((
                entry.name,
                json!({"id":entry.name,"permissions":[entry.permission]}),
            ));
            continue;
        }
        let contract = output(tool)?;
        let mut schema = json!({
            "id": entry.name, "version": "1.0.0", "permissions": [entry.permission],
            "streamable": false, "parallelSafe": entry.parallel_safe,
            "source": "built_in", "schema": contract["inputSchema"], "inputSchema": contract["inputSchema"],
        });
        for key in ["annotations", "execution", "outputSchema"] {
            if let Some(value) = contract.get(key) {
                schema[key] = value.clone();
            }
        }
        schemas.push((entry.name, schema));
    }
    schemas.sort_unstable_by_key(|(name, _)| *name);
    let total = schemas.len();
    let limit = page.limit.unwrap_or(total);
    let end = page.offset.saturating_add(limit);
    let catalog_sha = catalog_digest(tools)?;
    let revision = schema_revision(&catalog_sha);
    let publication = context.publication;
    Ok(json!({
        "schemas": schemas.into_iter().skip(page.offset).take(limit).map(|(_, schema)| schema).collect::<Vec<_>>(),
        "compact":page.compact,"total":total,"offset":page.offset,"nextOffset":(end<total).then_some(end),
        "persistence": "memory_only",
        "appVersion": env!("CARGO_PKG_VERSION"),
        "runtimeContract": "native-v6",
        "digestAlgorithm": "SHA-256",
        "digestFormatVersion": 1,
        "catalogInputSchemaSha256": catalog_sha,
        "schemaRevision": revision,
        "listToolsServedCount": publication.map_or(0, |p| p.list_tools_served_count),
        "lastListToolsServedAt": publication.and_then(|p| p.last_list_tools_served_at.as_deref()),
    }))
}

fn search(args: Search, tools: &[Tool]) -> Result<Value> {
    let query = args.query.or(args.prompt).unwrap_or_default();
    if query.len() > 32768 {
        return Err(crate::RuntimeError::Limit(
            "The tool search query is too long".to_owned(),
        ));
    }
    let normalized = normalize(&query);
    let mut tokens: BTreeSet<_> = normalized.split_whitespace().collect();
    if tokens.contains("อ่าน") || tokens.contains("อ่านไฟล์") {
        tokens.insert("read");
    }
    if tokens.contains("ไฟล์") || tokens.contains("อ่านไฟล์") {
        tokens.insert("file");
    }
    let has_filename = query.split_whitespace().any(|word| {
        word.rsplit_once('.')
            .is_some_and(|(stem, extension)| !stem.is_empty() && !extension.is_empty())
    });
    let intent = route(&normalized);
    let limit = args.limit.or(args.top_k).unwrap_or(20).clamp(1, 100) as usize;
    let category = args.category.as_deref().map(str::to_lowercase);
    let mut ranked = Vec::new();
    for candidate in tools.iter().filter_map(entry) {
        if category
            .as_deref()
            .is_some_and(|category| !candidate.tags.contains(&category))
        {
            continue;
        }
        let name = normalize(candidate.name);
        let description = normalize(candidate.description);
        let words: BTreeSet<_> = name
            .split_whitespace()
            .chain(description.split_whitespace())
            .chain(candidate.tags.iter().copied())
            .collect();
        let matched = tokens.intersection(&words).count();
        let exact = !normalized.is_empty() && normalized == name;
        let prefix = !normalized.is_empty() && name.starts_with(&normalized);
        // A filename supplies the object in "read note.txt". Keep it out of
        // description matches so unrelated tools mentioning files get no boost.
        let named_operation = name
            .split_whitespace()
            .all(|word| tokens.contains(word) || (word == "file" && has_filename));
        let score = matched
            + 25 * usize::from(exact)
            + 5 * usize::from(prefix)
            + 5 * usize::from(named_operation);
        if normalized.is_empty() || score > 0 {
            ranked.push((candidate, score, matched, exact, prefix, named_operation));
        }
    }
    ranked.sort_unstable_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.0.primitive.cmp(&a.0.primitive))
            .then_with(|| a.0.name.cmp(b.0.name))
    });
    let total = ranked.len();
    ranked.truncate(limit);
    let mut matches = Vec::with_capacity(ranked.len());
    let mut candidates = Vec::with_capacity(ranked.len());
    for (entry, score, matched, exact, prefix, named_operation) in ranked {
        let mut reasons = Vec::new();
        if exact {
            reasons.push("exact_name");
        }
        if prefix {
            reasons.push("name_prefix");
        }
        if named_operation {
            reasons.push("named_operation");
        }
        if matched > 0 {
            reasons.push("query_token_match");
        }
        candidates.push(json!({
            "name": entry.name, "score": score, "reasonCodes": reasons, "permission": entry.permission,
            "permissionMetadata": {
                "permission": entry.permission, "authorization": "not_granted_by_ranking",
                "destructiveHint": entry.permission == Permission::Dangerous.label(),
            },
            "rankingSignals": { "queryTokenMatches": matched, "exactName": exact,
                "namePrefix": prefix, "namedOperation": named_operation },
            "source": if entry.primitive { "primitive" } else { "upgrade" },
            "tags": entry.tags, "phase": entry.phase,
        }));
        matches.push(entry);
    }
    let requested = args
        .reranker
        .or(args.model)
        .unwrap_or_else(|| "deterministic".to_owned());
    let (disposition, fallback) = match requested.to_lowercase().as_str() {
        "deterministic" => ("deterministic", None),
        "local" => ("unavailable", Some("local_model_not_configured")),
        _ => ("unsupported", Some("unsupported_reranker")),
    };
    let mut result = json!({
        "query": query, "matches": matches, "totalMatches": total, "limit": limit,
        "rankedCandidates": candidates, "selectedModel": "deterministic",
        "reranker": {
            "requested": requested, "disposition": disposition, "localExecutionPerformed": false,
            "deterministicFallbackApplied": fallback.is_some(),
        },
        "primitiveToolsRemainAvailable": true,
        "authorizationUnchanged": true,
        "route": intent.name,
    });
    if let Some(reason) = fallback {
        result["fallbackReason"] = json!(reason);
    }
    Ok(result)
}

struct Intent {
    name: &'static str,
    domain: &'static str,
    confidence: &'static str,
    reasons: Vec<String>,
}

fn route(normalized: &str) -> Intent {
    let text = format!(" {normalized} ");
    let rules = [
        (
            "debug",
            "desktop/mcp/logging",
            "high",
            &[
                "live log",
                "mcp activity",
                "tunnel",
                "stdio",
                "connect",
                "debug",
                "wsl",
                "timeout",
                "crash",
            ][..],
        ),
        (
            "test",
            "project/tests",
            "high",
            &["test", "vitest", "jest", "playwright", "pytest"][..],
        ),
        (
            "review",
            "git/code",
            "high",
            &["review", "diff", "pull request", "changed"][..],
        ),
        (
            "frontend",
            "browser/ui",
            "medium",
            &["browser", "ui", "button", "dom", "screenshot"][..],
        ),
        (
            "release",
            "git/release",
            "medium",
            &["release", "tag", "publish", "deploy"][..],
        ),
        (
            "test",
            "project/tests",
            "high",
            &[
                "tests",
                "ทดสอบ",
                "ทดสอบโปรเจกต์",
                "รันทดสอบ",
                "รันทดสอบโปรเจกต์",
                "รันเทส",
                "รันเทสต์",
            ][..],
        ),
    ];
    let mut selected = Intent {
        name: "workspace",
        domain: "workspace/code",
        confidence: "medium",
        reasons: vec!["fallback:workspace".to_owned()],
    };
    let mut high_score = 0;
    for (name, domain, confidence, terms) in rules {
        let matches: Vec<_> = terms
            .iter()
            .filter(|term| {
                if **term == "test" {
                    // "Test workspace" is an action. In "read a file in the test
                    // workspace" the same word only describes the workspace.
                    return text.match_indices(" test ").any(|(offset, _)| {
                        offset == 0 || !text[offset..].starts_with(" test workspace ")
                    });
                }
                text.contains(&format!(" {term} "))
            })
            .collect();
        if matches.len() > high_score {
            high_score = matches.len();
            let reasons = matches
                .into_iter()
                .map(|term| {
                    let label = match *term {
                        "live log" => "live-logs",
                        "mcp activity" => "mcp",
                        "pull request" => "pull-request",
                        other => other,
                    };
                    format!("keyword:{label}")
                })
                .collect();
            selected = Intent {
                name,
                domain,
                confidence,
                reasons,
            };
        }
    }
    selected
}

fn normalize(value: &str) -> String {
    value
        .split(|c: char| {
            !c.is_alphanumeric()
                && !matches!(c, '\u{e31}' | '\u{e34}'..='\u{e3a}' | '\u{e47}'..='\u{e4e}')
        })
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_named_file_operations_above_incidental_description_matches() -> Result<()> {
        let tools: Vec<_> = super::super::catalog()
            .iter()
            .map(|contract| contract.published.clone())
            .collect();
        for (query, expected) in [
            ("read note.txt", "read_file"),
            ("read note.txt in local test workspace", "read_file"),
            ("please read src/app.ts", "read_file"),
            ("อ่านไฟล์ ตัวอย่าง.md", "read_file"),
            ("อ่าน README.md", "read_file"),
            ("edit docs/changes.md", "edit_file"),
            ("read_files", "read_files"),
            ("read_file_page_continue", "read_file_page_continue"),
        ] {
            let result = invoke(
                "tool_dynamic_filter",
                serde_json::from_value(json!({"query": query, "limit": 1})).unwrap(),
                &tools,
                &DiscoveryContext::default(),
            )?;
            assert_eq!(result["matches"][0]["name"], expected, "{query}");
            let first = &result["rankedCandidates"][0];
            assert_eq!(first["name"], expected, "{query}");
            assert_eq!(
                first["permissionMetadata"]["authorization"],
                "not_granted_by_ranking"
            );
            assert_eq!(result["authorizationUnchanged"], true);
        }
        Ok(())
    }

    #[test]
    fn routes_project_test_requests() {
        for prompt in [
            "Run project tests",
            "Run the tests!",
            "Test the project",
            "Test workspace",
            "Run vitest in the test workspace",
            "ทดสอบโปรเจกต์",
            "รันทดสอบโปรเจกต์",
            "รันเทสต์",
        ] {
            let intent = route(&normalize(prompt));
            assert_eq!(intent.name, "test", "{prompt}");
            assert_eq!(intent.domain, "project/tests");
            assert_eq!(intent.confidence, "high");
            assert!(!intent.reasons.is_empty());
        }
    }

    #[test]
    fn distinguishes_test_requests_from_context_and_other_actions() {
        for (prompt, expected) in [
            ("read note.txt in local test workspace", "workspace"),
            ("open the latest contest results", "workspace"),
            ("เปิดไฟล์ทดสอบ", "workspace"),
            ("Review the tests", "review"),
            ("Publish release after tests", "release"),
            ("debug tests", "debug"),
        ] {
            assert_eq!(route(&normalize(prompt)).name, expected, "{prompt}");
        }
    }
}
