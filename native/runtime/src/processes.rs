//! Managed project processes with bounded output retention.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Instant,
};

use serde_json::{Value, json};
use tokio::{
    io::AsyncReadExt,
    process::{Child, Command},
    sync::Mutex,
};
use uuid::Uuid;

use crate::{
    Result, RuntimeError,
    process_logs::{LineBuffer, LogRing, MAX_ACTIVE, MAX_TERMINAL},
    store::Store,
};

const LOG_LINES: usize = 20;

struct Managed {
    workspace_id: String,
    executable: String,
    args: Vec<String>,
    cwd: String,
    child: Child,
    #[cfg(windows)]
    tree: crate::windows_process_tree::ProcessTree,
    logs: Arc<Mutex<LogRing>>,
    started: Instant,
    state: &'static str,
    mutation: Option<crate::writer_lease::MutationPermit>,
}

#[derive(Default)]
pub(crate) struct ManagedProcesses {
    entries: Mutex<BTreeMap<String, Managed>>,
}

impl ManagedProcesses {
    pub(crate) fn refresh_all(&self) {
        if let Ok(mut entries) = self.entries.try_lock() {
            retain_processes(&mut entries);
        }
    }

    pub(crate) async fn start(
        &self,
        store: &Store,
        workspace_id: &str,
        fixture: bool,
    ) -> Result<Value> {
        // Serialize admission with MCP calls and update handoff. This guard
        // covers startup, not durable descendant termination after startup.
        let _handoff = store.mcp_handoff.try_write().map_err(|_| {
            RuntimeError::Conflict("Workspace work or update handoff is active".to_owned())
        })?;
        if store.legacy_writer_is_active(workspace_id)?
            || store.mcp_processes.has_active_in_workspace(workspace_id)?
        {
            return Err(RuntimeError::Conflict(
                "A workspace writer or managed process is still active".to_owned(),
            ));
        }
        if self.blocks_workspace_mutation(workspace_id) {
            return Err(RuntimeError::Conflict(
                "A Desktop managed process is already active in this workspace".to_owned(),
            ));
        }
        let mutation = store.enter_unleased_mutation(workspace_id)?;
        let root = workspace_root(store, workspace_id)?;
        let (executable, args) = if fixture {
            if std::env::var("LNWJUD_E2E_FIXTURE").ok().as_deref() != Some("1") {
                return Err(RuntimeError::Denied(
                    "Fixture process is only available in the desktop test harness".to_owned(),
                ));
            }
            let node = std::env::var("LNWJUD_E2E_NODE_PATH").map_err(|_| {
                RuntimeError::Input("Fixture Node executable is not configured".to_owned())
            })?;
            (
                node,
                vec![
                    "-e".to_owned(),
                    "process.stdout.write('fixture-ready\\n'); setTimeout(() => {}, 30000);"
                        .to_owned(),
                ],
            )
        } else {
            project_dev_command(&root)?
        };
        let mut command = if cfg!(windows) && !fixture {
            // npm/yarn/corepack are fixed package-manager commands that may
            // resolve to .cmd shims on Windows. No user-provided shell syntax
            // is interpolated here. The fixture is an actual executable path
            // and must instead use normal executable/argument handling.
            let mut command = Command::new("cmd.exe");
            command.args(["/D", "/S", "/C", &executable]);
            command.args(&args);
            command
        } else {
            let mut command = Command::new(&executable);
            command.args(&args);
            command
        };
        command
            .current_dir(&root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(false);
        #[cfg(windows)]
        {
            command.creation_flags(0x0800_0000);
        }
        self.spawn(mutation, workspace_id, &root, &executable, &args, command)
            .await
    }

    async fn spawn(
        &self,
        mutation: crate::writer_lease::MutationPermit,
        workspace_id: &str,
        cwd: &Path,
        executable: &str,
        args: &[String],
        mut command: Command,
    ) -> Result<Value> {
        let mut entries = self.entries.lock().await;
        retain_processes(&mut entries);
        if entries
            .values()
            .filter(|entry| !terminal(entry.state))
            .count()
            >= MAX_ACTIVE
        {
            return Err(RuntimeError::Limit(
                "Too many active managed processes".to_owned(),
            ));
        }
        #[cfg(windows)]
        let (mut child, tree) = crate::windows_process_tree::spawn_async(&mut command)
            .await
            .map_err(|error| {
                RuntimeError::Input(format!("Contained process could not be started: {error}"))
            })?;
        #[cfg(not(windows))]
        let mut child = command.spawn().map_err(|error| {
            RuntimeError::Input(format!("Process could not be started: {error}"))
        })?;
        let logs = Arc::new(Mutex::new(LogRing::default()));
        if let Some(stdout) = child.stdout.take() {
            capture(stdout, Arc::clone(&logs));
        }
        if let Some(stderr) = child.stderr.take() {
            capture(stderr, Arc::clone(&logs));
        }
        let id = Uuid::new_v4().to_string();
        let summary = json!({
            "id": id,
            "processId": id,
            "workspaceId": workspace_id,
            "sessionId": null,
            "executable": executable,
            "args": args,
            "cwd": cwd.to_string_lossy(),
            "state": "running",
            "logSummary": "",
        });
        entries.insert(
            id,
            Managed {
                workspace_id: workspace_id.to_owned(),
                executable: executable.to_owned(),
                args: args.to_vec(),
                cwd: cwd.to_string_lossy().into_owned(),
                child,
                #[cfg(windows)]
                tree,
                logs,
                started: Instant::now(),
                state: "running",
                mutation: Some(mutation),
            },
        );
        Ok(summary)
    }

    /// Synchronous admission check: an unavailable process inventory is not
    /// evidence of an idle workspace. Never block while holding the store DB.
    pub(crate) fn blocks_workspace_mutation(&self, workspace_id: &str) -> bool {
        let Ok(mut entries) = self.entries.try_lock() else {
            return true;
        };
        retain_processes(&mut entries);
        entries
            .values()
            .any(|entry| entry.workspace_id == workspace_id && !terminal(entry.state))
    }

    pub(crate) async fn has_active_in_workspace(&self, workspace_id: &str) -> bool {
        let mut entries = self.entries.lock().await;
        retain_processes(&mut entries);
        entries
            .values()
            .any(|entry| entry.workspace_id == workspace_id && !terminal(entry.state))
    }

    pub(crate) async fn list(&self) -> Vec<Value> {
        let mut entries = self.entries.lock().await;
        retain_processes(&mut entries);
        let mut summaries = Vec::new();
        for (id, entry) in entries.iter_mut() {
            refresh(entry);
            let log = entry.logs.lock().await;
            let log_summary = log
                .lines()
                .iter()
                .rev()
                .take(LOG_LINES)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n");
            summaries.push(json!({
                "id": id,
                "processId": id,
                "workspaceId": entry.workspace_id,
                "sessionId": null,
                "executable": entry.executable,
                "args": entry.args,
                "cwd": entry.cwd,
                "state": entry.state,
                "logSummary": log_summary,
            }));
        }
        summaries
    }

    pub(crate) async fn stop(&self, process_id: &str) -> Result<Value> {
        let mut entries = self.entries.lock().await;
        let Some(entry) = entries.get_mut(process_id) else {
            return Ok(json!({ "stopped": false }));
        };
        refresh(entry);
        if !terminal(entry.state) {
            #[cfg(windows)]
            if let Err(error) = entry.tree.terminate() {
                entry.state = "termination_unverified";
                return Err(error.into());
            }
            #[cfg(not(windows))]
            if let Err(error) = entry.child.start_kill() {
                if entry.child.try_wait()?.is_none() {
                    return Err(error.into());
                }
            }
            match tokio::time::timeout(std::time::Duration::from_secs(3), entry.child.wait()).await
            {
                Ok(Ok(_)) => {
                    entry.state = "stopped";
                    entry.mutation.take();
                }
                Ok(Err(error)) => {
                    entry.state = "termination_unverified";
                    return Err(error.into());
                }
                Err(_) => {
                    entry.state = "termination_unverified";
                    return Err(RuntimeError::Conflict(
                        "Process termination could not be verified".to_owned(),
                    ));
                }
            }
        }
        Ok(json!({ "stopped": true }))
    }
}

fn terminal(state: &str) -> bool {
    matches!(state, "exited" | "failed" | "stopped")
}

fn retain_processes(entries: &mut BTreeMap<String, Managed>) {
    for entry in entries.values_mut() {
        refresh(entry);
    }
    let mut completed: Vec<_> = entries
        .iter()
        .filter(|(_, entry)| terminal(entry.state))
        .map(|(id, entry)| (entry.started, id.clone()))
        .collect();
    completed.sort_unstable();
    let excess = completed.len().saturating_sub(MAX_TERMINAL);
    for (_, id) in completed.into_iter().take(excess) {
        entries.remove(&id);
    }
}

fn refresh(entry: &mut Managed) {
    if terminal(entry.state) {
        return;
    }
    match entry.child.try_wait() {
        Ok(Some(status)) => {
            #[cfg(windows)]
            match entry.tree.active() {
                Ok(false) => (),
                Ok(true) => {
                    if entry.state != "termination_unverified" {
                        entry.state = "running";
                    }
                    return;
                }
                Err(_) => {
                    entry.state = "termination_unverified";
                    return;
                }
            }
            entry.state = if status.success() { "exited" } else { "failed" };
            entry.mutation.take();
        }
        Ok(None) => entry.state = "running",
        Err(_) => entry.state = "termination_unverified",
    }
}

fn capture<R>(mut reader: R, logs: Arc<Mutex<LogRing>>)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut buffer = [0u8; 8192];
        let mut lines = LineBuffer::default();
        loop {
            match reader.read(&mut buffer).await {
                Ok(0) => break,
                Ok(count) => {
                    let mut logs = logs.lock().await;
                    lines.push(&buffer[..count], |line| logs.push(line));
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        if let Some(line) = lines.finish() {
            logs.lock().await.push(line);
        }
    });
}

fn workspace_root(store: &Store, workspace_id: &str) -> Result<PathBuf> {
    let connection = store.connection()?;
    crate::goals::verify_file_mutation_lease(&connection, workspace_id, "desktop", None)?;
    if crate::jobs::active_in_workspace(&connection, workspace_id)? {
        return Err(RuntimeError::Conflict(
            "An engineering job is still active in this workspace".to_owned(),
        ));
    }
    connection
        .query_row(
            "SELECT real_root_path FROM workspaces WHERE id = ?1 AND archived_at IS NULL",
            [workspace_id],
            |row| row.get::<_, String>(0),
        )
        .map(PathBuf::from)
        .map_err(|error| {
            if matches!(error, rusqlite::Error::QueryReturnedNoRows) {
                RuntimeError::NotFound("Workspace was not found".to_owned())
            } else {
                error.into()
            }
        })
}

fn project_dev_command(root: &Path) -> Result<(String, Vec<String>)> {
    let package = std::fs::read_to_string(root.join("package.json"))
        .map_err(|_| RuntimeError::Input("Project package.json was not found".to_owned()))?;
    let package: Value = serde_json::from_str(&package)
        .map_err(|_| RuntimeError::Input("Project package.json is invalid".to_owned()))?;
    if package["scripts"]["dev"].as_str().is_none() {
        return Err(RuntimeError::Input("Project has no dev script".to_owned()));
    }
    let command = if root.join("pnpm-lock.yaml").is_file() {
        (
            "corepack",
            vec![
                "pnpm@10.15.0".to_owned(),
                "run".to_owned(),
                "dev".to_owned(),
            ],
        )
    } else if root.join("yarn.lock").is_file() {
        ("yarn", vec!["dev".to_owned()])
    } else {
        ("npm", vec!["run".to_owned(), "dev".to_owned()])
    };
    Ok((command.0.to_owned(), command.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn desktop_process_fences_mcp_mutations_until_verified_stop() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let independent = tempfile::tempdir()?;
        let store = Arc::new(Store::open(profile.path())?);
        let workspace = store.register_workspace(project.path())?;
        let other = store.register_workspace(independent.path())?;
        {
            let db = store.connection()?;
            crate::store::write_setting(&db, "permission_profile", "full")?;
        }
        let host = crate::mcp::McpHost::new(
            crate::files::WorkspaceFiles::open(workspace.clone())?,
            store.clone(),
            "desktop-mcp-http",
        );
        let other_host = crate::mcp::McpHost::new(
            crate::files::WorkspaceFiles::open(other)?,
            store.clone(),
            "desktop-mcp-http",
        );
        let (executable, args) = if cfg!(windows) {
            (
                "ping.exe",
                vec!["-n".to_owned(), "30".to_owned(), "127.0.0.1".to_owned()],
            )
        } else {
            ("/bin/sleep", vec!["30".to_owned()])
        };
        let mut command = Command::new(executable);
        command
            .args(&args)
            .current_dir(project.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let started = store
            .desktop_processes
            .spawn(
                store.mutation_gate.enter(&workspace.id)?,
                &workspace.id,
                project.path(),
                executable,
                &args,
                command,
            )
            .await?;
        let id = started["id"].as_str().unwrap();
        let call = |name: &str, args: Value| {
            host.invoke(name.to_owned(), args.as_object().unwrap().clone())
        };
        let shell = call("shell", json!({"command":"echo marker > shell.txt"})).await;
        let write = call("write_file", json!({"path":"write.txt","content":"marker"})).await;
        let other_write = other_host
            .invoke(
                "write_file".to_owned(),
                json!({"path":"other.txt","content":"marker"})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .await;
        let stopped = store.desktop_processes.stop(id).await?;
        assert_eq!(stopped["stopped"], true);
        assert_eq!(
            shell.structured_content.unwrap()["error"]["code"],
            "CONFLICT"
        );
        assert_eq!(
            write.structured_content.unwrap()["error"]["code"],
            "CONFLICT"
        );
        assert!(!project.path().join("shell.txt").exists());
        assert!(!project.path().join("write.txt").exists());
        assert!(!other_write.is_error.unwrap_or_default(), "{other_write:?}");
        assert!(independent.path().join("other.txt").exists());
        let after = call("write_file", json!({"path":"write.txt","content":"marker"})).await;
        assert!(!after.is_error.unwrap_or_default(), "{after:?}");
        assert_eq!(
            std::fs::read_to_string(project.path().join("write.txt"))?,
            "marker"
        );
        Ok(())
    }

    #[tokio::test]
    async fn desktop_start_rejects_unreconciled_migrated_writer() -> Result<()> {
        let generation = tempfile::tempdir()?;
        let legacy = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let data = generation.path().join("profile");
        let store = Store::open(&data)?;
        let workspace = store.register_workspace(project.path())?;
        let source = dunce::canonicalize(legacy.path())?;
        std::fs::write(
            generation.path().join("prepared.json"),
            serde_json::to_vec(&json!({
                "preparedDataPath": dunce::canonicalize(&data)?,
                "sourceDataPath": source,
            }))
            .unwrap(),
        )?;
        let database = rusqlite::Connection::open(source.join("workspace-writer-leases.sqlite"))?;
        database.execute_batch(
            "CREATE TABLE workspace_writer_calls (workspace_id TEXT NOT NULL);
             CREATE TABLE workspace_writer_leases (
               workspace_id TEXT NOT NULL, lease_id TEXT, expires_at INTEGER NOT NULL
             );",
        )?;
        database.execute(
            "INSERT INTO workspace_writer_leases VALUES (?1, 'legacy-owner', 4102444800000)",
            [&workspace.id],
        )?;
        let manager = ManagedProcesses::default();
        assert!(matches!(
            manager.start(&store, &workspace.id, false).await,
            Err(RuntimeError::Conflict(_))
        ));
        assert!(manager.list().await.is_empty());
        database.execute("DELETE FROM workspace_writer_leases", [])?;
        assert!(matches!(
            manager.start(&store, &workspace.id, false).await,
            Err(RuntimeError::Input(_))
        ));
        Ok(())
    }
}
