//! Child process lifecycle for tunnel executables owned by this profile host.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use reqwest::{Client, Url};
use tokio::{
    io::{AsyncReadExt, BufReader},
    process::{Child, Command},
    time::{Instant, sleep},
};
use zeroize::Zeroizing;

use crate::{
    Result, RuntimeError,
    mcp::McpHost,
    tunnel_updates::{TunnelLifecycle, TunnelState},
};

use crate::{dependencies::Provider, tunnel_ownership::TunnelOwnership};

const START_TIMEOUT: Duration = Duration::from_secs(45);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(15);

pub struct TunnelProcess {
    launch: Launch,
    mcp: McpHost,
    client: Client,
    running: Option<RunningTunnel>,
    generation: u64,
    external_or_unverified: bool,
    ownership: Option<TunnelOwnership>,
}

enum Launch {
    OpenAi {
        tunnel_id: String,
        key: Zeroizing<String>,
        mcp_url: Url,
        authorization: Zeroizing<String>,
    },
    Cloudflare {
        config: PathBuf,
    },
}

struct RunningTunnel {
    child: Child,
    _directory: tempfile::TempDir,
}

enum ReadyMarker {
    OpenAi(PathBuf),
    Cloudflare(PathBuf),
}

impl TunnelProcess {
    pub(crate) fn guarded(mut self, provider: Provider, legacy: Option<PathBuf>) -> Result<Self> {
        self.ownership = Some(TunnelOwnership::acquire(provider, legacy)?);
        Ok(self)
    }

    pub fn openai(
        tunnel_id: String,
        key: Zeroizing<String>,
        mcp_url: Url,
        bearer: &str,
        mcp: McpHost,
        external_or_unverified: bool,
    ) -> Result<Self> {
        if !valid_identity(&tunnel_id)
            || !valid_key(&key)
            || !loopback_http(&mcp_url)
            || mcp_url.path() != "/mcp"
        {
            return Err(RuntimeError::Input(
                "Invalid OpenAI Tunnel launch configuration".to_owned(),
            ));
        }
        crate::mcp_http::token_digest(bearer)?;
        Self::new(
            Launch::OpenAi {
                tunnel_id,
                key,
                mcp_url,
                authorization: Zeroizing::new(format!("Bearer {bearer}")),
            },
            mcp,
            external_or_unverified,
        )
    }

    /// Rejects a Cloudflare config that cannot be handed to the tunnel client.
    ///
    /// Split out so a tunnel start can validate the selection before it brings
    /// up the local MCP listener.
    pub fn validate_cloudflare_config(config: &Path) -> Result<()> {
        if !config.is_absolute()
            || !crate::profiles::is_regular(&std::fs::symlink_metadata(config)?)
        {
            return Err(RuntimeError::Input(
                "Choose an absolute Cloudflare config file".to_owned(),
            ));
        }
        Ok(())
    }

    pub fn cloudflare(config: &Path, mcp: McpHost, external_or_unverified: bool) -> Result<Self> {
        Self::validate_cloudflare_config(config)?;
        Self::new(
            Launch::Cloudflare {
                config: config.to_owned(),
            },
            mcp,
            external_or_unverified,
        )
    }

    fn new(launch: Launch, mcp: McpHost, external_or_unverified: bool) -> Result<Self> {
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_millis(750))
            .build()?;
        Ok(Self {
            launch,
            mcp,
            client,
            running: None,
            generation: 0,
            external_or_unverified,
            ownership: None,
        })
    }

    fn command(&self, executable: &Path, directory: &Path) -> Result<(Command, ReadyMarker)> {
        let mut command = Command::new(dunce::canonicalize(executable)?);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .env_clear()
            .current_dir(directory)
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            if let Some(root) = std::env::var_os("SystemRoot") {
                command.env("SystemRoot", root);
            }
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        match &self.launch {
            Launch::OpenAi {
                tunnel_id,
                key,
                mcp_url,
                authorization,
            } => {
                let config = directory.join("config.yaml");
                std::fs::write(&config, b"{}\n")?;
                let marker = directory.join("health.url");
                command
                    .args(["run", "--config"])
                    .arg(config)
                    .args(["--control-plane.tunnel-id", tunnel_id.as_str()])
                    .args(["--control-plane.api-key", "env:LNWJUD_TUNNEL_RUNTIME_KEY"])
                    .args(["--mcp.server-url", mcp_url.as_str()])
                    .args([
                        "--mcp.extra-headers",
                        "Authorization: env:LNWJUD_LOCAL_MCP_AUTH",
                    ])
                    .args([
                        "--mcp.discovery-extra-headers",
                        "Authorization: env:LNWJUD_LOCAL_MCP_AUTH",
                    ])
                    .args(["--health.listen-addr", "127.0.0.1:0", "--health.url-file"])
                    .arg(&marker)
                    .env("LNWJUD_TUNNEL_RUNTIME_KEY", OsStr::new(key.as_str()))
                    .env("LNWJUD_LOCAL_MCP_AUTH", OsStr::new(authorization.as_str()));
                Ok((command, ReadyMarker::OpenAi(marker)))
            }
            Launch::Cloudflare { config } => {
                let marker = directory.join("ready.pid");
                command
                    .args([
                        "tunnel",
                        "--no-autoupdate",
                        "--metrics",
                        "127.0.0.1:0",
                        "--config",
                    ])
                    .arg(config)
                    .arg("--pidfile")
                    .arg(&marker)
                    .arg("run");
                Ok((command, ReadyMarker::Cloudflare(marker)))
            }
        }
    }
}

impl TunnelLifecycle for TunnelProcess {
    fn state(&mut self) -> Result<TunnelState> {
        if let Some(runtime) = &mut self.running {
            if runtime.child.try_wait()?.is_none() {
                return Ok(TunnelState::Owned {
                    generation: self.generation,
                });
            }
            self.running = None;
        }
        if self.external_or_unverified {
            Ok(TunnelState::ExternalOrUnverified)
        } else {
            Ok(TunnelState::Stopped)
        }
    }

    async fn drain_and_stop(&mut self, expected_generation: u64) -> Result<()> {
        let drained = self.mcp.drain_calls(DRAIN_TIMEOUT).await;
        match self.state()? {
            // The tunnel exited on its own while the calls drained, so there is
            // nothing left to stop. Reporting a conflict here made `StopTunnel`
            // skip `remember_tunnel_stopped()` and the reconnect tick restart
            // the tunnel the user had just stopped.
            TunnelState::Stopped => Ok(()),
            TunnelState::Owned { generation } if generation == expected_generation => {
                let runtime = self.running.as_mut().ok_or(RuntimeError::Unavailable)?;
                runtime.child.kill().await?;
                self.running = None;
                // The child is gone either way; a drain timeout is still
                // reported so the caller knows requests were cut off.
                drained.map(|_| ())
            }
            _ => Err(RuntimeError::Conflict(
                "The tunnel process changed before it was stopped".to_owned(),
            )),
        }
    }

    async fn start_and_wait(&mut self, executable: &Path) -> Result<()> {
        if self.state()? != TunnelState::Stopped {
            return Err(RuntimeError::Conflict(
                "The tunnel already has a running or unverified process".to_owned(),
            ));
        }
        if let Some(ownership) = &self.ownership {
            ownership.confirm_available(executable).await?;
        }
        let directory = tempfile::Builder::new()
            .prefix("lnwjud-tunnel-")
            .tempdir()?;
        let (mut command, ready) = self.command(executable, directory.path())?;
        let mut child = command.spawn()?;
        if let Err(error) = wait_ready(&self.client, &mut child, &ready, START_TIMEOUT).await {
            let _ = child.kill().await;
            return Err(error);
        }
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or(RuntimeError::Unavailable)?;
        self.running = Some(RunningTunnel {
            child,
            _directory: directory,
        });
        Ok(())
    }
}

pub(crate) fn valid_identity(tunnel_id: &str) -> bool {
    tunnel_id.strip_prefix("tunnel_").is_some_and(|tail| {
        (8..=128).contains(&tail.len())
            && tail
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
    })
}

pub(crate) fn valid_key(key: &str) -> bool {
    (1..=8192).contains(&key.len()) && key == key.trim() && !key.chars().any(char::is_control)
}

fn loopback_http(url: &Url) -> bool {
    url.scheme() == "http"
        && url.port().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url
            .host_str()
            .and_then(|host| {
                host.trim_start_matches('[')
                    .trim_end_matches(']')
                    .parse::<std::net::IpAddr>()
                    .ok()
            })
            .is_some_and(|ip| ip.is_loopback())
}

async fn wait_ready(
    client: &Client,
    child: &mut Child,
    marker: &ReadyMarker,
    timeout: Duration,
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if child.try_wait()?.is_some() {
            return Err(RuntimeError::Conflict(
                "The tunnel exited before becoming ready".to_owned(),
            ));
        }
        let probe = match marker {
            ReadyMarker::Cloudflare(file) => {
                let reported = marker_text(file).await;
                reported
                    .as_deref()
                    .and_then(|text| text.parse::<u32>().ok())
                    == child.id()
            }
            ReadyMarker::OpenAi(file) => {
                if let Some(ready) = marker_text(file).await.and_then(|text| {
                    let base = Url::parse(&text).ok()?;
                    if !loopback_http(&base) || base.path() != "/" {
                        return None;
                    }
                    base.join("readyz").ok()
                }) {
                    client
                        .get(ready)
                        .send()
                        .await
                        .is_ok_and(|response| response.status() == reqwest::StatusCode::OK)
                } else {
                    false
                }
            }
        };
        if probe && child.try_wait()?.is_none() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(RuntimeError::Conflict(
                "The tunnel did not become ready before the startup deadline".to_owned(),
            ));
        }
        sleep(Duration::from_millis(125)).await;
    }
}

async fn marker_text(path: &Path) -> Option<String> {
    let file = tokio::fs::File::open(path).await.ok()?;
    let mut reader = BufReader::new(file).take(4097);
    let mut text = String::new();
    reader.read_to_string(&mut text).await.ok()?;
    (text.len() <= 4096 && !text.trim().is_empty()).then(|| text.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{files::WorkspaceFiles, store::Store};

    #[test]
    #[ignore = "launched as an isolated child by the tunnel lifecycle test"]
    fn publish_fixture_pid() {
        let Some(marker) = std::env::var_os("LNWJUD_TUNNEL_TEST_READY") else {
            return;
        };
        std::fs::write(marker, std::process::id().to_string()).expect("write fixture ready marker");
        loop {
            std::thread::park();
        }
    }

    fn mcp_host(profile: &Path, project: &Path) -> Result<McpHost> {
        let store = Store::open(profile)?;
        let workspace = store.register_workspace(project)?;
        Ok(McpHost::new(
            WorkspaceFiles::open(workspace)?,
            store,
            "tunnel-fixture",
        ))
    }

    #[tokio::test]
    async fn readiness_binds_to_the_owned_child_and_stop_checks_the_process_generation()
    -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let directory = tempfile::tempdir()?;
        let mcp = mcp_host(profile.path(), project.path())?;
        let config = profile.path().join("cloudflare.yaml");
        std::fs::write(&config, b"fixture")?;
        let mut runtime = TunnelProcess::cloudflare(&config, mcp, false)?;
        let path = directory.path().join("ready.pid");
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args([
                "--exact",
                "tunnel_process::tests::publish_fixture_pid",
                "--ignored",
            ])
            .env("LNWJUD_TUNNEL_TEST_READY", &path)
            .stdout(Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn()?;
        wait_ready(
            &runtime.client,
            &mut child,
            &ReadyMarker::Cloudflare(path),
            Duration::from_secs(5),
        )
        .await?;
        runtime.generation = 3;
        runtime.running = Some(RunningTunnel {
            child,
            _directory: directory,
        });
        assert!(runtime.drain_and_stop(2).await.is_err());
        assert_eq!(runtime.state()?, TunnelState::Owned { generation: 3 });
        runtime.drain_and_stop(3).await?;
        assert_eq!(runtime.state()?, TunnelState::Stopped);
        Ok(())
    }

    #[tokio::test]
    async fn a_tunnel_that_exited_during_the_drain_still_completes_its_stop() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let directory = tempfile::tempdir()?;
        let mcp = mcp_host(profile.path(), project.path())?;
        let config = profile.path().join("cloudflare.yaml");
        std::fs::write(&config, b"fixture")?;
        let mut runtime = TunnelProcess::cloudflare(&config, mcp, false)?;
        // No ready marker: the fixture process returns immediately, which is
        // the child state `drain_calls()` can observe when the tunnel dies
        // while the stop is draining MCP requests.
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args([
                "--exact",
                "tunnel_process::tests::publish_fixture_pid",
                "--ignored",
            ])
            .stdout(Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn()?;
        child.wait().await?;
        runtime.generation = 7;
        runtime.running = Some(RunningTunnel {
            child,
            _directory: directory,
        });

        // A conflict here made `StopTunnel` skip `remember_tunnel_stopped()`
        // and the reconnect tick restarted the tunnel one second later.
        runtime.drain_and_stop(7).await?;
        assert_eq!(runtime.state()?, TunnelState::Stopped);
        Ok(())
    }

    #[test]
    fn openai_launch_keeps_credentials_out_of_command_arguments() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let mcp = mcp_host(profile.path(), project.path())?;
        let access = "synthetic-local-access-token-value-32";
        let runtime = TunnelProcess::openai(
            "tunnel_test_fixture_1".to_owned(),
            Zeroizing::new("synthetic-runtime-key".to_owned()),
            Url::parse("http://127.0.0.1:20300/mcp").expect("test URL"),
            access,
            mcp,
            false,
        )?;
        let executable = std::env::current_exe()?;
        let (command, _) = runtime.command(&executable, profile.path())?;
        let argument_text: String = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy())
            .collect();
        assert!(!argument_text.contains("synthetic-runtime-key"));
        assert!(!argument_text.contains(access));
        assert!(argument_text.contains("Authorization: env:LNWJUD_LOCAL_MCP_AUTH"));
        assert!(!loopback_http(
            &Url::parse("http://127.0.0.1.example.test:80/").expect("test URL")
        ));
        Ok(())
    }
}
