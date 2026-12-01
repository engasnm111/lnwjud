use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, BufRead, BufReader, Read, Write},
    path::PathBuf,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

use serde::Deserialize;
use serde_json::{Value, json};

const MAX_SNAPSHOT_BYTES: u64 = 8 * 1024 * 1024;

pub struct Launch {
    pub runtime: PathBuf,
    pub data: Option<PathBuf>,
    pub legacy: Option<PathBuf>,
    pub native_root: Option<PathBuf>,
}

impl Launch {
    pub fn from_args(args: Vec<OsString>) -> io::Result<Option<Self>> {
        if args.len() == 4 && args[0] == "--runtime" && args[2] == "--data-path" {
            return Ok(Some(Self {
                runtime: PathBuf::from(&args[1]),
                data: Some(PathBuf::from(&args[3])),
                legacy: None,
                native_root: None,
            }));
        }
        let current = std::env::current_exe()?;
        let folder = current
            .parent()
            .ok_or_else(|| io::Error::other("Missing install folder"))?;
        let runtime = folder.join(if cfg!(windows) {
            "lnwjud-runtime.exe"
        } else {
            "lnwjud-runtime"
        });
        if args.is_empty()
            && !runtime.is_file()
            && current
                .file_stem()
                .is_some_and(|name| name == "lnwjud-preview-slint")
        {
            return Ok(None);
        }
        let mut launch = Self {
            runtime,
            data: None,
            legacy: None,
            native_root: None,
        };
        let (arguments, remainder) = args.as_chunks::<2>();
        if !remainder.is_empty() {
            return Err(io::Error::other("Specify a path for each profile option"));
        }
        for pair in arguments {
            if pair[0] == "--legacy-profile" && launch.legacy.is_none() {
                launch.legacy = Some(PathBuf::from(&pair[1]));
            } else if pair[0] == "--native-profile-root" && launch.native_root.is_none() {
                launch.native_root = Some(PathBuf::from(&pair[1]));
            } else {
                return Err(io::Error::other(
                    "Choose --legacy-profile or --native-profile-root",
                ));
            }
        }
        Ok(Some(launch))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActiveProfile {
    data_path: PathBuf,
}

pub struct DesktopClient {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    sequence: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub version: String,
    pub locale: String,
    pub engineering_enabled: bool,
    pub watcher: WatcherStatus,
    pub optional_providers: Vec<ProviderPreference>,
    pub workspaces: Vec<Workspace>,
    pub active_workspaces: Vec<String>,
    pub mcp_url: Option<String>,
    pub dependency_settings: BTreeMap<String, DependencySetting>,
    pub dependencies: BTreeMap<String, DependencyState>,
    pub tunnel: Option<Tunnel>,
    pub openai_tunnel_id: Option<String>,
    pub pending_approvals: Vec<PendingApproval>,
}

#[derive(Deserialize)]
pub struct WatcherStatus {
    pub phase: String,
    pub endpoint: Option<String>,
}

#[derive(Deserialize)]
pub struct ProviderPreference {
    pub provider: String,
    pub enabled: bool,
    pub supported: bool,
}

#[derive(Deserialize)]
pub struct PageView {
    pub rows: Vec<PageRow>,
    pub truncated: bool,
}

#[derive(Deserialize)]
pub struct PageRow {
    pub title: String,
    pub detail: String,
    pub status: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingApproval {
    pub approval_id: String,
    pub workspace_id: String,
    pub target: String,
    pub action: String,
}

#[derive(Deserialize)]
pub struct Tunnel {
    pub provider: String,
    pub phase: TunnelPhase,
    pub update: Option<TunnelUpdate>,
}

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum TunnelPhase {
    Preparing,
    Connecting,
    Connected,
    Restarting,
    WaitingForDownload,
    Stopped,
    Failed { code: String },
}

impl TunnelPhase {
    pub fn active(&self) -> bool {
        !matches!(self, Self::Stopped | Self::Failed { .. })
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Preparing | Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Restarting => "restarting",
            Self::WaitingForDownload => "waitingForDownload",
            Self::Stopped => "",
            Self::Failed { .. } => "failed",
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum TunnelUpdate {
    RestartRequired {
        approval: String,
        from: String,
        to: String,
    },
    Deferred {
        version: String,
    },
    Restarted {
        version: String,
    },
    RolledBack {
        version: String,
        failed: String,
    },
    CheckFailed {
        code: String,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum DependencySetting {
    Auto,
    Manual { path: String, present: bool },
}

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum DependencyState {
    Checking,
    Available { binding: RuntimeBinding },
    RetryPending,
}

#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum RuntimeBinding {
    Manual,
    Auto { staged: ManagedVersion },
}

#[derive(Deserialize)]
pub struct ManagedVersion {
    pub version: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    pub id: String,
    pub display_name: String,
    pub root_path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reply {
    request_id: u64,
    value: Option<Value>,
    error: Option<ReplyError>,
}

#[derive(Deserialize)]
struct ReplyError {
    message: String,
}

impl DesktopClient {
    pub fn connect(launch: Launch) -> io::Result<Self> {
        let path = std::fs::canonicalize(launch.runtime)?;
        let data = match launch.data {
            Some(data) => data,
            None => {
                let mut command = runtime_command(&path);
                command
                    .arg("--initialize-desktop-profile")
                    .stdin(Stdio::null());
                if let Some(source) = launch.legacy {
                    command.arg("--legacy-profile-source").arg(source);
                }
                if let Some(root) = launch.native_root {
                    command.arg("--native-profile-root").arg(root);
                }
                let prepared = command.output()?;
                if !prepared.status.success() {
                    return Err(io::Error::other(
                        String::from_utf8_lossy(&prepared.stderr).trim().to_owned(),
                    ));
                }
                serde_json::from_slice::<ActiveProfile>(&prepared.stdout)?.data_path
            }
        };
        let mut command = runtime_command(&path);
        command
            .arg("--desktop-ipc")
            .arg("--data-path")
            .arg(data)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let mut child = command.spawn()?;
        let input = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("Missing desktop input pipe"))?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("Missing desktop output pipe"))?;
        Ok(Self {
            child,
            input: Some(input),
            output: BufReader::new(output),
            sequence: 0,
        })
    }

    pub fn snapshot(&mut self) -> io::Result<Snapshot> {
        serde_json::from_value(self.send(json!({ "command": "snapshot" }))?).map_err(Into::into)
    }

    pub fn toggle_mcp(&mut self, selected: &str) -> io::Result<Snapshot> {
        let current = self.snapshot()?;
        if current.mcp_url.is_some() {
            self.send(json!({ "command": "stopMcp" }))?;
        } else {
            let project = active_project(&current, selected)?;
            self.send(json!({ "command": "startMcp", "workspaceId": project }))?;
        }
        self.snapshot()
    }

    pub fn watch_dependency(&mut self, provider: &str) -> io::Result<Snapshot> {
        self.send(json!({ "command": "watchDependency", "provider": provider }))?;
        self.snapshot()
    }

    pub fn add_project(&mut self, path: String) -> io::Result<Snapshot> {
        self.send(json!({"command": "addProject", "path": path}))?;
        self.snapshot()
    }

    pub fn set_project_access(
        &mut self,
        workspace_id: String,
        enabled: bool,
    ) -> io::Result<Snapshot> {
        self.send(json!({ "command": "setProjectAccess", "workspaceId": workspace_id, "enabled": enabled }))?;
        self.snapshot()
    }

    pub fn set_language(&mut self, thai: bool) -> io::Result<Snapshot> {
        self.send(json!({ "command": "setLocale", "locale": if thai { "th" } else { "en" } }))?;
        self.snapshot()
    }

    pub fn set_engineering_enabled(&mut self, enabled: bool) -> io::Result<Snapshot> {
        self.send(json!({ "command": "setEngineeringEnabled", "enabled": enabled }))?;
        self.snapshot()
    }

    pub fn set_optional_provider(
        &mut self,
        provider: String,
        enabled: bool,
    ) -> io::Result<Snapshot> {
        self.send(
            json!({ "command": "setOptionalProvider", "provider": provider, "enabled": enabled }),
        )?;
        self.snapshot()
    }

    pub fn set_watcher(&mut self, enabled: bool, renew_pairing: bool) -> io::Result<Snapshot> {
        self.send(json!({
            "command": "setWatcherEnabled", "enabled": enabled, "renewPairing": renew_pairing,
        }))?;
        self.snapshot()
    }

    pub fn open_watcher_pairing(&mut self) -> io::Result<Snapshot> {
        self.send(json!({ "command": "openWatcherPairing" }))?;
        self.snapshot()
    }

    pub fn page(&mut self, page: &str, workspace: &str) -> io::Result<PageView> {
        let workspace = (!workspace.is_empty()).then_some(workspace);
        serde_json::from_value(self.send(json!({
            "command": "desktopView", "page": page, "workspaceId": workspace,
        }))?)
        .map_err(Into::into)
    }

    pub fn decide_approval(&mut self, approval_id: &str, allow: bool) -> io::Result<Snapshot> {
        self.send(json!({"command": "decideApproval", "approvalId": approval_id, "allow": allow}))?;
        self.snapshot()
    }

    pub fn set_dependency_path(
        &mut self,
        provider: &str,
        path: Option<String>,
    ) -> io::Result<Snapshot> {
        let selection = match path {
            Some(path) => json!({ "mode": "manual", "path": path }),
            None => json!({ "mode": "auto" }),
        };
        self.send(
            json!({ "command": "setDependencyPath", "provider": provider, "selection": selection }),
        )?;
        self.snapshot()
    }

    pub fn configure_openai(&mut self, tunnel_id: String, key: String) -> io::Result<Snapshot> {
        self.send(
            json!({"command": "configureOpenAiTunnel", "tunnelId": tunnel_id, "runtimeKey": key}),
        )?;
        self.snapshot()
    }

    pub fn toggle_tunnel(
        &mut self,
        selected: &str,
        provider: &str,
        config: Option<String>,
    ) -> io::Result<Snapshot> {
        let current = self.snapshot()?;
        if current
            .tunnel
            .as_ref()
            .is_some_and(|tunnel| tunnel.phase.active())
        {
            self.send(json!({"command": "stopTunnel"}))?;
        } else {
            let workspace = active_project(&current, selected)?;
            self.send(json!({"command": "startTunnel", "workspaceId": workspace,
                "provider": provider, "config": config}))?;
        }
        self.snapshot()
    }

    pub fn confirm_tunnel_update(&mut self, approval: &str, restart: bool) -> io::Result<Snapshot> {
        self.send(
            json!({"command": "confirmTunnelUpdate", "approval": approval, "restart": restart}),
        )?;
        self.snapshot()
    }

    fn send(&mut self, mut request: Value) -> io::Result<Value> {
        self.sequence += 1;
        request["requestId"] = self.sequence.into();
        let input = self
            .input
            .as_mut()
            .ok_or_else(|| io::Error::other("Desktop input pipe is closed"))?;
        serde_json::to_writer(&mut *input, &request)?;
        input.write_all(b"\n")?;
        input.flush()?;

        let mut response = Vec::new();
        (&mut self.output)
            .take(MAX_SNAPSHOT_BYTES + 1)
            .read_until(b'\n', &mut response)?;
        if response.len() as u64 > MAX_SNAPSHOT_BYTES {
            return Err(io::Error::other("Desktop snapshot exceeded its size limit"));
        }
        let reply: Reply = serde_json::from_slice(&response)?;
        if reply.request_id != self.sequence {
            return Err(io::Error::other("Unexpected desktop IPC reply"));
        }
        reply.value.ok_or_else(|| {
            io::Error::other(reply.error.map_or_else(
                || "Missing desktop IPC reply".to_owned(),
                |error| error.message,
            ))
        })
    }
}

fn active_project<'a>(snapshot: &'a Snapshot, selected: &str) -> io::Result<&'a str> {
    snapshot
        .active_workspaces
        .iter()
        .find(|workspace| selected.is_empty() || workspace.as_str() == selected)
        .map(String::as_str)
        .ok_or_else(|| io::Error::other("Enable MCP access for the selected project first"))
}

fn runtime_command(path: &std::path::Path) -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

impl Drop for DesktopClient {
    fn drop(&mut self) {
        // EOF lets the profile host drain requests and close its listener.
        drop(self.input.take());
        let _ = self.child.wait();
    }
}
