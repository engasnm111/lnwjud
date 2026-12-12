use crate::mcp::ToolContract;
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{
    WorkspaceRequest, apply, checked_workspace, decode, index, output, project, read_file,
    read_tool, workspace_info,
};
use crate::{
    Result, RuntimeError,
    files::{WorkspaceFiles, read_io_error, secret_path},
    git,
    search::{FileSearch, Match, TextSearch, search_files, search_text},
    store::Store,
    workspace_tree::{TreeRequest, tree},
};

const MAX_PAGE: usize = 500;
const MAX_REPLY_BYTES: usize = 2 * 1024 * 1024;
const MAX_STATE_BYTES: usize = 16 * 1024 * 1024;
const MAX_CURSORS: usize = 32;
const TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Copy, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Intent {
    #[default]
    Auto,
    Debug,
    Implement,
    Review,
    Trace,
    Explore,
}

#[derive(Clone, Copy, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Mode {
    #[default]
    Optimized,
    Full,
    Exhaustive,
}

impl Mode {
    fn defaults(self) -> (usize, usize, usize) {
        match self {
            Self::Optimized => (100, 12, 1),
            Self::Full => (300, 50, 2),
            Self::Exhaustive => (500, 200, 4),
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ContextRequest {
    #[schemars(length(min = 1, max = 32768))]
    query: String,
    #[schemars(length(min = 1, max = 128))]
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 4096))]
    path: Option<PathBuf>,
    #[serde(default)]
    intent: Intent,
    #[serde(default)]
    mode: Mode,
    #[serde(default)]
    include_ignored: bool,
    #[schemars(range(min = 1024, max = 8388608))]
    response_target_bytes: Option<usize>,
    #[schemars(range(min = 1, max = 500))]
    page_size: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ScanRequest {
    #[schemars(length(min = 1, max = 128))]
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 4096))]
    path: Option<PathBuf>,
    #[schemars(length(max = 1024))]
    glob: Option<String>,
    #[serde(default = "explicit_scan")]
    include_ignored: bool,
    #[schemars(range(min = 1, max = 500))]
    page_size: Option<usize>,
}

fn explicit_scan() -> bool {
    true
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ContinueRequest {
    #[schemars(length(min = 1, max = 128))]
    continuation_token: String,
    #[schemars(range(min = 1, max = 500))]
    page_size: Option<usize>,
}

#[derive(Default)]
struct Candidate {
    path: String,
    matched: Vec<Match>,
    score: usize,
    in_inventory: bool,
    changed: bool,
}

impl Candidate {
    fn git_relevance(&self) -> &'static str {
        if self.changed {
            "changed"
        } else if !self.matched.is_empty() {
            "related"
        } else {
            "none"
        }
    }

    fn test_relevance(&self) -> &'static str {
        if index::is_test_path(&self.path) {
            "test"
        } else if Path::new(&self.path)
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|extension| {
                matches!(
                    extension.to_ascii_lowercase().as_str(),
                    "ts" | "tsx"
                        | "mts"
                        | "cts"
                        | "js"
                        | "jsx"
                        | "mjs"
                        | "cjs"
                        | "py"
                        | "go"
                        | "rs"
                        | "java"
                        | "cs"
                )
            })
        {
            "source"
        } else {
            "unknown"
        }
    }

    fn reasons(&self) -> String {
        let mut reasons = Vec::new();
        if !self.matched.is_empty() {
            reasons.push("text match");
        }
        if self.in_inventory {
            reasons.push("filename match or workspace inventory");
        }
        match self.git_relevance() {
            "changed" => reasons.push("changed in Git"),
            "related" => reasons.push("Git-related path"),
            _ => (),
        }
        if self.test_relevance() == "test" {
            reasons.push("test relevance");
        }
        reasons.join("; ")
    }
}

struct ContextPage {
    candidates: VecDeque<Candidate>,
    mode: Mode,
    include_ignored: bool,
    page_size: usize,
    target_bytes: usize,
    scanned_files: usize,
    total_matches: usize,
    search_truncated: bool,
    observations: Vec<Value>,
}

struct ScanPage {
    paths: VecDeque<String>,
    page_size: usize,
    scanned_files: usize,
    search_truncated: bool,
    observations: Vec<Value>,
}

enum Page {
    Context(ContextPage),
    Scan(ScanPage),
}

impl Page {
    fn is_scan(&self) -> bool {
        matches!(self, Self::Scan(_))
    }

    fn bytes(&self) -> usize {
        match self {
            Self::Context(page) => page
                .candidates
                .iter()
                .map(|candidate| {
                    candidate.path.len()
                        + candidate
                            .matched
                            .iter()
                            .map(|hit| hit.path.len() + hit.text.len())
                            .sum::<usize>()
                })
                .sum(),
            Self::Scan(page) => page.paths.iter().map(String::len).sum(),
        }
    }
}

struct Cursor {
    token: Uuid,
    profile: PathBuf,
    workspace: String,
    session: String,
    expires: Instant,
    page: Page,
}

pub(super) fn tools() -> Vec<ToolContract> {
    vec![
        read_tool::<ContextRequest>(
            "workspace_context",
            "Collect ranked workspace search evidence, snippets and symbols.",
        ),
        read_tool::<ContinueRequest>(
            "workspace_context_continue",
            "Continue a scoped workspace context page.",
        ),
        read_tool::<ScanRequest>(
            "workspace_full_scan",
            "Enumerate bounded workspace file paths with explicit completeness.",
        ),
        read_tool::<ContinueRequest>(
            "workspace_full_scan_continue",
            "Continue a scoped workspace file inventory.",
        ),
        read_tool::<WorkspaceRequest>(
            "workspace_snapshot",
            "Read workspace registration and observed project metadata.",
        ),
    ]
}

pub(super) fn invoke(
    name: &str,
    arguments: &Map<String, Value>,
    files: &WorkspaceFiles,
    store: &Store,
    session: &str,
) -> Option<Result<Value>> {
    let result = match name {
        "workspace_context" => apply::<ContextRequest>(name, arguments, |request| {
            checked_workspace(files, request.workspace_id.as_deref())?;
            let page = prepare_context(files, request)?;
            context_page(files, store, session, page)
        }),
        "workspace_full_scan" => apply::<ScanRequest>(name, arguments, |request| {
            checked_workspace(files, request.workspace_id.as_deref())?;
            let page = prepare_scan(files, request)?;
            scan_page(files, store, session, page)
        }),
        "workspace_context_continue" | "workspace_full_scan_continue" => {
            apply::<ContinueRequest>(name, arguments, |request| {
                let workspace = &files.workspace().id;
                let scan = name == "workspace_full_scan_continue";
                let page = consume(store, workspace, session, &request.continuation_token, scan)?;
                match page {
                    Page::Context(mut page) => {
                        page.page_size = page_size(request.page_size, page.page_size)?;
                        context_page(files, store, session, page)
                    }
                    Page::Scan(mut page) => {
                        page.page_size = page_size(request.page_size, page.page_size)?;
                        scan_page(files, store, session, page)
                    }
                }
            })
        }
        "workspace_snapshot" => apply::<WorkspaceRequest>(name, arguments, |request| {
            checked_workspace(files, Some(&request.workspace_id))?;
            snapshot(files)
        }),
        _ => return None,
    };
    Some(result)
}

fn scope(files: &WorkspaceFiles, path: Option<&Path>) -> Result<(PathBuf, PathBuf)> {
    let requested = path
        .and_then(Path::to_str)
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let relative = files.read_input_path(Path::new(requested.unwrap_or(".")), true)?;
    let canonical = files.canonical_read_path(&relative)?;
    let metadata = files
        .directory()
        .metadata(&canonical)
        .map_err(read_io_error)?;
    let base = if metadata.is_file() {
        canonical.parent().unwrap_or(Path::new("")).to_owned()
    } else {
        canonical.clone()
    };
    Ok((canonical, base))
}

fn workspace_path(base: &Path, path: &str) -> String {
    base.join(path)
        .components()
        .filter_map(|part| match part {
            std::path::Component::Normal(name) => Some(name.to_string_lossy()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn prepare_context(files: &WorkspaceFiles, request: ContextRequest) -> Result<ContextPage> {
    let query = request.query.trim();
    if query.is_empty() || query.encode_utf16().count() > 32_768 {
        return Err(RuntimeError::Input("Invalid context query".to_owned()));
    }
    let (limit, default_size, _) = request.mode.defaults();
    let page_size = page_size(request.page_size, default_size)?;
    let target_bytes = request.response_target_bytes.unwrap_or(256 * 1024);
    if !(1024..=8 * 1024 * 1024).contains(&target_bytes) {
        return Err(RuntimeError::Input(
            "Invalid context response byte target".to_owned(),
        ));
    }
    let (root, base) = scope(files, request.path.as_deref())?;
    let id = &files.workspace().id;
    let include_ignored = request.include_ignored;
    let mut candidates = BTreeMap::<String, Candidate>::new();
    let mut observations = Vec::new();
    let mut total_matches = 0;
    let mut scanned_files = 0;
    let mut search_truncated = false;

    match search_text(
        files,
        TextSearch {
            workspace_id: None,
            path: Some(root.clone()),
            glob: None,
            max_results: Some(limit),
            include_ignored,
            query: query.to_owned(),
            regex: false,
        },
    ) {
        Ok(found) => {
            total_matches = found.matches.len();
            search_truncated |= found.truncated;
            observations.push(observed(id, "text_search", total_matches, found.truncated));
            for mut hit in found.matches {
                hit.path = workspace_path(&base, &hit.path);
                let entry = add_candidate(&mut candidates, &hit.path);
                entry.score += 20;
                entry.matched.push(hit);
            }
        }
        Err(error) => observations.push(unavailable(id, "text_search", error.code())),
    }

    match search_files(
        files,
        FileSearch {
            workspace_id: None,
            path: Some(root.clone()),
            glob: None,
            max_results: Some(limit),
            include_ignored,
        },
    ) {
        Ok(found) => {
            scanned_files = found.paths.len();
            search_truncated |= found.truncated;
            observations.push(observed(id, "file_search", scanned_files, found.truncated));
            let needle = query.to_lowercase();
            for path in found.paths {
                let path = workspace_path(&base, &path);
                let entry = add_candidate(&mut candidates, &path);
                entry.in_inventory = true;
                if path.to_lowercase().contains(&needle) {
                    entry.score += 25;
                }
            }
        }
        Err(error) => observations.push(unavailable(id, "file_search", error.code())),
    }

    match git::status(files) {
        Ok(status) => {
            let entries = status
                .entries
                .into_iter()
                .filter_map(|entry| {
                    let path = files.read_input_path(Path::new(&entry.path), false).ok()?;
                    if secret_path(&path) || root != Path::new(".") && !path.starts_with(&root) {
                        return None;
                    }
                    Some(path)
                })
                .collect::<Vec<_>>();
            observations.push(observed(id, "git", entries.len(), status.truncated));
            for path in entries {
                let path = workspace_path(Path::new(""), &path.to_string_lossy());
                let entry = add_candidate(&mut candidates, &path);
                entry.changed = true;
                entry.score += 50;
            }
        }
        Err(error) => observations.push(unavailable(id, "git", git_error(&error))),
    }

    let mut ranked: Vec<_> = candidates.into_values().collect();
    for entry in &mut ranked {
        if !entry.changed && !entry.matched.is_empty() {
            entry.score += 4;
        }
        entry.score += match (request.intent, entry.test_relevance()) {
            (Intent::Review, "test") => 8,
            (Intent::Implement, "source") => 5,
            _ => 0,
        };
    }
    ranked.sort_by(|left, right| {
        right
            .score
            .cmp(&left.score)
            .then_with(|| left.path.cmp(&right.path))
    });
    Ok(ContextPage {
        candidates: ranked.into(),
        mode: request.mode,
        include_ignored,
        page_size,
        target_bytes: target_bytes.min(MAX_REPLY_BYTES),
        scanned_files,
        total_matches,
        search_truncated,
        observations,
    })
}

fn add_candidate<'a>(
    candidates: &'a mut BTreeMap<String, Candidate>,
    path: &str,
) -> &'a mut Candidate {
    let key = if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_owned()
    };
    candidates.entry(key).or_insert_with(|| Candidate {
        path: path.to_owned(),
        ..Candidate::default()
    })
}

fn context_page(
    files: &WorkspaceFiles,
    store: &Store,
    session: &str,
    mut page: ContextPage,
) -> Result<Value> {
    let workspace = &files.workspace().id;
    let matched_files = page.candidates.len();
    let mut selected = Vec::new();
    let mut matches = Vec::new();
    let mut symbols = Vec::new();
    let mut seen = HashSet::new();
    let mut encoded_bytes = 0;
    let mut read_bytes = 0;
    while selected.len() < page.page_size {
        let Some(candidate) = page.candidates.front() else {
            break;
        };
        let result = context_file(files, candidate, page.mode, page.include_ignored);
        let (record, available) = match result {
            Ok(record) => (record, true),
            Err(error) => (
                json!({
                    "workspaceId": workspace, "path": candidate.path, "reason": candidate.reasons(),
                    "gitRelevance": candidate.git_relevance(), "testRelevance": candidate.test_relevance(),
                    "readState": "unavailable", "snippets": [], "symbols": [],
                    "error": {"code": error.code(), "message": "File read failed"},
                }),
                false,
            ),
        };
        let bytes = encoded_len(&record)?
            + candidate
                .matched
                .iter()
                .map(|hit| hit.text.len() + hit.path.len() + 80)
                .sum::<usize>();
        if !selected.is_empty() && encoded_bytes + bytes > page.target_bytes {
            break;
        }
        encoded_bytes += bytes;
        read_bytes += record["byteLength"].as_u64().unwrap_or(0);
        if available {
            for symbol in record["symbols"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if seen.insert(symbol.to_owned()) {
                    symbols.push(symbol.to_owned());
                }
            }
            matches.extend(candidate.matched.iter().map(|hit| {
                json!({
                    "workspaceId": workspace, "path": hit.path, "line": hit.line, "text": hit.text,
                })
            }));
        }
        let mut observation = if available {
            observed(workspace, "file_read", 1, false)
        } else {
            unavailable(
                workspace,
                "file_read",
                record["error"]["code"].as_str().unwrap_or("INTERNAL_ERROR"),
            )
        };
        observation["path"] = candidate.path.clone().into();
        page.observations.push(observation);
        selected.push(record);
        page.candidates.pop_front();
        if read_bytes >= 16 * 1024 * 1024 {
            break;
        }
    }

    let has_more = !page.candidates.is_empty();
    let mut result = json!({
        "files": selected, "symbols": symbols, "matches": matches,
        "scannedFiles": page.scanned_files, "matchedFiles": matched_files, "totalMatches": page.total_matches,
        "hasMore": has_more, "searchTruncated": page.search_truncated,
        "completeness": completeness(&page.observations), "observations": page.observations,
    });
    if has_more {
        result["continuationToken"] = remember(store, workspace, session, Page::Context(page))?
            .to_string()
            .into();
    }
    Ok(result)
}

fn context_file(
    files: &WorkspaceFiles,
    candidate: &Candidate,
    mode: Mode,
    include_ignored: bool,
) -> Result<Value> {
    let file = read_file(files, &candidate.path, None, None)?;
    let raw_size = file.byte_length.unwrap_or(file.content.len());
    let binary = file.encoding == "base64";
    let metadata = binary
        || !include_ignored && !candidate.changed && metadata_only(&candidate.path, &file.content);
    let fingerprint = hex::encode(Sha256::digest(file.content.as_bytes()));
    let summary = if binary {
        index::SourceSymbols::default()
    } else {
        index::source_symbols(Path::new(&candidate.path), &file.content)
    };
    let line_count = if binary || file.content.is_empty() {
        0
    } else {
        file.content.split('\n').count()
    };
    Ok(json!({
        "workspaceId": files.workspace().id, "path": candidate.path, "reason": candidate.reasons(),
        "gitRelevance": candidate.git_relevance(), "testRelevance": candidate.test_relevance(),
        "readState": "complete", "byteLength": raw_size, "fingerprint": fingerprint,
        "delivery": if metadata { "metadata" } else { "content" },
        "snippets": if metadata { Vec::new() } else { snippets(&file.content, &candidate.matched, mode) },
        "symbols": if metadata { &[][..] } else { &summary.symbols },
        "summary": {
            "byteLength": raw_size, "lineCount": line_count, "imports": summary.imports,
            "exports": summary.exports, "symbols": summary.symbols,
        },
    }))
}

fn metadata_only(path: &str, content: &str) -> bool {
    let name = Path::new(path)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("");
    matches!(
        name,
        "pnpm-lock.yaml" | "yarn.lock" | "package-lock.json" | "Cargo.lock"
    ) || content.len() > 128 * 1024
        && [".json", ".jsonl", ".ndjson", ".log", ".csv"]
            .iter()
            .any(|suffix| name.ends_with(*suffix))
        || content.lines().take(5).any(|line| {
            let line = line.to_ascii_lowercase();
            line.contains("code generated") && line.contains("do not edit")
                || line.contains("@generated")
        })
}

fn snippets(content: &str, matches: &[Match], mode: Mode) -> Vec<Value> {
    let (_, _, radius) = mode.defaults();
    let lines: Vec<_> = content
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    let mut ranges: Vec<_> = matches
        .iter()
        .filter(|hit| hit.line <= lines.len())
        .map(|hit| {
            (
                hit.line.saturating_sub(radius).max(1),
                (hit.line + radius).min(lines.len()),
            )
        })
        .collect();
    if ranges.is_empty() {
        let width = if matches!(mode, Mode::Exhaustive) {
            40
        } else {
            12
        };
        ranges.push((1, lines.len().min(width)));
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in ranges {
        if let Some(last) = merged.last_mut()
            && start <= last.1 + 1
        {
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    merged
        .into_iter()
        .map(|(start, end)| {
            json!({
                "startLine": start, "endLine": end, "text": lines[start - 1..end].join("\n"),
            })
        })
        .collect()
}

fn prepare_scan(files: &WorkspaceFiles, request: ScanRequest) -> Result<ScanPage> {
    let page_size = page_size(request.page_size, 200)?;
    let (root, base) = scope(files, request.path.as_deref())?;
    let found = search_files(
        files,
        FileSearch {
            workspace_id: None,
            path: Some(root),
            max_results: Some(500),
            glob: request.glob,
            include_ignored: request.include_ignored,
        },
    )?;
    let scanned_files = found.paths.len();
    let observations = vec![observed(
        &files.workspace().id,
        "file_search",
        scanned_files,
        found.truncated,
    )];
    Ok(ScanPage {
        paths: found
            .paths
            .into_iter()
            .map(|path| workspace_path(&base, &path))
            .collect(),
        page_size,
        scanned_files,
        search_truncated: found.truncated,
        observations,
    })
}

fn scan_page(
    files: &WorkspaceFiles,
    store: &Store,
    session: &str,
    mut page: ScanPage,
) -> Result<Value> {
    let workspace = &files.workspace().id;
    let count = page.page_size.min(page.paths.len());
    let selected: Vec<_> = page
        .paths
        .drain(..count)
        .map(|path| json!({"workspaceId": workspace, "path": path}))
        .collect();
    let has_more = !page.paths.is_empty();
    let mut result = json!({
        "files": selected, "scannedWorkspaces": 1, "scannedFiles": page.scanned_files,
        "hasMore": has_more, "searchTruncated": page.search_truncated,
        "completeness": completeness(&page.observations), "observations": page.observations,
    });
    if has_more {
        result["continuationToken"] = remember(store, workspace, session, Page::Scan(page))?
            .to_string()
            .into();
    }
    Ok(result)
}

fn snapshot(files: &WorkspaceFiles) -> Result<Value> {
    let workspace = &files.workspace().id;
    let mut observations = vec![observed(workspace, "workspace", 1, false)];
    let mut result = json!({"workspace": workspace_info(files.workspace())?});
    match project_snapshot(files) {
        Ok(snapshot) => {
            result["project"] = snapshot;
            observations.push(observed(workspace, "project", 1, true));
        }
        Err(error) => observations.push(unavailable(workspace, "project", error.code())),
    }
    result["completeness"] = completeness(&observations).into();
    result["observations"] = json!(observations);
    Ok(result)
}

fn project_snapshot(files: &WorkspaceFiles) -> Result<Value> {
    let profile = project::detect(files)?;
    let request: TreeRequest = decode(
        json!({"maxDepth": 1, "maxEntries": 200})
            .as_object()
            .unwrap()
            .clone(),
    )?;
    let tree = output(tree(files, request)?)?;
    let git = match git::desktop_summary(files) {
        Ok(summary) => {
            let changed = summary["changedFiles"].as_u64().unwrap_or_default();
            let staged = summary["stagedFiles"].as_u64().unwrap_or_default();
            json!({"repository": true, "changedFiles": changed, "stagedFiles": staged, "clean": changed == 0})
        }
        Err(error) if git_error(&error) == "GIT_NOT_REPOSITORY" => {
            json!({"repository": false, "changedFiles": 0, "stagedFiles": 0, "clean": true})
        }
        Err(error) => return Err(error),
    };
    Ok(json!({"project": profile, "tree": tree, "git": git}))
}

fn git_error(error: &RuntimeError) -> &'static str {
    if error.code() == "NOT_FOUND" {
        "GIT_NOT_REPOSITORY"
    } else {
        error.code()
    }
}

fn observed(workspace: &str, source: &str, count: usize, truncated: bool) -> Value {
    json!({"workspaceId": workspace, "source": source, "observedItems": count,
        "state": if truncated { "truncated" } else { "complete" }})
}

fn unavailable(workspace: &str, source: &str, code: &str) -> Value {
    json!({"workspaceId": workspace, "source": source, "state": "unavailable", "error": {"code": code}})
}

fn completeness(observations: &[Value]) -> &'static str {
    if observations.iter().all(|item| item["state"] == "complete") {
        "complete"
    } else if observations
        .iter()
        .any(|item| item["state"] == "complete" || item["state"] == "truncated")
    {
        "partial"
    } else {
        "unavailable"
    }
}

fn encoded_len(value: &Value) -> Result<usize> {
    serde_json::to_vec(value)
        .map(|serialized| serialized.len())
        .map_err(|_| RuntimeError::Unavailable)
}

fn page_size(value: Option<usize>, default: usize) -> Result<usize> {
    let size = value.unwrap_or(default);
    if !(1..=MAX_PAGE).contains(&size) {
        return Err(RuntimeError::Input("Invalid context page size".to_owned()));
    }
    Ok(size)
}

fn load_token(value: &str) -> Result<Uuid> {
    Uuid::parse_str(value.trim()).map_err(|_| invalid_cursor())
}

fn invalid_cursor() -> RuntimeError {
    RuntimeError::Input("Continuation token is invalid or expired".to_owned())
}

fn cursors() -> &'static Mutex<VecDeque<Cursor>> {
    static CURSORS: OnceLock<Mutex<VecDeque<Cursor>>> = OnceLock::new();
    CURSORS.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn remember(store: &Store, workspace: &str, session: &str, page: Page) -> Result<Uuid> {
    let mut cursors = cursors().lock().map_err(|_| RuntimeError::Unavailable)?;
    let now = Instant::now();
    cursors.retain(|cursor| now < cursor.expires);
    let page_bytes = page.bytes();
    let mut stored_bytes = cursors
        .iter()
        .map(|cursor| cursor.page.bytes())
        .sum::<usize>();
    while cursors.len() >= MAX_CURSORS || stored_bytes + page_bytes > MAX_STATE_BYTES {
        let Some(old) = cursors.pop_front() else {
            return Err(RuntimeError::Limit(
                "The context continuation exceeds the memory limit".to_owned(),
            ));
        };
        stored_bytes -= old.page.bytes();
    }
    let token = Uuid::new_v4();
    cursors.push_back(Cursor {
        token,
        profile: store.profile_dir().to_owned(),
        workspace: workspace.to_owned(),
        session: session.to_owned(),
        expires: now + TTL,
        page,
    });
    Ok(token)
}

fn consume(store: &Store, workspace: &str, session: &str, token: &str, scan: bool) -> Result<Page> {
    let token = load_token(token)?;
    let mut cursors = cursors().lock().map_err(|_| RuntimeError::Unavailable)?;
    let now = Instant::now();
    cursors.retain(|cursor| now < cursor.expires);
    let index = cursors
        .iter()
        .position(|cursor| {
            cursor.token == token
                && cursor.profile == store.profile_dir()
                && cursor.session == session
                && cursor.workspace == workspace
                && cursor.page.is_scan() == scan
        })
        .ok_or_else(invalid_cursor)?;
    Ok(cursors.remove(index).ok_or_else(invalid_cursor)?.page)
}

pub(super) fn continuation_workspace(store: &Store, session: &str, token: &str) -> Result<String> {
    let token = load_token(token)?;
    let cursors = cursors().lock().map_err(|_| RuntimeError::Unavailable)?;
    let now = Instant::now();
    cursors
        .iter()
        .find(|cursor| {
            now < cursor.expires
                && cursor.token == token
                && cursor.profile == store.profile_dir()
                && cursor.session == session
        })
        .map(|cursor| cursor.workspace.clone())
        .ok_or_else(invalid_cursor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn snapshot_counts_only_staged_git_entries() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = dunce::canonicalize(fixture.path())?;
        let repo = git2::Repository::init(&root).expect("test repository");
        fs::write(root.join("staged.txt"), "staged")?;
        fs::write(root.join("untracked.txt"), "untracked")?;
        let mut index = repo.index().expect("index");
        index.add_path(Path::new("staged.txt")).expect("stage file");
        index.write().expect("write index");

        let files = WorkspaceFiles::open(crate::store::Workspace {
            id: "snapshot-test".to_owned(),
            display_name: "snapshot-test".to_owned(),
            root_path: root.clone(),
            real_root_path: root,
            created_at: "2026-12-10T00:00:00Z".to_owned(),
        })?;
        let snapshot = project_snapshot(&files)?;
        assert_eq!(snapshot["git"]["changedFiles"], 2);
        assert_eq!(snapshot["git"]["stagedFiles"], 1);
        assert_eq!(snapshot["git"]["clean"], false);
        Ok(())
    }
}
