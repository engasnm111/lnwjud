use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::OnceLock,
};

use regex::Regex;
use serde_json::{Value, json};

use super::{Reader, rows};
use crate::{
    Result, RuntimeError,
    files::{contains_credentials, secret_path},
};

fn path(entry: &Value) -> &str {
    entry["path"].as_str().unwrap_or_default()
}

pub(super) fn context(
    reader: &Reader<'_>,
    name: &str,
    query: Option<&str>,
    limit: usize,
) -> Result<Value> {
    let status = reader.read("git_status", json!({}))?;
    let entries = rows(&status["entries"]);
    let needle = query.unwrap_or_default().to_lowercase();
    let mut matching: Vec<_> = entries
        .iter()
        .filter(|e| path(e).to_lowercase().contains(&needle))
        .collect();
    let mut truncated = status["truncated"] == true || matching.len() > limit;
    let mut report = match name {
        "git_context" => {
            let mut history =
                reader.read("git_log", json!({"maxCommits":limit,"maxBytes":32000}))?;
            if let Some(commits) = history["entries"].as_array_mut() {
                commits.retain(|c| {
                    c["subject"]
                        .as_str()
                        .is_some_and(|s| s.to_lowercase().contains(&needle))
                });
            }
            matching.truncate(limit);
            // Summaries and paths remain useful when a patch contains protected data.
            let restricted = status["truncated"] == true
                || entries.iter().any(|entry| {
                    secret_path(Path::new(path(entry)))
                        || entry["oldPath"]
                            .as_str()
                            .is_some_and(|old| secret_path(Path::new(old)))
                });
            let patch = |staged| -> Result<Value> {
                if restricted {
                    return Ok(
                        json!({"omitted":true,"reason":"protected_or_incomplete_file_list"}),
                    );
                }
                let diff = reader.read("git_diff", json!({"staged":staged,"maxBytes":64000}))?;
                if diff["patch"]
                    .as_str()
                    .is_some_and(|s| contains_credentials(s.as_bytes()))
                {
                    return Ok(json!({"omitted":true,"reason":"sensitive_content"}));
                }
                Ok(diff)
            };
            json!({"changes":matching, "history":history, "patchScope":"workspace",
                "staged":patch(true)?, "unstaged":patch(false)?})
        }
        "review_context" => {
            let mut targets: Vec<_> = matching.into_iter().map(review_target).collect();
            targets.sort_by_key(|entry| std::cmp::Reverse(entry["priority"].as_u64()));
            targets.truncate(limit);
            json!({"targets":targets})
        }
        "change_context" => {
            // Each graph query reads the saved index. Bound fan-out independently of output size.
            let index = reader.read("workspace_index_status", json!({}))?;
            let indexed: BTreeSet<_> = rows(&index["snapshot"]["entries"])
                .iter()
                .filter(|e| e["kind"] == "file")
                .filter_map(|e| e["relativePath"].as_str())
                .collect();
            let mut changes = Vec::new();
            truncated |= matching.len() > 10;
            for entry in matching.into_iter().take(limit.min(10)) {
                let file = path(entry).replace('\\', "/");
                let mut change = json!({"path":file,"kind":entry["kind"],"indexed":false});
                if indexed.contains(file.as_str()) {
                    let related = reader.read("test_context", json!({"path":file,"limit":20}))?;
                    let dependencies = reader.read("dependency_context", json!({"path":file}))?;
                    let source = rows(&dependencies["references"])
                        .iter()
                        .find(|r| path(r) == file);
                    change["indexed"] = related["indexed"].clone();
                    change["tests"] = related["tests"].clone();
                    change["nextTestOffset"] = related["nextOffset"].clone();
                    if let Some(source) = source {
                        change["imports"] = source["imports"].clone();
                        change["exports"] = source["exports"].clone();
                    }
                }
                changes.push(change);
            }
            json!({"changes":changes,"indexFreshness":index["freshness"],
                "indexTruncated":index["snapshot"]["truncated"]})
        }
        _ => return Err(RuntimeError::NotFound("Unknown change report".into())),
    };
    report["query"] = json!(query);
    report["changedFiles"] = json!(entries.len());
    report["truncated"] = json!(truncated);
    Ok(report)
}

fn review_target(entry: &Value) -> Value {
    let file = path(entry).replace('\\', "/");
    let basename = file.rsplit('/').next().unwrap_or_default();
    let mut reasons = Vec::new();
    let mut priority = match entry["kind"].as_str() {
        Some("unmerged") => {
            reasons.push("resolve_conflict");
            100
        }
        Some("deleted") => {
            reasons.push("check_remaining_references");
            60
        }
        Some("renamed") => {
            reasons.push("check_import_paths");
            40
        }
        Some("untracked") => {
            reasons.push("confirm_inclusion");
            30
        }
        _ => 10,
    };
    if file.starts_with(".github/workflows/")
        || matches!(
            basename,
            "package.json"
                | "Cargo.toml"
                | "Cargo.lock"
                | "pnpm-lock.yaml"
                | "package-lock.json"
                | "pyproject.toml"
                | "go.mod"
                | "requirements.txt"
        )
    {
        reasons.push("check_build_and_dependencies");
        priority += 20;
    }
    if file.contains(".test.")
        || file.contains(".spec.")
        || file
            .split('/')
            .any(|s| matches!(s, "test" | "tests" | "__tests__"))
    {
        reasons.push("review_assertions");
    }
    if entry["indexStatus"] != " "
        && entry["worktreeStatus"] != " "
        && entry["kind"] != "untracked"
        && entry["kind"] != "unmerged"
    {
        reasons.push("compare_staged_and_unstaged");
        priority += 15;
    }
    if reasons.is_empty() {
        reasons.push("review_diff_and_tests");
    }
    json!({"path":file,"kind":entry["kind"],"priority":priority,"checks":reasons})
}

fn declarations(text: &str, untracked: bool) -> BTreeMap<&str, u8> {
    static DECLARATION: OnceLock<Regex> = OnceLock::new();
    let matcher = DECLARATION.get_or_init(|| Regex::new(
        r"^\s*(?:(?:export|default|async|public|private|protected|static|abstract|declare|pub(?:\([^)]*\))?)\s+)*(?:fn|func|def|function|class|interface|struct|enum|trait|type|const|let|var|mod)\s+([A-Za-z_$][\w$]*)"
    ).expect("valid declaration expression"));
    let mut symbols = BTreeMap::new();
    for line in text.lines() {
        let (flag, line) = if untracked {
            (1, line)
        } else if let Some(line) = line.strip_prefix('+') {
            (1, line)
        } else if let Some(line) = line.strip_prefix('-') {
            (2, line)
        } else {
            continue;
        };
        if let Some(name) = matcher.captures(line).and_then(|caps| caps.get(1))
            && name.len() <= 256
        {
            *symbols.entry(name.as_str()).or_default() |= flag;
        }
    }
    symbols
}

pub(super) fn changed_symbols(
    reader: &Reader<'_>,
    query: Option<&str>,
    limit: usize,
    file_offset: usize,
) -> Result<Value> {
    let status = reader.read("git_status", json!({}))?;
    let entries = rows(&status["entries"]);
    let changes = entries.get(file_offset..).ok_or_else(|| {
        RuntimeError::Input("fileOffset exceeds the current Git status list".into())
    })?;
    let needle = query.unwrap_or_default().to_lowercase();
    let file_limit = limit.max(24);
    let mut symbols = Vec::new();
    let mut truncated = status["truncated"] == true;
    let mut scanned = 0;
    let mut symbol_limit_reached = false;
    'files: for entry in changes.iter().take(file_limit) {
        if symbols.len() == limit {
            break;
        }
        scanned += 1;
        let file = path(entry);
        if secret_path(Path::new(file))
            || entry["oldPath"]
                .as_str()
                .is_some_and(|old| secret_path(Path::new(old)))
        {
            truncated = true;
            continue;
        }
        let untracked = entry["kind"] == "untracked";
        for (key, stage) in [("indexStatus", "staged"), ("worktreeStatus", "unstaged")] {
            if entry[key] == " " || (untracked && key == "indexStatus") {
                continue;
            }
            let source = if untracked {
                match reader.read("read_file", json!({"path":file, "endLine":2000})) {
                    Ok(value) => value,
                    Err(RuntimeError::WorkspaceRead { .. } | RuntimeError::Limit(_)) => {
                        truncated = true;
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            } else {
                reader.read(
                    "git_diff",
                    json!({"path":file,"staged":stage=="staged","maxBytes":64000}),
                )?
            };
            let text = source[if untracked { "content" } else { "patch" }]
                .as_str()
                .unwrap_or_default();
            if contains_credentials(text.as_bytes()) || source["encoding"] == "base64" {
                truncated = true;
                continue;
            }
            truncated |= source["truncated"] == true || source["endLine"] == 2000;
            for (symbol, flags) in declarations(text, untracked) {
                if !(symbol.to_lowercase().contains(&needle)
                    || file.to_lowercase().contains(&needle))
                {
                    continue;
                }
                if symbols.len() == limit {
                    symbol_limit_reached = true;
                    break 'files;
                }
                let kind = match flags {
                    1 => "added",
                    2 => "removed",
                    _ => "modified",
                };
                symbols.push(json!({"name":symbol,"path":file,"kind":kind,
                    "source":if untracked {"untracked"} else {stage}}));
            }
        }
    }
    let next = (scanned < changes.len()).then_some(file_offset + scanned);
    Ok(json!({
        "symbols":symbols, "basis":"declaration lines in patches and untracked files",
        "query":query, "changedFiles":entries.len(), "scannedFiles":scanned,
        "nextFileOffset":next, "symbolLimitReached":symbol_limit_reached,
        "truncated":truncated || next.is_some() || symbol_limit_reached
    }))
}
