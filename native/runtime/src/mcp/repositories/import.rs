use super::*;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};
use uuid::Uuid;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Start {
    workspace_id: String,
    url: String,
    commit: String,
    destination: String,
    request_id: String,
    approval_id: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Handle {
    workspace_id: String,
    task_id: String,
}

type Active = HashMap<String, Arc<AtomicBool>>;
fn running() -> Result<std::sync::MutexGuard<'static, Active>> {
    static LIVE: OnceLock<Mutex<Active>> = OnceLock::new();
    LIVE.get_or_init(Default::default)
        .lock()
        .map_err(|_| RuntimeError::Unavailable)
}
fn public_repository(url: &str) -> bool {
    let Some(pair) = url
        .strip_prefix("https://github.com/")
        .and_then(|v| v.split_once('/'))
    else {
        return false;
    };
    label(pair.0) && label(pair.1.strip_suffix(".git").unwrap_or(pair.1))
}
fn key(h: &McpHost, id: &str) -> Result<String> {
    let uuid = Uuid::parse_str(id)
        .map_err(|_| RuntimeError::Input("Use a UUID import requestId".into()))?;
    Ok(format!(
        "native_import_{}",
        digest(json!([h.files.workspace().id, h.actor, uuid.to_string()]).to_string())
    ))
}
fn previous(store: &Store, key: &str) -> Result<Option<Value>> {
    store
        .setting(key)?
        .map(|v| serde_json::from_str(&v).map_err(|_| conflict()))
        .transpose()
}
fn view(key: &str, mut saved: Value) -> Result<Value> {
    if saved["state"] == "running" && !running()?.contains_key(key) {
        saved["state"] = json!("unknown")
    }
    let object = saved.as_object_mut().ok_or_else(conflict)?;
    object.remove("owner");
    object.remove("binding");
    Ok(saved)
}
pub(super) fn inspect(h: &McpHost, req: Handle, cancel: bool) -> Result<Value> {
    h.check_workspace(Some(&req.workspace_id))?;
    let key = key(h, &req.task_id)?;
    let mut saved = previous(&h.store, &key)?
        .ok_or_else(|| RuntimeError::NotFound("Import was not found".into()))?;
    if cancel && saved["state"] == "running" {
        if saved["owner"] != owner(h) {
            return Err(RuntimeError::Denied(
                "An import can only be cancelled from its own session".into(),
            ));
        }
        if let Some(flag) = running()?.get(&key) {
            flag.store(true, Ordering::Release);
            saved["cancelRequested"] = json!(true);
        }
    }
    view(&key, saved)
}
pub(super) fn start(h: &McpHost, req: Start) -> Result<Value> {
    h.check_workspace(Some(&req.workspace_id))?;
    if !public_repository(&req.url) || !oid(&req.commit) || !label(&req.destination) {
        return Err(RuntimeError::Input(
            "Supply a public GitHub HTTPS URL, a full commit SHA and a new directory name".into(),
        ));
    }
    let key = key(h, &req.request_id)?;
    let leaf = h.files.scoped_path(Path::new(&req.destination))?;
    let root = &h.files.workspace().real_root_path;
    let target = root.join(leaf);
    let binding = digest(json!([req.url, req.commit, req.destination, req.request_id]).to_string());
    if let Some(saved) = previous(&h.store, &key)? {
        if saved["binding"] != binding {
            return Err(conflict());
        }
        return view(&key, saved);
    }
    if target.try_exists()? || dunce::canonicalize(root)? != *root {
        return Err(conflict());
    }
    authorize(
        h,
        "git_clone_safe",
        &format!("{} @ {} → {}", req.url, req.commit, req.destination),
        &binding,
        req.approval_id.as_deref(),
    )?;
    h.verify_idle_workspace()?;
    let permit = h.store.enter_mutation(&req.workspace_id)?;
    h.verify_idle_workspace()?;
    let mut saved = json!({"taskId":req.request_id,"destination":req.destination,"commit":req.commit,
        "state":"running","owner":owner(h),"binding":binding});
    let stop = Arc::new(AtomicBool::new(false));
    {
        let mut active = running()?;
        if active.len() >= 3 {
            return Err(RuntimeError::Limit(
                "Wait for an active import to finish".into(),
            ));
        }
        let inserted = h.store.connection()?.execute(
            "INSERT OR IGNORE INTO settings (key,value) VALUES (?1,?2)",
            [&key, &saved.to_string()],
        )?;
        if inserted != 1 {
            return Err(conflict());
        }
        active.insert(key.clone(), stop.clone());
    }
    let store = h.store.clone();
    let files = h.files.clone();
    let ack = view(&key, saved.clone())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let result = (|| {
            if stop.load(Ordering::Acquire) {
                return Err(conflict());
            }
            files.directory().create_dir(&req.destination)?;
            if dunce::canonicalize(&target)? != target {
                return Err(conflict());
            }
            clone(&req, &target, &stop)
        })();
        saved["state"] = json!(if result.is_ok() {
            "completed"
        } else if stop.load(Ordering::Acquire) {
            "cancelled"
        } else {
            "failed"
        });
        if let Ok(db) = store.connection() {
            let _ = store::write_setting(&db, &key, &saved.to_string());
        }
        if let Ok(mut active) = running() {
            active.remove(&key);
        }
    });
    Ok(ack)
}
fn clone(req: &Start, target: &PathBuf, stop: &AtomicBool) -> Result<()> {
    let repo = git2::Repository::init_opts(
        target,
        git2::RepositoryInitOptions::new()
            .external_template(false)
            .no_reinit(true),
    )
    .map_err(|_| conflict())?;
    repo.remote("origin", &req.url).map_err(|_| conflict())?;
    run(
        git_command(target)?.args([
            "fetch",
            "--depth=1",
            "--no-tags",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            &req.url,
            &req.commit,
        ]),
        stop,
    )?;
    if stop.load(Ordering::Acquire) || dunce::canonicalize(target)? != *target {
        return Err(conflict());
    }
    let id = git2::Oid::from_str(&req.commit).map_err(|_| conflict())?;
    repo.find_commit(id).map_err(|_| conflict())?;
    run(
        git_command(target)?.args(["checkout", "--detach", &req.commit]),
        stop,
    )?;
    if repo.head().ok().and_then(|r| r.target()) != Some(id)
        || !repo.head_detached().map_err(|_| conflict())?
    {
        return Err(conflict());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_clean_public_urls_and_simple_child_names() {
        assert!(public_repository("https://github.com/example/project.git"));
        for address in [
            "http://github.com/me/demo",
            "https://user@github.com/me/demo",
            "https://github.com/me/demo?q=1",
            "https://github.com/me/../demo",
            "file:///repo",
            "-c",
            "https://github.com/me/demo#branch",
        ] {
            assert!(!public_repository(address))
        }
        for name in [
            "../other",
            "C:/file",
            ".git",
            "--config",
            "file:stream",
            "bad\\name",
        ] {
            assert!(!label(name))
        }
    }
}
