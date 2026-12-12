use crate::mcp::ToolContract;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{apply, checked_workspace, index, read_tool};
use crate::{Result, RuntimeError, files::WorkspaceFiles, store::Store};

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SymbolRequest {
    #[schemars(length(min = 1, max = 128))]
    workspace_id: Option<String>,
    #[schemars(length(max = 32768))]
    query: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RepoMapRequest {
    #[schemars(length(min = 1, max = 128))]
    workspace_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExpansionRequest {
    #[schemars(length(min = 1, max = 128))]
    workspace_id: Option<String>,
    path: Option<String>,
    symbol: Option<String>,
}

pub(super) fn tools() -> Vec<ToolContract> {
    vec![
        read_tool::<SymbolRequest>(
            "symbol_search",
            "Search indexed workspace symbols and paths.",
        ),
        read_tool::<SymbolRequest>(
            "find_definition",
            "Find indexed candidate definition files.",
        ),
        read_tool::<SymbolRequest>(
            "find_references",
            "Find indexed candidate reference files and imports.",
        ),
        read_tool::<SymbolRequest>(
            "find_implementations",
            "Find indexed candidate implementation files.",
        ),
        read_tool::<SymbolRequest>(
            "call_hierarchy",
            "Inspect indexed function and import metadata for a symbol.",
        ),
        read_tool::<SymbolRequest>("type_search", "Search indexed type and interface metadata."),
        read_tool::<RepoMapRequest>(
            "repo_map",
            "Read the workspace's persisted inventory and language classifications.",
        ),
        read_tool::<ExpansionRequest>(
            "context_expand",
            "Read related import and export metadata from the workspace index.",
        ),
        read_tool::<ExpansionRequest>(
            "dependency_context",
            "Read indexed import and export metadata around a path or symbol.",
        ),
    ]
}

pub(super) fn invoke(
    name: &str,
    arguments: &Map<String, Value>,
    files: &WorkspaceFiles,
    store: &Store,
) -> Option<Result<Value>> {
    match name {
        "symbol_search"
        | "find_definition"
        | "find_references"
        | "find_implementations"
        | "call_hierarchy"
        | "type_search" => Some(apply::<SymbolRequest>(name, arguments, |request| {
            let Some(id) = request.workspace_id.as_deref() else {
                return Ok(workspace_needed(name));
            };
            checked_workspace(files, Some(id))?;
            let query = checked_query(request.query.as_deref())?;
            let snapshot = index::load(files, store)?;
            let needle = query.to_lowercase();
            let limit = request.limit.unwrap_or(50).min(500);
            let mut candidates = entries(snapshot.as_ref(), &needle);
            let matches: Vec<_> = candidates.by_ref().take(limit).map(|entry| json!({
                "path": entry.relative_path, "symbols": entry.source.symbols, "functions": entry.source.functions,
                "classes": entry.source.classes, "interfaces": entry.source.interfaces,
                "imports": entry.source.imports, "exports": entry.source.exports, "isTest": entry.is_test,
            })).collect();
            Ok(json!({
                "tool": name, "query": query, "indexed": snapshot.is_some(),
                "matches": matches, "lowerRankedResultsRemainAvailable": candidates.next().is_some(),
            }))
        })),
        "repo_map" => Some(apply::<RepoMapRequest>(name, arguments, |request| {
            let Some(id) = request.workspace_id.as_deref() else {
                return Ok(
                    json!({"workspaceId": Value::Null, "entries": [], "indexed": false, "traversable": true}),
                );
            };
            checked_workspace(files, Some(id))?;
            let snapshot = index::load(files, store)?;
            let mut counts = std::collections::BTreeMap::<&str, usize>::new();
            let entries: Vec<_> = entries(snapshot.as_ref(), "").map(|entry| {
                let kind = match entry.kind {
                    index::EntryKind::File => "file",
                    index::EntryKind::Directory => "directory",
                    index::EntryKind::Symlink => "symlink",
                };
                *counts.entry(kind).or_default() += 1;
                json!({"path": entry.relative_path, "kind": kind, "language": entry.language, "isTest": entry.is_test})
            }).collect();
            Ok(json!({
                "workspaceId": files.workspace().id, "indexed": snapshot.is_some(),
                "traversable": true, "counts": counts, "entries": entries,
            }))
        })),
        "context_expand" | "dependency_context" => {
            Some(apply::<ExpansionRequest>(name, arguments, |request| {
                let Some(id) = request.workspace_id.as_deref() else {
                    return Ok(workspace_needed(name));
                };
                checked_workspace(files, Some(id))?;
                let query = checked_query(request.path.as_deref().or(request.symbol.as_deref()))?;
                let snapshot = index::load(files, store)?;
                let needle = query.to_lowercase();
                let references: Vec<_> = entries(snapshot.as_ref(), &needle).take(100).map(|entry| json!({
                "path": entry.relative_path, "imports": entry.source.imports, "exports": entry.source.exports,
                "tests": entry.is_test,
            })).collect();
                Ok(json!({
                    "workspaceId": files.workspace().id, "query": query, "references": references,
                    "optional": true, "continuationAvailable": false,
                }))
            }))
        }
        _ => None,
    }
}

fn entries<'a>(
    snapshot: Option<&'a index::Snapshot>,
    needle: &'a str,
) -> impl Iterator<Item = &'a index::Entry> {
    snapshot
        .into_iter()
        .flat_map(|snapshot| &snapshot.entries)
        .filter(move |entry| {
            entry.relative_path.to_lowercase().contains(needle)
                || entry
                    .source
                    .symbols
                    .iter()
                    .any(|symbol| symbol.to_lowercase().contains(needle))
        })
}

fn checked_query(query: Option<&str>) -> Result<&str> {
    let query = query.unwrap_or_default().trim();
    if query.encode_utf16().count() > 32_768 {
        return Err(RuntimeError::Input(
            "The symbol query is too long".to_owned(),
        ));
    }
    Ok(query)
}

fn workspace_needed(name: &str) -> Value {
    json!({
        "tool": name, "status": "needs_setup", "available": false,
        "ready": false, "executed": false, "requirements": ["registered workspace"],
    })
}
