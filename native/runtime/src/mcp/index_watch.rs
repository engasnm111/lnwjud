//! Connection-owned index monitoring. A monitor only records invalidation.
//! Index rebuilding is an explicit, policy-checked operation.
use super::{
    McpHost, ToolContract, decode_tool, policy::Permission, schema_tool, workspace_files::read_tool,
};
use crate::{Result, RuntimeError, search::visit_inventory_within};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, UNIX_EPOCH},
};

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Start {
    workspace_id: String,
    #[schemars(range(min = 250, max = 60000))]
    debounce_ms: Option<u64>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Stop {
    workspace_id: String,
    watch_id: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Repair {
    workspace_id: String,
    plan_sha256: Option<String>,
    user_confirmed: Option<bool>,
    approval_id: Option<String>,
}
type Key = (String, String);
struct Watch {
    id: String,
    session: Weak<str>,
    interval: Duration,
    initial: String,
    stopped: AtomicBool,
    observation: Mutex<Value>,
}
impl Watch {
    fn live(&self) -> bool {
        !self.stopped.load(Ordering::Acquire) && self.session.strong_count() > 0
    }
    fn status(&self) -> Result<Value> {
        let observation = self
            .observation
            .lock()
            .map_err(|_| RuntimeError::Unavailable)?;
        Ok(
            json!({"watchId":self.id,"running":self.live(),"debounceMs":self.interval.as_millis(),
            "changed":observation["changed"],"checks":observation["checks"],"error":observation["error"],
            "scope":"connection","mode":"metadata_poll","automaticRebuild":false}),
        )
    }
}
fn registry() -> Result<std::sync::MutexGuard<'static, HashMap<Key, Arc<Watch>>>> {
    static WATCHES: OnceLock<Mutex<HashMap<Key, Arc<Watch>>>> = OnceLock::new();
    WATCHES
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| RuntimeError::Unavailable)
}
fn key(host: &McpHost) -> Key {
    (
        host.session_id().to_owned(),
        host.files.workspace().id.clone(),
    )
}
pub(super) fn current(host: &McpHost) -> Result<Option<Value>> {
    let watch = registry()?.get(&key(host)).cloned();
    watch.map(|w| w.status()).transpose()
}
pub(super) fn tools() -> [ToolContract; 4] {
    [
        schema_tool::<Start>(
            "workspace_index_watch",
            "Watch this project's metadata for index invalidation until stopped or disconnected. Inspect workspace_index_status for changes.",
        ),
        schema_tool::<Stop>(
            "workspace_index_stop",
            "Stop the current connection's project monitor, optionally requiring a matching watchId.",
        ),
        read_tool::<Repair>(
            "self_heal_plan",
            "Check the project index and prepare a digest-bound local rebuild if missing, invalid or changed.",
        ),
        schema_tool::<Repair>(
            "self_heal_apply",
            "With exact approval, rebuild only the index selected by the current self_heal_plan digest. Does not edit project files.",
        ),
    ]
}
pub(super) fn permission(name: &str) -> Option<Permission> {
    match name {
        "workspace_index_watch" | "workspace_index_stop" => Some(Permission::Write),
        "self_heal_plan" => Some(Permission::Read),
        "self_heal_apply" => Some(Permission::Dangerous),
        _ => None,
    }
}
fn inventory(host: &McpHost, active: impl Fn() -> bool) -> Result<String> {
    let mut entries = Vec::new();
    let truncated = visit_inventory_within(&host.files, false, Duration::from_secs(10), |p, m| {
        if !active() || entries.len() == 40_000 {
            return Ok(false);
        }
        let timestamp = m
            .modified()
            .ok()
            .and_then(|t| t.into_std().duration_since(UNIX_EPOCH).ok())
            .map(|t| t.as_nanos());
        entries.push((p.to_path_buf(), m.len(), timestamp));
        Ok(true)
    })?;
    if truncated {
        return Err(RuntimeError::Limit(
            "Index monitoring stopped at the workspace scan budget".into(),
        ));
    }
    entries.sort_unstable();
    let encoded = serde_json::to_vec(&entries).map_err(|_| RuntimeError::Unavailable)?;
    Ok(hex::encode(Sha256::digest(encoded)))
}
fn ensure(host: &McpHost, name: &str) -> Result<()> {
    let args = json!({"workspaceId":host.files.workspace().id});
    let (child, _) = host.admit(name, args.as_object().ok_or(RuntimeError::Unavailable)?)?;
    if child.files.workspace() != host.files.workspace() {
        return Err(RuntimeError::Denied("Project changed".into()));
    }
    Ok(())
}
fn watch_loop(host: McpHost, watch: Arc<Watch>) {
    let mut count = 0;
    while watch.live() {
        let deadline = Instant::now() + watch.interval;
        while watch.live() && Instant::now() < deadline {
            std::thread::sleep(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(200)),
            );
        }
        if !watch.live() || *host.store.update_shutdown.borrow() {
            break;
        }
        let result = ensure(&host, "workspace_index_watch")
            .and_then(|()| ensure(&host, "workspace_index"))
            .and_then(|()| inventory(&host, || watch.live()));
        if !watch.live() {
            break;
        }
        let Ok(mut status) = watch.observation.lock() else {
            break;
        };
        count += 1;
        status["checks"] = json!(count);
        match result {
            Ok(value) => {
                if value != watch.initial {
                    status["changed"] = json!(true);
                }
            }
            Err(e) => {
                status["error"] = json!(e.code());
                break;
            }
        }
    }
    watch.stopped.store(true, Ordering::Release);
}
fn start(host: &McpHost, req: Start) -> Result<Value> {
    host.check_workspace(Some(&req.workspace_id))?;
    let interval = req.debounce_ms.unwrap_or(5000);
    if !(250..=60000).contains(&interval) {
        return Err(RuntimeError::Input(
            "Choose a polling interval from 250 to 60000 ms".into(),
        ));
    }
    ensure(host, "workspace_index")?;
    let key = key(host);
    if let Some(existing) = current(host)?
        && existing["running"] == true
    {
        return Ok(existing);
    }
    let initial = inventory(host, || !host.cancelled.load(Ordering::Acquire))?;
    let watch = Arc::new(Watch {
        id: uuid::Uuid::new_v4().to_string(),
        session: Arc::downgrade(&host.session_id),
        interval: Duration::from_millis(interval),
        initial,
        stopped: AtomicBool::new(false),
        observation: Mutex::new(json!({"changed":false,"checks":0,"error":null})),
    });
    let mut map = registry()?;
    map.retain(|_, w| w.live());
    if let Some(existing) = map.get(&key) {
        return existing.status();
    }
    if map.len() >= 4 {
        return Err(RuntimeError::Limit(
            "Four project monitors are active".into(),
        ));
    }
    let mut worker = host.clone();
    // The monitoring thread must never keep the MCP connection or STDIO lock alive.
    worker.session_id = Arc::from(host.session_id());
    worker._profile_owner = None;
    let state = watch.clone();
    std::thread::Builder::new()
        .name("lnwjud-index-watch".into())
        .spawn(move || watch_loop(worker, state))?;
    map.insert(key, watch.clone());
    watch.status()
}
fn stop(host: &McpHost, req: Stop) -> Result<Value> {
    host.check_workspace(Some(&req.workspace_id))?;
    let mut map = registry()?;
    let key = key(host);
    let Some(item) = map.get(&key) else {
        return Ok(json!({"stopped":false}));
    };
    if req.watch_id.is_some_and(|id| id != item.id) {
        return Err(RuntimeError::Conflict("Monitor ID changed".into()));
    }
    item.stopped.store(true, Ordering::Release);
    let status = item.status()?;
    map.remove(&key);
    Ok(json!({"stopped":true,"watcher":status}))
}
fn plan(host: &McpHost) -> Result<Value> {
    ensure(host, "workspace_index_status")?;
    let status = super::workspace_files::index::health(&host.files, &host.store);
    let reason = match &status {
        Ok(None) => "missing",
        Ok(Some(_)) if current(host)?.is_some_and(|s| s["changed"] == true) => "changed",
        Ok(Some(_)) => "ready",
        Err(RuntimeError::Conflict(_)) | Err(RuntimeError::Unavailable) => "invalid",
        Err(_) => return Err(status.err().unwrap_or(RuntimeError::Unavailable)),
    };
    let stamp = inventory(host, || !host.cancelled.load(Ordering::Acquire))?;
    let digest = hex::encode(Sha256::digest(
        json!([
            host.files.workspace().id,
            host.session_id(),
            reason,
            stamp,
            status.ok().flatten()
        ])
        .to_string()
        .as_bytes(),
    ));
    Ok(
        json!({"planSha256":digest,"reason":reason,"action":if reason=="ready"{"none"}else{"workspace_index"},"sideEffectsStarted":false}),
    )
}
pub(super) fn invoke(host: &McpHost, name: &str, args: Map<String, Value>) -> Result<Value> {
    match name {
        "workspace_index_watch" => start(host, decode_tool(name, args)?),
        "workspace_index_stop" => stop(host, decode_tool(name, args)?),
        "self_heal_plan" | "self_heal_apply" => {
            let req: Repair = decode_tool(name, args)?;
            host.check_workspace(Some(&req.workspace_id))?;
            let result = plan(host)?;
            if name == "self_heal_plan" {
                return Ok(result);
            }
            ensure(host, "self_heal_plan")?;
            let digest = req
                .plan_sha256
                .ok_or_else(|| RuntimeError::Input("Supply planSha256".into()))?;
            if req.user_confirmed != Some(true)
                || result["planSha256"] != digest
                || result["action"] != "workspace_index"
            {
                return Err(RuntimeError::Conflict(
                    "Confirm a current index rebuild plan".into(),
                ));
            }
            ensure(host, "workspace_index")?;
            if !crate::store::full_bypass_enabled(&*host.store.connection()?, host.actor)? {
                crate::file_edit::authorize_action(
                    &host.store,
                    &req.workspace_id,
                    host.actor,
                    name,
                    "Rebuild workspace index",
                    &digest,
                    req.approval_id.as_deref(),
                )?;
            }
            let arguments = Map::from_iter([("workspaceId".into(), json!(req.workspace_id))]);
            let (child, policy) = host.admit("workspace_index", &arguments)?;
            child.call("workspace_index", arguments, &policy)?;
            let updated = super::workspace_files::index::health(&host.files, &host.store)?;
            let monitor = if current(host)?.is_some() {
                stop(
                    host,
                    Stop {
                        workspace_id: req.workspace_id,
                        watch_id: None,
                    },
                )?
            } else {
                Value::Null
            };
            Ok(json!({"repaired":updated.is_some(),"indexVersion":updated,"monitor":monitor}))
        }
        _ => Err(RuntimeError::NotFound("Unknown index operation".into())),
    }
}
