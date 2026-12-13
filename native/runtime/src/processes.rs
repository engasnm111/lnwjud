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
    activity: Arc<crate::process_activity::Activity>,
    child: Child,
    #[cfg(windows)]
    tree: crate::windows_process_tree::ProcessTree,
    logs: Arc<Mutex<LogRing>>,
    started: Instant,
    exit_code: Option<i32>,
    state: &'static str,
    mutation: Option<crate::mutation_gate::MutationPermit>,
}

#[derive(Default)]
pub(crate) struct ManagedProcesses {
    entries: Mutex<BTreeMap<String, Managed>>,
    pub(crate) events: crate::process_activity::Events,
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
        if store.mcp_processes.has_active_in_workspace(workspace_id)? {
            return Err(RuntimeError::Conflict(
                "A workspace writer or managed process is still active".to_owned(),
            ));
        }
        if self.blocks_workspace_mutation(workspace_id) {
            return Err(RuntimeError::Conflict(
                "A Desktop managed process is already active in this workspace".to_owned(),
            ));
        }
        let mutation = store.enter_mutation(workspace_id)?;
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
        mutation: crate::mutation_gate::MutationPermit,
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
        #[cfg(unix)]
        crate::shell::isolate_process_group(command.as_std_mut());
        #[cfg(not(windows))]
        let mut child = command.spawn().map_err(|error| {
            RuntimeError::Input(format!("Process could not be started: {error}"))
        })?;
        let id = Uuid::new_v4().to_string();
        let label = Path::new(executable)
            .file_name()
            .and_then(|v| v.to_str())
            .unwrap_or("process");
        let label: String = label.chars().filter(|c| !c.is_control()).take(96).collect();
        let activity = self.events.start(&id, workspace_id, None, &label);
        let logs = Arc::new(Mutex::new(LogRing::default()));
        if let Some(stdout) = child.stdout.take() {
            capture(stdout, Arc::clone(&logs), activity.clone(), false);
        }
        if let Some(stderr) = child.stderr.take() {
            capture(stderr, Arc::clone(&logs), activity.clone(), true);
        }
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
                activity,
                child,
                #[cfg(windows)]
                tree,
                logs,
                started: Instant::now(),
                exit_code: None,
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
                "exitCode":entry.exit_code,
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
        if terminal(entry.state) {
            return Ok(json!({"stopped":false}));
        }
        {
            #[cfg(windows)]
            let termination = entry.tree.terminate();
            #[cfg(unix)]
            let termination = entry
                .child
                .id()
                .ok_or_else(|| std::io::Error::other("Process already reaped"))
                .and_then(crate::shell::signal_process_group);
            #[cfg(not(any(windows, unix)))]
            let termination = entry.child.start_kill();
            if let Err(error) = termination {
                if entry.state != "termination_unverified" {
                    entry.activity.record("termination_unverified", None);
                }
                entry.state = "termination_unverified";
                return Err(error.into());
            }
            match tokio::time::timeout(std::time::Duration::from_secs(3), entry.child.wait()).await
            {
                Ok(Ok(_)) => {
                    entry.state = "stopped";
                    entry.activity.record("stopped", None);
                    entry.mutation.take();
                }
                Ok(Err(error)) => {
                    if entry.state != "termination_unverified" {
                        entry.activity.record("termination_unverified", None);
                    }
                    entry.state = "termination_unverified";
                    return Err(error.into());
                }
                Err(_) => {
                    if entry.state != "termination_unverified" {
                        entry.activity.record("termination_unverified", None);
                    }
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
                    if entry.state != "termination_unverified" {
                        entry.activity.record("termination_unverified", None);
                    }
                    entry.state = "termination_unverified";
                    return;
                }
            }
            entry.state = if status.success() { "exited" } else { "failed" };
            entry.exit_code = status.code();
            entry.activity.record(entry.state, status.code());
            entry.mutation.take();
        }
        Ok(None) => entry.state = "running",
        Err(_) => entry.state = "termination_unverified",
    }
}

fn capture<R>(
    mut reader: R,
    logs: Arc<Mutex<LogRing>>,
    activity: Arc<crate::process_activity::Activity>,
    stderr: bool,
) where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut buffer = [0u8; 8192];
        let mut lines = LineBuffer::default();
        loop {
            match reader.read(&mut buffer).await {
                Ok(0) => break,
                Ok(count) => {
                    activity.output(stderr);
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
    if crate::jobs::active_in_workspace(&connection, workspace_id)? {
        return Err(RuntimeError::Conflict(
            "An engineering job is still active in this workspace".to_owned(),
        ));
    }
    connection
        .query_row(
            "SELECT real_root_path FROM registered_workspaces WHERE id = ?1 AND archived_at IS NULL",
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

    #[cfg(unix)]
    #[tokio::test]
    async fn stops_the_managed_process_group() -> Result<()> {
        use std::io::{ErrorKind, Read};
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        use std::time::Duration;

        async fn wait_for_pipe(reader: &mut std::fs::File, expected: usize) {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    match reader.read(&mut [0]) {
                        Ok(bytes) if bytes == expected => break,
                        Ok(_) => {}
                        Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                        Err(error) => panic!("{error}"),
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("expected a ready child before Stop and EOF afterwards");
        }

        for desktop in [true, false] {
            let profile = tempfile::tempdir()?;
            let project = tempfile::tempdir()?;
            let store = Arc::new(Store::open(profile.path())?);
            let workspace = store.register_workspace(project.path())?;
            let root = &workspace.real_root_path;
            // Only the grandchild holds the writer. EOF proves it exited even on
            // hosts where a zombie still answers a signal-0 probe.
            let pipe = root.join("child.pipe");
            assert!(Command::new("mkfifo").arg(&pipe).status().await?.success());
            let mut reader = std::fs::File::options()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&pipe)?;
            let fixture = root.join("fixture");
            std::fs::write(
                &fixture,
                "#!/bin/sh\n(printf x; exec /bin/sleep 30) > child.pipe &\nwait\n",
            )?;
            std::fs::set_permissions(&fixture, std::fs::Permissions::from_mode(0o700))?;
            let host = crate::mcp::McpHost::new(
                crate::files::WorkspaceFiles::open(workspace.clone())?,
                store.clone(),
                "desktop-mcp-http",
            );
            let db = store.connection()?;
            crate::store::write_setting(&db, "permission_profile", "full")?;
            crate::store::write_setting(&db, "desktop_full_bypass_all", "true")?;
            drop(db);
            let call = |name: &str, args: Value| {
                host.invoke(name.to_owned(), args.as_object().unwrap().clone())
            };
            let started = if desktop {
                let mut command = Command::new(&fixture);
                command.current_dir(root);
                store
                    .desktop_processes
                    .spawn(
                        store.mutation_gate.enter(&workspace.id)?,
                        &workspace.id,
                        root,
                        "fixture",
                        &[],
                        command,
                    )
                    .await?
            } else {
                call("process_start", json!({"executable":fixture}))
                    .await
                    .structured_content
                    .unwrap()
            };
            let id = started["processId"].as_str().unwrap();
            wait_for_pipe(&mut reader, 1).await;
            let stopped = if desktop {
                store.desktop_processes.stop(id).await?
            } else {
                call("process_stop", json!({"processId":id}))
                    .await
                    .structured_content
                    .unwrap()
            };
            assert_eq!(stopped["stopped"], true);
            wait_for_pipe(&mut reader, 0).await;
        }
        Ok(())
    }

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
}
