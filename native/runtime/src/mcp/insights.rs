//! Bounded workspace reports assembled from the same permission-checked reads
//! available to MCP clients. None of these tools runs a project command.
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{
    McpHost, ToolContract, WorkspaceInfoArgs, decode_tool, policy::Permission,
    workspace_files::read_tool,
};
use crate::{Result, RuntimeError};

mod changes;
mod coverage;
mod history;
mod project;
#[cfg(test)]
mod tests;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Context {
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 1024))]
    query: Option<String>,
    #[schemars(range(min = 1, max = 100))]
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SymbolChanges {
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 1024))]
    query: Option<String>,
    /// Maximum symbols returned. Inspect at least 24 files, or this many if larger.
    #[schemars(range(min = 1, max = 100))]
    limit: Option<usize>,
    /// Start at this file in Git status order. Use nextFileOffset while the tree is unchanged.
    #[serde(default)]
    file_offset: usize,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct History {
    workspace_id: Option<String>,
    #[schemars(range(min = 1, max = 100))]
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Search {
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 32768))]
    query: String,
    path: Option<String>,
    glob: Option<String>,
    #[schemars(range(min = 1, max = 500))]
    max_results: Option<usize>,
    #[serde(default)]
    include_ignored: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PathQuery {
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 128))]
    executable: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Coverage {
    workspace_id: Option<String>,
    /// Optional workspace-relative Istanbul summary, LCOV or Cobertura report.
    path: Option<String>,
}

const CONTEXTS: &[(&str, &str)] = &[
    (
        "backend_context",
        "Find server entry points, API, service and persistence files with optional text evidence.",
    ),
    (
        "frontend_context",
        "Find UI entry points, components, pages and style files with optional text evidence.",
    ),
    (
        "debug_context",
        "Correlate source text matches with recent failed MCP requests and this session's process states.",
    ),
    (
        "dev_context",
        "Collect detected project commands, index readiness, related tests and optional symbol and text matches.",
    ),
    (
        "git_context",
        "Compare staged and unstaged patches, changed paths and recent commits. Query filters paths and commit subjects.",
    ),
    (
        "review_context",
        "Prioritize changed paths for review by conflicts, deletion, configuration and test impact.",
    ),
    (
        "change_context",
        "Relate changed files to indexed imports, exports and tests that depend on them.",
    ),
];
const HISTORY: &[(&str, &str)] = &[
    (
        "test_history",
        "Show retained project_test runs with their actual exit status, timeouts and duration.",
    ),
    (
        "test_failures",
        "Isolate failed and timed-out project_test runs and report missing exit evidence.",
    ),
    (
        "regression_report",
        "Compare the two latest retained test, build, lint and typecheck runs per action and flag regressions.",
    ),
];

pub(super) fn tools() -> Vec<ToolContract> {
    let mut tools = vec![
        read_tool::<WorkspaceInfoArgs>(
            "project_snapshot",
            "Inspect project detection, Git state, root inventory and saved index freshness together.",
        ),
        read_tool::<Search>(
            "search_all",
            "Search file paths and literal source text in one workspace, retaining each source's truncation.",
        ),
        read_tool::<PathQuery>(
            "path_context",
            "Inspect local PATH directories and executable resolution order without launching programs.",
        ),
        read_tool::<Coverage>(
            "coverage_context",
            "Summarize measured coverage and uncovered counts from an existing Istanbul, LCOV or Cobertura report.",
        ),
        read_tool::<SymbolChanges>(
            "changed_symbols",
            "Find changed declarations in patches and untracked files. Pass nextFileOffset as fileOffset to inspect later files.",
        ),
    ];
    tools.extend(
        CONTEXTS
            .iter()
            .map(|&(name, description)| read_tool::<Context>(name, description)),
    );
    tools.extend(
        HISTORY
            .iter()
            .map(|&(name, description)| read_tool::<History>(name, description)),
    );
    tools
}

pub(super) fn permission(name: &str) -> Option<Permission> {
    (matches!(
        name,
        "project_snapshot" | "search_all" | "path_context" | "coverage_context" | "changed_symbols"
    ) || CONTEXTS
        .iter()
        .chain(HISTORY)
        .any(|&(tool, _)| tool == name))
    .then_some(Permission::Read)
}

fn checked_limit(limit: Option<usize>, max: usize) -> Result<usize> {
    let limit = limit.unwrap_or(20);
    if !(1..=max).contains(&limit) {
        return Err(RuntimeError::Input(format!(
            "limit must be between 1 and {max}"
        )));
    }
    Ok(limit)
}

fn checked_query(query: Option<&str>) -> Result<Option<&str>> {
    let query = query.map(str::trim);
    if query.is_some_and(|q| q.is_empty() || q.chars().count() > 1024) {
        return Err(RuntimeError::Input(
            "Supply a non-empty query up to 1024 characters".into(),
        ));
    }
    Ok(query)
}

fn rows(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

struct Reader<'a>(&'a McpHost);

impl Reader<'_> {
    fn id(&self) -> &str {
        &self.0.files.workspace().id
    }

    fn read(&self, name: &str, mut input: Value) -> Result<Value> {
        if self.0.cancelled.load(std::sync::atomic::Ordering::Acquire) {
            return Err(RuntimeError::Unavailable);
        }
        input["workspaceId"] = json!(self.id());
        self.0.read_child(name, input)
    }
}

pub(super) fn invoke(host: &McpHost, name: &str, arguments: Map<String, Value>) -> Result<Value> {
    let reader = Reader(host);
    let mut answer = match name {
        "project_snapshot" => {
            let input: WorkspaceInfoArgs = decode_tool(name, arguments)?;
            host.check_workspace(Some(&input.workspace_id))?;
            project::snapshot(&reader)?
        }
        "search_all" => {
            let input: Search = decode_tool(name, arguments)?;
            host.check_workspace(input.workspace_id.as_deref())?;
            project::search(&reader, input)?
        }
        "path_context" => {
            let input: PathQuery = decode_tool(name, arguments)?;
            host.check_workspace(input.workspace_id.as_deref())?;
            project::path_context(input.executable.as_deref())?
        }
        "coverage_context" => {
            let input: Coverage = decode_tool(name, arguments)?;
            host.check_workspace(input.workspace_id.as_deref())?;
            coverage::report(&reader, input.path.as_deref())?
        }
        "changed_symbols" => {
            let input: SymbolChanges = decode_tool(name, arguments)?;
            host.check_workspace(input.workspace_id.as_deref())?;
            changes::changed_symbols(
                &reader,
                checked_query(input.query.as_deref())?,
                checked_limit(input.limit, 100)?,
                input.file_offset,
            )?
        }
        _ if HISTORY.iter().any(|&(tool, _)| tool == name) => {
            let input: History = decode_tool(name, arguments)?;
            host.check_workspace(input.workspace_id.as_deref())?;
            history::report(&reader, name, checked_limit(input.limit, 100)?)?
        }
        _ => {
            let input: Context = decode_tool(name, arguments)?;
            host.check_workspace(input.workspace_id.as_deref())?;
            let query = checked_query(input.query.as_deref())?;
            let limit = checked_limit(input.limit, 100)?;
            match name {
                "frontend_context" | "backend_context" | "debug_context" | "dev_context" => {
                    project::context(&reader, name, query, limit)?
                }
                _ => changes::context(&reader, name, query, limit)?,
            }
        }
    };
    answer["tool"] = json!(name);
    answer["workspaceId"] = json!(reader.id());
    answer["executed"] = json!(true);
    if answer["status"].is_null() {
        answer["status"] = json!("ready");
    }
    Ok(answer)
}
