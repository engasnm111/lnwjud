use std::{cmp::Reverse, collections::BTreeSet, sync::LazyLock};

use regex::Regex;
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    Result, RuntimeError,
    activity::Activity,
    files::WorkspaceFiles,
    git, profile_ipc,
    store::{Store, Workspace},
};

const SELECTED_WORKSPACE: &str = "selected_workspace_id";
const ACTIVITY_LIMIT: usize = 100;

pub(super) fn snapshot(store: &Store, instance_id: &str) -> Result<Value> {
    let workspaces = visible_workspaces(store)?;
    let scope: BTreeSet<_> = workspaces
        .iter()
        .map(|workspace| workspace.id.clone())
        .collect();
    let selected = store
        .setting(SELECTED_WORKSPACE)?
        .filter(|id| scope.contains(id))
        .or_else(|| workspaces.first().map(|workspace| workspace.id.clone()));
    let (active, recent) = store.activity.view()?;
    let mut states = Vec::with_capacity(workspaces.len());
    let mut agents = Vec::new();
    let mut activity: Vec<_> = recent
        .iter()
        .chain(&active)
        .filter(|event| scope.contains(&event.workspace))
        .map(event_json)
        .collect();
    if !scope.is_empty() {
        activity.extend(store.watcher_checkpoints(&scope, ACTIVITY_LIMIT as i64)?);
    }
    let mut operations = 0;
    for workspace in &workspaces {
        let name = public_text(&workspace.display_name, 128);
        let goals = store.watcher_goals(workspace, &name)?;
        let calls: Vec<_> = active
            .iter()
            .filter(|event| event.workspace == workspace.id)
            .collect();
        operations += calls.len();
        let goal = goals.first();
        let latest_call = calls.iter().max_by_key(|event| event.timestamp);
        let status = match latest_call {
            Some(call) => call_status(call),
            None => goal
                .and_then(|goal| goal["status"].as_str())
                .unwrap_or("idle"),
        };
        let mut agent = json!({
            "id": format!("lnwjud:{}", workspace.id),
            "name": "@lnwjud",
            "role": "Runtime",
            "workspaceId": workspace.id,
            "workspaceName": name,
            "provider": "lnwjud",
            "status": status,
        });
        if let Some(call) = latest_call {
            agent["task"] = Value::String(call.action.replace('_', " "));
            agent["toolName"] = json!(call.action);
            agent["startedAt"] = json!(call.timestamp.format(&Rfc3339).ok());
        } else if let Some(task) = goal.and_then(|goal| goal["currentTask"].as_str()) {
            agent["task"] = json!(task);
        }
        agents.push(agent);
        states.push(json!({
            "id": workspace.id,
            "name": name,
            "selected": selected.as_deref() == Some(workspace.id.as_str()),
            "activeOperations": calls.len(),
            "goals": goals,
            "git": git_for_workspace(workspace),
        }));
    }
    activity.sort_by_cached_key(|entry| {
        Reverse(
            entry["timestamp"]
                .as_str()
                .and_then(|date| OffsetDateTime::parse(date, &Rfc3339).ok()),
        )
    });
    activity.truncate(ACTIVITY_LIMIT);
    let primary = states.iter().find(|entry| entry["selected"] == true);
    let goal = primary.map_or(Value::Null, |entry| entry["goals"][0].clone());
    let git = primary.map_or_else(|| git_json(None), |entry| entry["git"].clone());
    let final_scope: BTreeSet<_> = visible_workspaces(store)?
        .into_iter()
        .map(|workspace| workspace.id)
        .collect();
    if scope != final_scope {
        return Err(RuntimeError::Conflict(
            "Active Projects changed during the Watcher snapshot".to_owned(),
        ));
    }
    Ok(json!({
        "protocolVersion": 1,
        "serverTime": OffsetDateTime::now_utc().format(&Rfc3339).map_err(|_| RuntimeError::Unavailable)?,
        "runtime": {
            "version": env!("CARGO_PKG_VERSION"),
            "status": if operations == 0 { "idle" } else { "running" },
            "activeOperations": operations,
        },
        "instance": { "id": instance_id, "name": "lnwjud", "platform": std::env::consts::OS },
        "goal": goal,
        "workspaces": states,
        "agents": agents,
        "plugins": [],
        "activity": activity,
        "git": git,
    }))
}

pub(super) fn visible_workspaces(store: &Store) -> Result<Vec<Workspace>> {
    let mut workspaces = profile_ipc::active_workspaces(store)?;
    let profile = store.profile_dir();
    workspaces.retain(|workspace| {
        !workspace.real_root_path.starts_with(profile)
            && !profile.starts_with(&workspace.real_root_path)
    });
    Ok(workspaces)
}

fn git_for_workspace(workspace: &Workspace) -> Value {
    let overview = WorkspaceFiles::open(workspace.clone())
        .and_then(|files| git::overview(&files))
        .ok();
    git_json(overview)
}

fn git_json(overview: Option<git::Overview>) -> Value {
    let available = overview.is_some();
    let overview = overview.unwrap_or_default();
    let mut value = json!({
        "branch": public_text(&overview.branch, 128),
        "commit": overview.commit.chars().take(12).collect::<String>(),
        "changedFiles": overview.changed_files,
        "clean": available && overview.changed_files == 0,
    });
    if let Some(subject) = overview.latest_subject {
        value["latestSubject"] = json!(public_text(&subject, 300));
    }
    if let Some(at) = overview.latest_at {
        value["latestAt"] = json!(at);
    }
    value
}

pub(super) fn event_json(event: &Activity) -> Value {
    let status = call_status(event);
    let action = event.action.replace('_', " ");
    let (phase, summary) = match event.outcome {
        None => ("started", format!("Running {action}")),
        Some(true) => ("finished", format!("Finished {action}")),
        Some(false) => ("finished", format!("Ended {action}")),
    };
    json!({
        "id": format!("{}:{phase}", event.id),
        "timestamp": event.timestamp.format(&Rfc3339).ok(),
        "kind": event.action,
        "status": status,
        "actor": if event.action.starts_with("codex_") { "Codex" } else { "@lnwjud" },
        "summary": summary,
        "workspaceId": event.workspace,
    })
}

fn call_status(event: &Activity) -> &'static str {
    match event.outcome {
        Some(true) => "done",
        Some(false) => "error",
        None if ["read_", "search_", "workspace_", "git_"]
            .iter()
            .any(|prefix| event.action.starts_with(prefix)) =>
        {
            "analyzing"
        }
        None => "running",
    }
}

pub(crate) fn public_text(value: &str, limit: usize) -> String {
    static FILTERS: LazyLock<[(Regex, &'static str); 5]> = LazyLock::new(|| {
        [
            (r"(?i)(\b[a-z][a-z0-9+.-]*://)[^/\\?#\s]*@", "$1[REDACTED]@"),
            (r"(?i)\bbearer\s+[^\s,;]+", "Bearer [REDACTED]"),
            (r"(?i)\b([a-z0-9_-]*(?:token|secret|password|api[_-]?key|private[_-]?key)[a-z0-9_-]*)\s*=\s*[^\s,;]+", "$1=[REDACTED]"),
            (r"\b(?:sk-[A-Za-z0-9_-]+|gh[pousr]_[A-Za-z0-9_]+|xox[baprs]-[A-Za-z0-9-]+|AIza[A-Za-z0-9_-]+)\b", "[REDACTED]"),
            (r"\x1b\[[0-?]*[ -/]*[@-~]", ""),
        ].map(|(pattern, replacement)| (Regex::new(pattern).expect("Watcher redaction pattern"), replacement))
    });
    let mut bounded = value.chars().take(8192).collect::<String>();
    for (pattern, replacement) in FILTERS.iter() {
        if let std::borrow::Cow::Owned(value) = pattern.replace_all(&bounded, *replacement) {
            bounded = value;
        }
    }
    bounded
        .chars()
        .filter(|character| !character.is_control())
        .take(limit)
        .collect()
}

pub(crate) fn date(value: &str) -> Option<&str> {
    (value.len() <= 64 && OffsetDateTime::parse(value, &Rfc3339).is_ok()).then_some(value)
}
