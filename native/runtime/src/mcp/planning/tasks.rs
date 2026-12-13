use super::*;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Create {
    pub(super) workspace_id: Option<String>,
    executable: String,
    #[serde(default, alias = "args")]
    arguments: Vec<String>,
    cwd: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Task {
    pub(super) workspace_id: Option<String>,
    #[serde(alias = "task_id")]
    task_id: String,
    #[schemars(range(min = 1, max = 500))]
    max_lines: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Cancel {
    pub(super) workspace_id: Option<String>,
    #[serde(alias = "task_id")]
    task_id: String,
    user_confirmed: bool,
}

fn as_task(mut process: Value) -> Value {
    process["taskId"] = process["processId"].clone();
    process["status"] = process["state"].clone();
    process["provider"] = json!("process");
    process["scope"] = json!("connection");
    process["terminal"] = json!(matches!(
        process["state"].as_str(),
        Some("stopped" | "failed" | "exited")
    ));
    process
}

pub(super) fn create(host: &McpHost, input: Create) -> Result<Value> {
    Ok(as_task(child(
        host,
        "process_start",
        json!({
            "executable":input.executable, "args":input.arguments, "cwd":input.cwd
        }),
    )?))
}

pub(super) fn list(host: &McpHost, _: Scope) -> Result<Value> {
    let rows = child(host, "process_list", json!({}))?;
    let tasks = rows
        .as_array()
        .ok_or(RuntimeError::Unavailable)?
        .iter()
        .cloned()
        .map(as_task)
        .collect::<Vec<_>>();
    Ok(json!({"workspaceId":workspace(host), "tasks":tasks, "count":tasks.len()}))
}

fn read(host: &McpHost, input: Task, default_lines: usize) -> Result<Value> {
    let id = checked(&input.task_id, 128)?;
    let lines = input.max_lines.unwrap_or(default_lines);
    if !(1..=500).contains(&lines) {
        return Err(invalid("Choose 1 to 500 task log lines"));
    }
    let mut status = child(host, "process_status", json!({"processId":id}))?;
    let logs = child(
        host,
        "process_logs",
        json!({"processId":id,"maxLines":lines}),
    )?;
    if status["state"] == "missing" || logs["state"] == "missing" {
        return Err(RuntimeError::NotFound(
            "Task is unavailable in this connection".into(),
        ));
    }
    // A process can finish between the two reads. Use the newer snapshot for both fields.
    status["state"] = logs["state"].clone();
    status["exitCode"] = logs["exitCode"].clone();
    status["output"] = logs;
    Ok(as_task(status))
}

pub(super) fn status(host: &McpHost, input: Task) -> Result<Value> {
    read(host, input, 10)
}

pub(super) fn result(host: &McpHost, input: Task) -> Result<Value> {
    read(host, input, 500)
}

pub(super) fn cancel(host: &McpHost, input: Cancel) -> Result<Value> {
    if !input.user_confirmed {
        return Err(RuntimeError::Denied(
            "Stopping a task requires confirmation".to_owned(),
        ));
    }
    let id = checked(&input.task_id, 128)?;
    let stopped = child(host, "process_stop", json!({"processId":id}))?;
    if stopped["stopped"] != true {
        return Err(RuntimeError::NotFound(
            "Task is unavailable in this connection".into(),
        ));
    }
    Ok(json!({"taskId":id, "stopped":true, "provider":"process"}))
}
