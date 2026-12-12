use crate::mcp::ToolContract;
use std::{collections::BTreeSet, path::PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{McpHost, WorkspaceInfoArgs, decode_tool, output, schema_tool, workspace_files};
use crate::{
    Result, RuntimeError,
    git::{self, GitDiffArgs, GitLogArgs},
};

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct HistoryContext {
    workspace_id: String,
    max_commits: Option<i64>,
    #[serde(rename = "limit")]
    _limit: Option<i64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BlameContext {
    workspace_id: String,
    path: PathBuf,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReviewChanges {
    workspace_id: String,
    #[serde(rename = "goalId")]
    _goal_id: Option<String>,
    max_bytes: Option<i64>,
    max_commits: Option<i64>,
}

pub(super) fn tools() -> [ToolContract; 4] {
    [
        schema_tool::<HistoryContext>(
            "git_history_context",
            "Return recent revision history for the active workspace.",
        ),
        schema_tool::<BlameContext>(
            "git_blame_context",
            "Read line attribution for a tracked file in the active workspace.",
        ),
        schema_tool::<ReviewChanges>(
            "review_changes",
            "Collect the real status, changes and recent history for review.",
        ),
        schema_tool::<WorkspaceInfoArgs>(
            "affected_modules",
            "Find changed files and their top-level modules.",
        ),
    ]
}

pub(super) fn handles(name: &str) -> bool {
    matches!(
        name,
        "git_history_context" | "git_blame_context" | "review_changes" | "affected_modules"
    )
}

pub(super) fn invoke(host: &McpHost, name: &str, arguments: Map<String, Value>) -> Result<Value> {
    let mut answer = json!({ "tool": name, "status": "ready", "available": true, "ready": true, "executed": true });
    match name {
        "git_history_context" => {
            let input: HistoryContext = decode_tool(name, arguments)?;
            host.check_workspace(Some(&input.workspace_id))?;
            let history = git::log(
                &host.files,
                GitLogArgs {
                    workspace_id: input.workspace_id,
                    max_commits: Some(input.max_commits.unwrap_or(25).clamp(1, 100) as usize),
                    max_bytes: None,
                },
            )?;
            answer["history"] = output(history)?;
        }
        "git_blame_context" => {
            let input: BlameContext = decode_tool(name, arguments)?;
            host.check_workspace(Some(&input.workspace_id))?;
            let stdout = git::blame_porcelain(&host.files, &input.path)?;
            answer["path"] = json!(input.path);
            answer["blame"] = json!({ "exitCode": 0, "stdout": stdout, "stderr": "" });
        }
        "review_changes" => {
            let input: ReviewChanges = decode_tool(name, arguments)?;
            host.check_workspace(Some(&input.workspace_id))?;
            let status = git::status(&host.files)?;
            let diff = git::diff(
                &host.files,
                GitDiffArgs {
                    workspace_id: input.workspace_id.clone(),
                    path: None,
                    staged: false,
                    max_bytes: Some(
                        input
                            .max_bytes
                            .unwrap_or(64_000)
                            .clamp(1_000, 4 * 1024 * 1024) as usize,
                    ),
                },
            )?;
            let history = git::log(
                &host.files,
                GitLogArgs {
                    workspace_id: input.workspace_id,
                    max_commits: Some(input.max_commits.unwrap_or(20).clamp(1, 100) as usize),
                    max_bytes: None,
                },
            )?;
            answer["gitStatus"] = output(status)?;
            answer["diff"] = output(diff)?;
            answer["history"] = output(history)?;
        }
        "affected_modules" => {
            let input: WorkspaceInfoArgs = decode_tool(name, arguments)?;
            host.check_workspace(Some(&input.workspace_id))?;
            let status = git::status(&host.files)?;
            let changed_paths: Vec<_> = status
                .entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect();
            let modules: BTreeSet<_> = changed_paths
                .iter()
                .filter_map(|path| path.split(['/', '\\']).next())
                .filter(|module| !module.is_empty())
                .collect();
            let arguments = Map::from_iter([("workspaceId".to_owned(), json!(input.workspace_id))]);
            let index = match workspace_files::invoke(
                "workspace_index_status",
                &arguments,
                &host.files,
                &host.store,
                host.session_id(),
            ) {
                Some(Ok(index)) => index,
                Some(Err(error)) => json!({ "error": { "code": error.code() } }),
                None => Value::Null,
            };
            answer["changedPaths"] = json!(changed_paths);
            answer["modules"] = json!(modules);
            answer["index"] = index;
        }
        _ => return Err(RuntimeError::NotFound("Tool is not available".to_owned())),
    }
    Ok(answer)
}
