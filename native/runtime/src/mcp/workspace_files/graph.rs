//! Queries over a saved workspace index. Never open or resolve paths outside it.
use super::{
    apply, checked_workspace,
    index::{self, Entry, EntryKind},
    read_tool,
};
use crate::{Result, RuntimeError, files::WorkspaceFiles, mcp::ToolContract, store::Store};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    workspace_id: Option<String>,
    path: Option<String>,
    query: Option<String>,
    symbol: Option<String>,
    #[schemars(range(min = 1, max = 8))]
    depth: Option<u8>,
    #[schemars(range(min = 1, max = 500))]
    limit: Option<usize>,
    offset: Option<usize>,
}

const TOOLS: &[(&str, &str)] = &[
    (
        "import_graph",
        "Show indexed imports for a path, including unresolved package specifiers.",
    ),
    (
        "dependency_graph",
        "Walk reverse imports from a path to its dependents with minimum hop distances.",
    ),
    (
        "module_graph",
        "Group indexed imports by top-level directory and count internal and cross-directory edges.",
    ),
    (
        "trace_symbol",
        "Trace an indexed symbol to its declaring files and candidate consumers via import edges.",
    ),
    (
        "discover_tests",
        "List indexed test files filtered by path or query, without executing them.",
    ),
    (
        "test_context",
        "Find indexed tests depending on a path or symbol, including indirect imports.",
    ),
    (
        "symbol_context",
        "Inspect matching declarations, exports, functions and types by symbol or query.",
    ),
    (
        "context_ranking",
        "Rank workspace files by exact symbol, file name, import or text matches with reasons.",
    ),
];
pub(super) fn tools() -> impl Iterator<Item = ToolContract> {
    TOOLS
        .iter()
        .map(|&(name, description)| read_tool::<Request>(name, description))
}
pub(super) fn invoke(
    name: &str,
    args: &Map<String, Value>,
    files: &WorkspaceFiles,
    store: &Store,
) -> Option<Result<Value>> {
    if !TOOLS.iter().any(|(n, _)| *n == name) {
        return None;
    }
    Some(apply::<Request>(name, args, |req| {
        checked_workspace(files, req.workspace_id.as_deref())?;
        let Some(snapshot) = index::load(files, store)? else {
            return Ok(
                json!({"indexed":false,"executed":false,"status":"needs_setup","requirements":["workspace_index"]}),
            );
        };
        let mut result = query(name, &req, &snapshot.entries)?;
        result["indexed"] = json!(true);
        result["indexTruncated"] = json!(snapshot.truncated);
        result["source"] = json!("workspace_index");
        result["workspaceId"] = json!(files.workspace().id);
        Ok(result)
    }))
}

type Files<'a> = BTreeMap<&'a str, &'a Entry>;
fn module(path: &str) -> &str {
    path.split_once('/').map_or(".", |(first, _)| first)
}

// Keep bare package names unresolved. A similarly named local file is not a
// substitute for a package. Accept .js imports of TypeScript source.
fn resolve<'a>(files: &Files<'a>, from: &str, spec: &str) -> Option<&'a str> {
    if !spec.starts_with("./") && !spec.starts_with("../") {
        return None;
    }
    let mut parts: Vec<_> = from.split('/').collect();
    parts.pop();
    for part in spec.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    let path = parts.join("/");
    if let Some((&found, _)) = files.get_key_value(path.as_str()) {
        return Some(found);
    }
    let base = path.strip_suffix(".js").unwrap_or(&path);
    for suffix in [
        ".ts",
        ".tsx",
        ".js",
        ".jsx",
        ".mjs",
        ".cjs",
        ".mts",
        ".cts",
        "/index.ts",
        "/index.tsx",
        "/index.js",
        "/index.jsx",
    ] {
        if let Some((&found, _)) = files.get_key_value(format!("{base}{suffix}").as_str()) {
            return Some(found);
        }
    }
    None
}

fn walk<'a>(
    seeds: &[&'a str],
    incoming: &BTreeMap<&'a str, Vec<&'a str>>,
    depth: u8,
) -> Vec<(&'a str, u8)> {
    let mut seen: BTreeSet<_> = seeds.iter().copied().collect();
    let mut queue: VecDeque<_> = seen.iter().map(|&p| (p, 0)).collect();
    let mut out = vec![];
    while let Some((path, d)) = queue.pop_front() {
        if d >= depth {
            continue;
        }
        for &consumer in incoming.get(path).into_iter().flatten() {
            if seen.insert(consumer) {
                out.push((consumer, d + 1));
                queue.push_back((consumer, d + 1));
            }
        }
    }
    out
}
fn page<T: serde::Serialize>(key: &str, values: Vec<T>, req: &Request) -> Value {
    let total = values.len();
    let offset = req.offset.unwrap_or(0).min(total);
    let end = offset.saturating_add(req.limit.unwrap_or(100)).min(total);
    json!({(key):&values[offset..end],"total":total,"nextOffset":(end<total).then_some(end)})
}

fn query(name: &str, req: &Request, entries: &[Entry]) -> Result<Value> {
    let depth = req.depth.unwrap_or(4);
    let path = req.path.as_deref().unwrap_or("").replace('\\', "/");
    let needle = req
        .symbol
        .as_deref()
        .or(req.query.as_deref())
        .unwrap_or("")
        .trim();
    if req.limit.is_some_and(|n| !(1..=500).contains(&n))
        || !(1..=8).contains(&depth)
        || needle.len() > 4096
        || path.len() > 4096
    {
        return Err(RuntimeError::Input("Invalid index query bounds".into()));
    }
    let files: Files = entries
        .iter()
        .filter(|e| matches!(e.kind, EntryKind::File))
        .map(|e| (e.relative_path.as_str(), e))
        .collect();
    if name == "discover_tests" {
        let q = needle.to_lowercase();
        let tests = files
            .values()
            .filter(|e| {
                e.is_test
                    && e.relative_path.starts_with(&path)
                    && e.relative_path.to_lowercase().contains(&q)
            })
            .map(|e| json!({"path":e.relative_path,"language":e.language}))
            .collect();
        return Ok(page("tests", tests, req));
    }
    if matches!(name, "symbol_context" | "context_ranking") {
        let q = needle.to_lowercase();
        if q.is_empty() {
            return Err(RuntimeError::Input("Supply a symbol or query".into()));
        }
        let mut results = vec![];
        for (&p, e) in &files {
            let src = &e.source;
            let exact = |s: &String| s.eq_ignore_ascii_case(needle);
            let (score, reason) = if src.symbols.iter().any(exact) {
                (100, "symbol")
            } else if src.symbols.iter().any(|s| s.to_lowercase().contains(&q)) {
                (70, "partial_symbol")
            } else if name == "symbol_context" {
                continue;
            } else if p
                .rsplit('/')
                .next()
                .unwrap_or(p)
                .split('.')
                .next()
                .is_some_and(|part| part.eq_ignore_ascii_case(needle))
            {
                (80, "filename")
            } else if src.imports.iter().any(|s| s.to_lowercase().contains(&q)) {
                (40, "import")
            } else if p.to_lowercase().contains(&q) {
                (20, "path")
            } else {
                continue;
            };
            results.push((
                std::cmp::Reverse(score),
                p,
                reason,
                src.exports.iter().any(exact),
            ));
        }
        results.sort_unstable();
        let mut out=page("matches",results.into_iter().map(|(score,p,reason,exported)|json!({
            "path":p,"score":score.0,"reason":reason,"exported":exported,
            "symbols":files[p].source.symbols.iter().filter(|s|s.to_lowercase().contains(&q)).take(40).collect::<Vec<_>>()
        })).collect(),req);
        out["lowerRankedResultsRemainAvailable"] = json!(!out["nextOffset"].is_null());
        return Ok(out);
    }
    let seeds: Vec<_> = if name == "trace_symbol" || (name == "test_context" && path.is_empty()) {
        if needle.is_empty() {
            return Err(RuntimeError::Input("Supply a symbol or path".into()));
        }
        files
            .iter()
            .filter_map(|(&p, e)| e.source.symbols.iter().any(|s| s == needle).then_some(p))
            .collect()
    } else if path.is_empty() && name == "module_graph" {
        vec![]
    } else {
        vec![
            *files
                .get_key_value(path.as_str())
                .ok_or_else(|| RuntimeError::Input("Expected an indexed file path".into()))?
                .0,
        ]
    };
    if name == "import_graph" {
        let from = seeds[0];
        return Ok(page(
            "edges",
            files[from]
                .source
                .imports
                .iter()
                .map(|spec| json!({"from":from,"specifier":spec,"to":resolve(&files,from,spec)}))
                .collect(),
            req,
        ));
    }
    let mut incoming = BTreeMap::<&str, Vec<&str>>::new();
    let mut modules = BTreeMap::<&str, (usize, BTreeMap<&str, usize>, usize)>::new();
    for (&p, entry) in &files {
        if name == "module_graph" && !path.is_empty() && module(p) != module(&path) {
            continue;
        }
        let m = modules.entry(module(p)).or_default();
        for spec in &entry.source.imports {
            if let Some(to) = resolve(&files, p, spec) {
                incoming.entry(to).or_default().push(p);
                if module(to) == module(p) {
                    m.0 += 1
                } else {
                    *m.1.entry(module(to)).or_default() += 1;
                }
            } else {
                m.2 += 1;
            }
        }
    }
    if name == "module_graph" {
        return Ok(page("modules",modules.into_iter().map(|(key,(internal,outgoing,unresolved))|json!({"module":key,"internalImports":internal,"outgoing":outgoing,"unresolved":unresolved})).collect(),req));
    }
    let mut related = walk(&seeds, &incoming, depth);
    if name == "test_context" {
        related.retain(|(p, _)| files[p].is_test);
    }
    let key = match name {
        "trace_symbol" => "consumers",
        "test_context" => "tests",
        _ => "dependents",
    };
    let mut out = page(
        key,
        related
            .into_iter()
            .map(|(p, d)| json!({"path":p,"depth":d}))
            .collect(),
        req,
    );
    if name == "trace_symbol" {
        out["definitions"] = json!(
            seeds
                .iter()
                .take(500)
                .map(|p| json!({"path":p}))
                .collect::<Vec<_>>()
        );
        out["definitionsTruncated"] = json!(seeds.len() > 500);
    }
    out["resolution"] = json!("indexed relative imports only");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cycles_do_not_repeat_nodes_or_hide_shorter_routes() {
        let graph = BTreeMap::from([
            ("a", vec!["b", "c"]),
            ("b", vec!["c", "d"]),
            ("c", vec!["a"]),
        ]);
        assert_eq!(walk(&["a"], &graph, 2), vec![("b", 1), ("c", 1), ("d", 2)]);
        assert_eq!(walk(&["a"], &graph, 1), vec![("b", 1), ("c", 1)]);
    }
}
