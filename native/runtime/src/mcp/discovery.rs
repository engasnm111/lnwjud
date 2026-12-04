use std::collections::{BTreeMap, BTreeSet};

use rmcp::model::Tool;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use super::{
    Empty, decode, output,
    policy::{Permission, classification},
    schema_tool,
};
use crate::Result;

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

pub(super) fn tools() -> [Tool; 9] {
    [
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
        schema_tool::<Empty>(
            "tool_schema_list",
            "List the input schemas of available tools.",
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

pub(super) fn invoke(name: &str, arguments: Map<String, Value>, tools: &[Tool]) -> Result<Value> {
    match name {
        "tool_search" | "tool_dynamic_filter" | "tool_function_find" => {
            search(decode(arguments)?, tools)
        }
        "tool_describe" => describe(decode(arguments)?, tools),
        "route_intent" => {
            let args: Prompt = decode(arguments)?;
            let intent = route(&normalize(
                args.prompt.or(args.query).as_deref().unwrap_or_default(),
            ));
            Ok(json!({
                "route": intent.name, "domain": intent.domain, "confidence": intent.confidence,
                "selectedModel": "deterministic", "reasonCodes": intent.reasons,
                "authorizationUnchanged": true,
            }))
        }
        _ => {
            let _: Empty = decode(arguments)?;
            match name {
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
                "tool_schema_list" => list_schemas(tools),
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
        "route_intent" => (8, &["router", "intent"]),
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
        delivery_state: if crate::optional_tools::provider(name).is_some() {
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

fn describe(args: Describe, tools: &[Tool]) -> Result<Value> {
    let name = args.name.or(args.tool);
    let resolved = name.as_deref().map(|name| {
        if name == "read_many_files" {
            "read_files"
        } else {
            name
        }
    });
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
        "transport": null,
        "protocolVersion": null,
        "inputSchemaSha256": digest,
        "observedAt": observed,
        "fieldPresence": {
            "engineeringGateUpdates": description["inputSchema"]["properties"].get("engineeringGateUpdates").is_some(),
            "engineeringReviewFindings": description["inputSchema"]["properties"].get("engineeringReviewFindings").is_some(),
        },
        "connectorSchema": { "status": "unavailable", "digest": null },
    });
    let contract = output(tool)?;
    for key in ["annotations", "execution", "outputSchema"] {
        if let Some(value) = contract.get(key) {
            description[key] = value.clone();
        }
    }
    Ok(description)
}

fn list_schemas(tools: &[Tool]) -> Result<Value> {
    let mut schemas = Vec::with_capacity(tools.len());
    for tool in tools {
        let Some(entry) = entry(tool) else { continue };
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
    Ok(json!({
        "schemas": schemas.into_iter().map(|(_, schema)| schema).collect::<Vec<_>>(),
        "persistence": "memory_only",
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
    let tokens: BTreeSet<_> = normalized.split_whitespace().collect();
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
        let score = matched + 25 * usize::from(exact) + 5 * usize::from(prefix);
        if normalized.is_empty() || score > 0 {
            ranked.push((candidate, score, matched, exact, prefix));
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
    for (entry, score, matched, exact, prefix) in ranked {
        let mut reasons = Vec::new();
        if exact {
            reasons.push("exact_name");
        }
        if prefix {
            reasons.push("name_prefix");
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
            "rankingSignals": { "queryTokenMatches": matched, "exactName": exact, "namePrefix": prefix },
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
            .filter(|term| text.contains(&format!(" {term} ")))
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
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}
