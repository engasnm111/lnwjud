//! Remote MCP connectivity status and the managed ngrok process.

mod gateway;
#[cfg(windows)]
mod legacy_windows;
mod oauth;

use std::{
    future::Future,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use crate::mcp::McpHost;
#[cfg(unix)]
use crate::unix_vault::Vault;
use gateway::Gateway;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
    sync::{Mutex, watch},
    task::JoinHandle,
};
use zeroize::Zeroizing;

use crate::{
    Result, RuntimeError,
    store::{Store, parse_flag, setting_from, write_setting},
};

const TOKEN_FILE: &str = "ngrok-authtoken.secret";
const TRANSPORT: &str = "remote_mcp_transport";
const ORIGIN: &str = "remote_mcp_public_origin";
const NGROK_ORIGIN: &str = "remote_mcp_ngrok_origin";
pub(crate) const EXTERNAL_ORIGIN: &str = "remote_mcp_external_origin";
const AUTOSTART: &str = "remote_mcp_autostart";
pub(crate) const GATEWAY_PORT: &str = "remote_mcp_gateway_port";
pub(crate) const DESIRED: &str = "remote_mcp_desired_running";
const PUBLIC_GATEWAY_UNAVAILABLE: &str =
    "Public Remote MCP requires an active local MCP host and a verified OAuth gateway.";
/// Upper bound for one attempt's provider I/O. The caller used to wrap the
/// whole start in `timeout()`, which dropped the future and leaked whatever it
/// had already created. The deadline now lives inside the attempt so the
/// attempt can reclaim its own gateway and child before reporting failure.
const READY_DEADLINE: Duration = Duration::from_secs(24);

fn cancelled_start() -> RuntimeError {
    RuntimeError::Conflict("Remote MCP start was cancelled before it completed.".to_owned())
}

/// Runs `work` unless a newer start or a close has taken ownership away from
/// this attempt.
async fn unless_cancelled<T>(
    cancelled: &mut watch::Receiver<u64>,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::select! {
        biased;
        result = work => result,
        // Err means the sender is gone, which is also a cancellation.
        _ = cancelled.changed() => Err(cancelled_start()),
    }
}

pub(crate) struct RemoteMcp {
    inner: Mutex<Inner>,
    /// Wakes an attempt that is waiting on provider I/O without holding
    /// [`RemoteMcp::inner`]. `close()` and a newer `start()` use it to take
    /// ownership away from that attempt, which then reclaims the gateway and
    /// ngrok child it still owns.
    cancel: watch::Sender<u64>,
}

impl Default for RemoteMcp {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            cancel: watch::channel(0).0,
        }
    }
}

#[derive(Default)]
struct Inner {
    state: Option<&'static str>,
    message: Option<String>,
    gateway: Option<Gateway>,
    ngrok: Option<Child>,
    /// Drains the ngrok log stream that carries the assigned public origin.
    ngrok_log: Option<JoinHandle<()>>,
    retry_after: Option<Instant>,
    retry_attempts: u32,
    public_route_check: Option<tokio::task::JoinHandle<Result<()>>>,
    next_public_route_check: Option<Instant>,
    public_route_failures: u8,
    /// Incremented by every `start()`/`close()` so an attempt that finishes
    /// late can tell it no longer owns the published provider state.
    attempt: u64,
}
impl Inner {
    async fn close(&mut self) {
        if let Some(check) = self.public_route_check.take() {
            check.abort();
        }
        self.next_public_route_check = None;
        self.public_route_failures = 0;
        if let Some(log) = self.ngrok_log.take() {
            log.abort();
        }
        if let Some(gateway) = self.gateway.take() {
            gateway.close().await;
        }
        if let Some(mut child) = self.ngrok.take() {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
        }
    }
}

/// Resources one start attempt created but has not published yet.
///
/// The attempt owns them until it confirms it still owns the provider, so every
/// failure, cancellation and readiness timeout can give them back instead of
/// leaking a bound gateway port or an unreaped ngrok child.
#[derive(Default)]
struct Established {
    gateway: Option<Gateway>,
    ngrok: Option<Child>,
    ngrok_log: Option<JoinHandle<()>>,
    origin: String,
}

impl Established {
    async fn reclaim(mut self) {
        if let Some(log) = self.ngrok_log.take() {
            log.abort();
        }
        if let Some(gateway) = self.gateway.take() {
            gateway.close().await;
        }
        if let Some(mut child) = self.ngrok.take() {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
        }
    }
}

impl RemoteMcp {
    #[cfg(windows)]
    pub(crate) fn initialize_legacy(&self, store: &Store) {
        let message = match legacy_windows::migrate(store) {
            Ok(true) => Some("Legacy Remote MCP settings and available ngrok credentials migrated. Authorize ChatGPT once on the selected public origin.".to_owned()),
            Ok(false) => None,
            Err(_) => Some("Legacy Remote MCP settings could not be imported. Original files are unchanged; review the provider settings and save the authtoken again if needed.".to_owned()),
        };
        if let Some(message) = message
            && let Ok(mut inner) = self.inner.try_lock()
        {
            inner.message = Some(message);
        }
    }

    pub(crate) async fn status(
        &self,
        store: &Store,
        local_mcp_url: Option<String>,
    ) -> Result<Value> {
        let (transport, origin, desired, gateway_port) = persisted(store)?;
        let ngrok = ngrok_path(store);
        let has_token = token_path(store).is_file();
        let (state, message, local_gateway, public_url, protected, connected) = {
            let mut inner = self.inner.lock().await;
            let provider_exited = inner
                .ngrok
                .as_mut()
                .is_some_and(|child| !matches!(child.try_wait(), Ok(None)));
            let gateway_exited = inner
                .gateway
                .as_ref()
                .is_some_and(|gateway| !gateway.running());
            if provider_exited
                || gateway_exited
                || (inner.state == Some("running") && local_mcp_url.is_none())
            {
                inner.close().await;
                inner.state = Some("error");
                inner.message = Some("Remote MCP transport stopped. Start it again after the local MCP host is available.".to_owned());
            }
            let gateway = inner.gateway.as_ref().filter(|gateway| gateway.running());
            let public_url = gateway
                .and_then(|g| g.origin())
                .map(|origin| format!("{origin}/mcp"));
            (
                inner.state.unwrap_or("stopped"),
                inner.message.clone(),
                gateway.map(|g| g.local_url.clone()),
                public_url,
                gateway.is_some(),
                gateway.is_some_and(|g| g.connected()),
            )
        };
        let gateway = matches!(transport.as_str(), "cloudflare" | "custom")
            .then(|| gateway_port.map(|port| format!("http://127.0.0.1:{port}")))
            .flatten();
        let installer = (transport == "ngrok").then(ngrok_installer).flatten();
        Ok(json!({
            "state": state,
            "provider": transport,
            "transport": transport,
            "installed": if transport == "ngrok" { ngrok.is_some() } else { true },
            "automaticInstallAvailable": installer.is_some(),
            "automaticInstallMethod": installer.as_ref().map(|installer| installer.method),
            "hasAuthtoken": has_token,
            "ngrokPath": if transport == "ngrok" { ngrok.map(|path| path.to_string_lossy().into_owned()) } else { None },
            "localMcpUrl": local_mcp_url,
            "localGatewayUrl": local_gateway,
            "configuredGatewayUrl": gateway,
            "publicMcpUrl": public_url,
            "configuredPublicOrigin": origin,
            "oauthProtected": protected,
            "oauthConnected": connected,
            "autoStartEnabled": desired,
            "message": message,
        }))
    }

    pub(crate) async fn install(
        &self,
        store: &Store,
        local_mcp_url: Option<String>,
    ) -> Result<Value> {
        let (transport, _, _, _) = persisted(store)?;
        if transport != "ngrok" {
            return Err(RuntimeError::Input(
                "ngrok installation is available only when the Remote MCP transport is set to ngrok."
                    .to_owned(),
            ));
        }
        let mut inner = self.inner.lock().await;
        if ngrok_path(store).is_some() {
            inner.message = Some("ngrok is already installed".to_owned());
            drop(inner);
            return self.status(store, local_mcp_url).await;
        }
        if matches!(inner.state, Some("running" | "starting" | "installing")) {
            return Err(RuntimeError::Conflict(
                "Stop Remote MCP before installing its provider.".to_owned(),
            ));
        }
        let installer = ngrok_installer().ok_or_else(|| RuntimeError::Input(
            "No supported automatic ngrok installer was found. Download ngrok from the official provider.".to_owned(),
        ))?;
        inner.state = Some("installing");
        inner.message = Some(format!("Installing ngrok with {}…", installer.name));
        drop(inner);
        let result = tokio::time::timeout(
            Duration::from_secs(180),
            Command::new(installer.executable)
                .args(installer.arguments)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .status(),
        )
        .await;
        let mut inner = self.inner.lock().await;
        if inner.state != Some("installing") {
            drop(inner);
            return self.status(store, local_mcp_url).await;
        }
        inner.state = Some("stopped");
        inner.message = Some(if ngrok_path(store).is_some() {
            format!(
                "ngrok is available after installation with {}.",
                installer.name
            )
        } else if matches!(result, Ok(Ok(status)) if status.success()) {
            "The installer finished, but lnwjud could not find the ngrok executable.".to_owned()
        } else {
            "ngrok installation did not complete. Download ngrok from the official provider and retry.".to_owned()
        });
        drop(inner);
        self.status(store, local_mcp_url).await
    }

    pub(crate) async fn save_token(
        &self,
        store: &Store,
        local_mcp_url: Option<String>,
        token: &str,
    ) -> Result<Value> {
        let token = token.trim();
        if token.len() < 16 || token.chars().any(char::is_whitespace) {
            return Err(RuntimeError::Input(
                "Enter a valid ngrok authtoken".to_owned(),
            ));
        }
        let directory = store.profile_dir().join("remote-mcp");
        std::fs::create_dir_all(&directory)?;
        let path = directory.join(TOKEN_FILE);
        #[cfg(unix)]
        let previous = std::fs::read_to_string(&path).ok();
        let sealed = seal(token).await?;
        let mut staged = tempfile::NamedTempFile::new_in(&directory)?;
        use std::io::Write;
        staged.write_all(sealed.as_bytes())?;
        staged.as_file().sync_all()?;
        let stored = staged.persist(&path).map_err(|error| error.error);
        #[cfg(unix)]
        if stored.is_err() {
            Vault::RemoteMcp.forget(&sealed).await;
        } else if let Some(previous) = previous {
            Vault::RemoteMcp.forget(previous.trim()).await;
        }
        stored?;
        let mut inner = self.inner.lock().await;
        inner.message = Some("ngrok authtoken saved securely.".to_owned());
        drop(inner);
        self.status(store, local_mcp_url).await
    }

    pub(crate) async fn set_origin(
        &self,
        store: &Store,
        local_mcp_url: Option<String>,
        origin: &str,
    ) -> Result<Value> {
        let (transport, _, _, _) = persisted(store)?;
        if transport == "local" {
            return Err(RuntimeError::Input(
                "Local MCP does not use a public origin. Select ngrok, Cloudflare, or Custom URL first."
                    .to_owned(),
            ));
        }
        let normalized = normalize_origin(origin)?;
        if self.inner.lock().await.state == Some("running") {
            return Err(RuntimeError::Conflict(
                "Stop Remote MCP before changing its public origin.".to_owned(),
            ));
        }
        {
            let mut connection = store.connection()?;
            let transaction = connection.transaction()?;
            let key = origin_key(&transport).ok_or(RuntimeError::Unavailable)?;
            match normalized {
                Some(ref origin) => {
                    write_setting(&transaction, key, origin)?;
                    write_setting(&transaction, ORIGIN, origin)?;
                }
                None => {
                    // Empty dedicated value is an intentional clear, not a legacy fallback.
                    write_setting(&transaction, key, "")?;
                    transaction.execute("DELETE FROM settings WHERE key = ?1", [ORIGIN])?;
                }
            }
            transaction.commit()?;
        }
        let message = match (&normalized, transport.as_str()) {
            (None, "ngrok") => {
                "Static ngrok domain cleared. Remote MCP will let ngrok choose the public URL at startup."
            }
            (Some(_), "ngrok") => {
                "Remote MCP will request the saved origin on the next ngrok start."
            }
            (None, _) => {
                "External public URL cleared. Configure an HTTPS public origin before starting this transport."
            }
            (Some(_), _) => {
                "External public origin saved. Configure the external proxy to forward to the stable local gateway URL shown by lnwjud."
            }
        };
        let mut inner = self.inner.lock().await;
        inner.message = Some(message.to_owned());
        drop(inner);
        self.status(store, local_mcp_url).await
    }

    pub(crate) async fn set_transport(
        &self,
        store: &Store,
        local_mcp_url: Option<String>,
        transport: &str,
    ) -> Result<Value> {
        if !matches!(transport, "ngrok" | "cloudflare" | "custom" | "local") {
            return Err(RuntimeError::Input(
                "Unknown Remote MCP transport".to_owned(),
            ));
        }
        {
            let inner = self.inner.lock().await;
            if matches!(inner.state, Some("running" | "starting" | "installing")) {
                return Err(RuntimeError::Conflict(
                    "Stop MCP connectivity before changing the transport.".to_owned(),
                ));
            }
        }
        {
            let (previous, previous_origin, _, _) = persisted(store)?;
            let mut connection = store.connection()?;
            let transaction = connection.transaction()?;
            if let Some(key) = origin_key(&previous)
                && setting_from(&transaction, key)?.is_none()
            {
                write_setting(&transaction, key, previous_origin.as_deref().unwrap_or(""))?;
            }
            write_setting(&transaction, TRANSPORT, transport)?;
            let next_origin = if let Some(key) = origin_key(transport) {
                setting_from(&transaction, key)?.filter(|s| !s.is_empty())
            } else {
                None
            };
            if let Some(origin) = next_origin {
                write_setting(&transaction, ORIGIN, &origin)?;
            } else {
                transaction.execute("DELETE FROM settings WHERE key = ?1", [ORIGIN])?;
            }
            if matches!(transport, "cloudflare" | "custom") {
                let existing = setting_from(&transaction, GATEWAY_PORT)?
                    .and_then(|value| value.parse::<u16>().ok())
                    .filter(|port| *port != 0);
                if existing.is_none() {
                    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
                    let port = listener.local_addr()?.port();
                    write_setting(&transaction, GATEWAY_PORT, &port.to_string())?;
                }
            }
            transaction.commit()?;
        }
        let message = match transport {
            "ngrok" => "ngrok selected. Save an authtoken before starting Remote MCP.",
            "cloudflare" => {
                "Cloudflare selected. Configure an HTTPS public origin that forwards to the local gateway."
            }
            "custom" => {
                "Custom URL selected. Configure the external proxy to forward to the local gateway."
            }
            _ => "Local MCP selected. Remote MCP exposes the existing loopback listener only.",
        };
        let mut inner = self.inner.lock().await;
        inner.message = Some(message.to_owned());
        drop(inner);
        self.status(store, local_mcp_url).await
    }

    pub(crate) async fn start(
        &self,
        store: &Store,
        local_mcp_url: Option<String>,
        host: Option<McpHost>,
    ) -> Result<Value> {
        let status = self.status(store, local_mcp_url.clone()).await?;
        if status["state"] == "running" {
            return Ok(status);
        }
        let local = local_mcp_url.ok_or_else(|| {
            RuntimeError::Input(
                "Local MCP is unavailable. Start the lnwjud MCP listener first.".to_owned(),
            )
        })?;
        let (transport, origin, _, gateway_port) = persisted(store)?;
        // Take ownership of the attempt and release `inner` before any provider
        // I/O. Holding it across the start blocked `status()`, `stop()` and
        // `close()` for up to 30s, so the panel froze and a stop could not
        // interrupt a start that was still waiting on ngrok.
        let attempt = {
            let mut inner = self.inner.lock().await;
            if inner.state == Some("installing") {
                return Err(RuntimeError::Conflict(
                    "Wait for the Remote MCP provider installation to finish.".to_owned(),
                ));
            }
            inner.close().await;
            inner.attempt = inner.attempt.wrapping_add(1);
            inner.state = Some("starting");
            inner.message = Some("Starting Remote MCP…".to_owned());
            inner.attempt
        };
        // Wake an older attempt that is still waiting on provider I/O. This
        // attempt subscribes afterwards, so the notification cannot cancel it.
        self.cancel
            .send_modify(|value| *value = value.wrapping_add(1));
        let mut cancelled = self.cancel.subscribe();

        // The resources stay in this frame rather than inside the timed future,
        // so a readiness timeout reclaims them instead of dropping them
        // mid-flight. A caller-side `timeout()` used to drop this future and
        // leak the bound gateway port and the unreaped ngrok child.
        let mut established = Established::default();
        let readiness = tokio::time::timeout(
            READY_DEADLINE,
            self.establish(
                store,
                &transport,
                &origin,
                gateway_port,
                host,
                &mut cancelled,
                &mut established,
            ),
        )
        .await;
        let outcome = match readiness {
            Ok(result) => result,
            Err(_) => Err(RuntimeError::Conflict(
                "Remote MCP provider readiness timed out.".to_owned(),
            )),
        };
        match outcome {
            Ok(()) => {
                let mut inner = self.inner.lock().await;
                if inner.attempt != attempt {
                    drop(inner);
                    established.reclaim().await;
                    return Err(cancelled_start());
                }
                if established.gateway.is_some()
                    && let Err(error) =
                        persist_ready_gateway(store, &transport, &established.origin)
                {
                    inner.state = Some("error");
                    inner.message = Some(error.to_string());
                    drop(inner);
                    established.reclaim().await;
                    return Err(error);
                }
                inner.gateway = established.gateway.take();
                inner.ngrok = established.ngrok.take();
                inner.ngrok_log = established.ngrok_log.take();
                inner.state = Some("running");
                inner.retry_after = None;
                inner.retry_attempts = 0;
                inner.next_public_route_check = Some(Instant::now() + Duration::from_secs(60));
                inner.message = Some(
                    if transport == "local" {
                        "Local MCP is available on the loopback listener only."
                    } else {
                        "Remote MCP is online through a verified OAuth gateway."
                    }
                    .to_owned(),
                );
            }
            Err(error) => {
                let mut inner = self.inner.lock().await;
                if inner.attempt == attempt {
                    inner.state = Some("error");
                    inner.message = Some(error.to_string());
                }
                drop(inner);
                established.reclaim().await;
                return Err(error);
            }
        }
        self.status(store, Some(local)).await
    }

    /// Performs one attempt's provider I/O, handing every resource it creates
    /// to `established`.
    ///
    /// Nothing here publishes to [`RemoteMcp::inner`]: the caller only does
    /// that after confirming the attempt still owns the provider, which is what
    /// makes a concurrent `close()` both prompt and leak-free.
    async fn establish(
        &self,
        store: &Store,
        transport: &str,
        origin: &Option<String>,
        gateway_port: Option<u16>,
        host: Option<McpHost>,
        cancelled: &mut watch::Receiver<u64>,
        established: &mut Established,
    ) -> Result<()> {
        if transport == "local" {
            return desired(store, true);
        }
        let host =
            host.ok_or_else(|| RuntimeError::Denied(PUBLIC_GATEWAY_UNAVAILABLE.to_owned()))?;
        let port = if transport == "ngrok" {
            0
        } else {
            gateway_port.unwrap_or(0)
        };
        if transport != "ngrok" && origin.is_none() {
            return Err(RuntimeError::Input(
                "Configure an HTTPS public origin before starting Remote MCP.".to_owned(),
            ));
        }
        let gateway =
            unless_cancelled(cancelled, Gateway::bind(store.profile_dir(), host, port)).await?;
        let local_url = gateway.local_url.clone();
        established.gateway = Some(gateway);
        let public_origin = if transport == "ngrok" {
            let executable = ngrok_path(store).ok_or_else(|| {
                RuntimeError::NotFound("Install ngrok before starting Remote MCP.".to_owned())
            })?;
            let secret = load_token(store).await?;
            let mut command = Command::new(executable);
            command.args([
                "http",
                &local_url,
                "--metadata=lnwjud-remote-mcp",
                "--log=stdout",
                "--log-format=json",
            ]);
            if let Some(origin) = origin {
                command.args(["--url", origin]);
            }
            command
                .env("NGROK_AUTHTOKEN", secret.as_str())
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            #[cfg(windows)]
            command.creation_flags(0x0800_0000);
            let mut process = command.spawn()?;
            let (mut logged, log) = spawn_ngrok_log(&mut process);
            established.ngrok = Some(process);
            established.ngrok_log = Some(log);
            let child = established
                .ngrok
                .as_mut()
                .ok_or(RuntimeError::Unavailable)?;
            let reported = wait_ngrok_origin(child, &local_url, &mut logged, cancelled).await?;
            if origin
                .as_ref()
                .is_some_and(|configured| configured != &reported)
            {
                return Err(RuntimeError::Denied(
                    "ngrok reported a different public origin; Remote MCP stopped.".to_owned(),
                ));
            }
            let gateway = established
                .gateway
                .as_ref()
                .ok_or(RuntimeError::Unavailable)?;
            unless_cancelled(cancelled, gateway.activate(reported.clone())).await?;
            reported
        } else {
            let gateway = established
                .gateway
                .as_ref()
                .ok_or(RuntimeError::Unavailable)?;
            let port = reqwest::Url::parse(&gateway.local_url)
                .ok()
                .and_then(|u| u.port())
                .ok_or(RuntimeError::Unavailable)?;
            write_setting(&*store.connection()?, GATEWAY_PORT, &port.to_string())?;
            let configured = origin.clone().ok_or(RuntimeError::Unavailable)?;
            unless_cancelled(cancelled, gateway.activate(configured.clone())).await?;
            configured
        };
        established.origin = public_origin;
        Ok(())
    }

    pub(crate) fn auto_start_enabled(&self, store: &Store) -> Result<bool> {
        Ok(persisted(store)?.2)
    }

    async fn poll_public_route(&self) {
        let mut inner = self.inner.lock().await;
        if inner.state != Some("running") || inner.gateway.is_none() {
            return;
        }
        let now = Instant::now();
        if let Some(check) = inner.public_route_check.take() {
            if !check.is_finished() {
                inner.public_route_check = Some(check);
                return;
            }
            if matches!(check.await, Ok(Ok(()))) {
                inner.public_route_failures = 0;
                inner.next_public_route_check = Some(now + Duration::from_secs(60));
            } else if inner.public_route_failures == 0 {
                // Keep the existing connections on the first failure so a
                // brief network interruption cannot force a provider restart.
                inner.public_route_failures = 1;
                inner.next_public_route_check = Some(now + Duration::from_secs(10));
            } else {
                inner.close().await;
                inner.state = Some("error");
                inner.message = Some(
                    "The public MCP gateway is unreachable. Reconnecting automatically.".to_owned(),
                );
            }
            return;
        }
        if inner
            .next_public_route_check
            .is_none_or(|deadline| now >= deadline)
        {
            inner.public_route_check = inner.gateway.as_ref().and_then(Gateway::check_public_route);
        }
    }

    /// Publishes an authorized start before its provider I/O begins.
    ///
    /// The caller detaches [`RemoteMcpWork`] so the desktop lock stays free
    /// while ngrok and the gateway come up. A status poll in that window must
    /// not read `stopped`: it reads `starting`, and an explicit start is
    /// refused instead of racing a second attempt.
    pub(crate) async fn reserve_start(&self) {
        let mut inner = self.inner.lock().await;
        if matches!(inner.state, None | Some("stopped" | "error")) {
            inner.state = Some("starting");
            inner.message = Some("Starting Remote MCP…".to_owned());
        }
    }

    // The profile owner invokes this periodically. Reserving the retry before
    // attempting it also backs off failures in the local MCP host startup.
    pub(crate) async fn reserve_reconnect(
        &self,
        store: &Store,
        local: Option<String>,
    ) -> Result<bool> {
        if !self.auto_start_enabled(store)? {
            return Ok(false);
        }
        self.poll_public_route().await;
        let status = self.status(store, local).await?;
        if !matches!(status["state"].as_str(), Some("error" | "stopped")) {
            return Ok(false);
        }
        let mut inner = self.inner.lock().await;
        let now = Instant::now();
        if inner.retry_after.is_some_and(|next| next > now) {
            return Ok(false);
        }
        let seconds = (5u64 << inner.retry_attempts.min(4)).min(60);
        inner.retry_attempts = inner.retry_attempts.saturating_add(1);
        inner.retry_after = Some(now + Duration::from_secs(seconds));
        Ok(true)
    }

    pub(crate) async fn reconnect_failed(&self, message: String) {
        let mut inner = self.inner.lock().await;
        inner.close().await;
        inner.state = Some("error");
        inner.message = Some(format!(
            "Remote MCP reconnect failed: {message}. Automatic retry remains enabled."
        ));
    }

    pub(crate) async fn close(&self) {
        {
            let mut inner = self.inner.lock().await;
            // Take ownership away from an attempt that is still waiting on
            // provider I/O; it reclaims its own gateway and child instead of
            // publishing them after the close.
            inner.attempt = inner.attempt.wrapping_add(1);
            inner.close().await;
            inner.state = Some("stopped");
        }
        self.cancel
            .send_modify(|value| *value = value.wrapping_add(1));
    }

    pub(crate) async fn stop(&self, store: &Store, local_mcp_url: Option<String>) -> Result<Value> {
        desired(store, false)?;
        self.close().await;
        {
            let mut inner = self.inner.lock().await;
            inner.retry_after = None;
            inner.retry_attempts = 0;
            inner.message = Some(
                "Remote MCP stopped. Automatic start is disabled until you start it again."
                    .to_owned(),
            );
        }
        self.status(store, local_mcp_url).await
    }

    pub(crate) async fn reset(
        &self,
        store: &Store,
        local_mcp_url: Option<String>,
    ) -> Result<Value> {
        let mut inner = self.inner.lock().await;
        if let Some(gateway) = &inner.gateway {
            gateway.reset()?;
        } else {
            oauth::OAuthStore::open(store.profile_dir())?.reset()?;
        }
        inner.message = Some(
            "Remote MCP OAuth trust has been reset. Authorize the next connection again."
                .to_owned(),
        );
        drop(inner);
        self.status(store, local_mcp_url).await
    }
}

fn origin_key(transport: &str) -> Option<&'static str> {
    match transport {
        "ngrok" => Some(NGROK_ORIGIN),
        "cloudflare" | "custom" => Some(EXTERNAL_ORIGIN),
        _ => None,
    }
}

fn persisted(store: &Store) -> Result<(String, Option<String>, bool, Option<u16>)> {
    let connection = store.connection()?;
    let transport = setting_from(&connection, TRANSPORT)?
        .filter(|value| matches!(value.as_str(), "ngrok" | "cloudflare" | "custom" | "local"))
        .unwrap_or_else(|| "ngrok".to_owned());
    let origin = if let Some(key) = origin_key(&transport) {
        setting_from(&connection, key)?
            .or(setting_from(&connection, ORIGIN)?)
            .filter(|s| !s.is_empty())
    } else {
        None
    };
    let desired = setting_from(&connection, DESIRED)?
        .as_deref()
        .and_then(parse_flag)
        .or(setting_from(&connection, AUTOSTART)?
            .as_deref()
            .and_then(parse_flag))
        .unwrap_or(false);
    let port = setting_from(&connection, GATEWAY_PORT)?.and_then(|value| value.parse::<u16>().ok());
    Ok((transport, origin, desired, port))
}

fn desired(store: &Store, value: bool) -> Result<()> {
    let connection = store.connection()?;
    write_setting(&connection, DESIRED, if value { "true" } else { "false" })?;
    Ok(())
}

fn persist_ready_gateway(store: &Store, transport: &str, public_origin: &str) -> Result<()> {
    let mut connection = store.connection()?;
    let transaction = connection.transaction()?;
    if transport == "ngrok" {
        // Save the verified development domain even when the user did not
        // enter one. Every restart must request the same public MCP URL.
        write_setting(&transaction, NGROK_ORIGIN, public_origin)?;
        write_setting(&transaction, ORIGIN, public_origin)?;
    }
    write_setting(&transaction, DESIRED, "true")?;
    transaction.commit()?;
    Ok(())
}

async fn load_token(store: &Store) -> Result<Zeroizing<String>> {
    let path = token_path(store);
    let metadata = std::fs::symlink_metadata(&path)
        .map_err(|_| RuntimeError::Input("Save your ngrok authtoken first.".to_owned()))?;
    if !crate::profiles::is_regular(&metadata) || metadata.len() > 128 * 1024 {
        return Err(RuntimeError::Unavailable);
    }
    let envelope = std::fs::read_to_string(path)?;
    #[cfg(windows)]
    let secret = crate::windows_secrets::unseal(
        crate::windows_secrets::Purpose::RemoteMcpAuthtoken,
        &envelope,
    )?;
    #[cfg(unix)]
    let secret = Vault::RemoteMcp.load(envelope.trim()).await?;
    if secret.len() < 16 || secret.chars().any(char::is_whitespace) {
        return Err(RuntimeError::Input(
            "Save a valid ngrok authtoken.".to_owned(),
        ));
    }
    Ok(secret)
}

/// Drains ngrok's JSON log stream and publishes the first public origin it
/// reports.
///
/// The reader keeps draining after the first origin: closing the pipe early can
/// make ngrok fail to log and, on Unix, die from `SIGPIPE`.
fn spawn_ngrok_log(child: &mut Child) -> (watch::Receiver<Option<String>>, JoinHandle<()>) {
    let (sender, receiver) = watch::channel(None);
    let Some(stdout) = child.stdout.take() else {
        return (receiver, tokio::spawn(async {}));
    };
    let task = tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        let mut found = false;
        while let Ok(Some(line)) = lines.next_line().await {
            if found {
                continue;
            }
            if let Some(origin) = started_tunnel_origin(&line) {
                found = true;
                sender.send_replace(Some(origin));
            }
        }
    });
    (receiver, task)
}

/// Extracts the public origin from one ngrok JSON log line.
///
/// `url` must already be an HTTPS origin; a reserved or scheme-less value is
/// ignored so the caller keeps waiting for a usable one.
fn started_tunnel_origin(line: &str) -> Option<String> {
    let value: Value = serde_json::from_str(line).ok()?;
    if value["msg"].as_str() != Some("started tunnel") {
        return None;
    }
    value["url"]
        .as_str()
        .filter(|url| url.starts_with("https://"))
        .and_then(|url| normalize_origin(url).ok().flatten())
}

/// Fallback discovery through ngrok's local dashboard API.
///
/// Any failure is `None`; the caller keeps waiting rather than treating a
/// closed or unavailable dashboard as a start failure.
async fn ngrok_dashboard_origin(client: &reqwest::Client, target: &str) -> Option<String> {
    let mut response = client
        .get("http://127.0.0.1:4040/api/tunnels")
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut body = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        if body.len().saturating_add(chunk.len()) > 256 * 1024 {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    let value = serde_json::from_slice::<Value>(&body).ok()?;
    for tunnel in value["tunnels"].as_array()? {
        let exact = tunnel["forwards_to"].as_str() == Some(target)
            || tunnel["config"]["addr"].as_str() == Some(target);
        if !exact {
            continue;
        }
        if let Some(origin) = tunnel["public_url"]
            .as_str()
            .filter(|url| url.starts_with("https://"))
            && let Ok(Some(origin)) = normalize_origin(origin)
        {
            return Some(origin);
        }
    }
    None
}

async fn wait_ngrok_origin(
    child: &mut Child,
    target: &str,
    logged: &mut watch::Receiver<Option<String>>,
    cancelled: &mut watch::Receiver<u64>,
) -> Result<String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(1500))
        .build()?;
    let deadline = Instant::now() + Duration::from_secs(15);
    // A dropped log sender makes `changed()` resolve immediately, so stop
    // selecting on it instead of spinning until the deadline.
    let mut log_open = true;
    loop {
        if let Some(origin) = logged.borrow_and_update().clone() {
            return Ok(origin);
        }
        if child.try_wait()?.is_some() {
            return Err(RuntimeError::Conflict(
                "ngrok stopped before its HTTPS endpoint was ready.".to_owned(),
            ));
        }
        if Instant::now() >= deadline {
            return Err(RuntimeError::Conflict(
                "ngrok did not report an HTTPS endpoint for the owned OAuth gateway.".to_owned(),
            ));
        }
        tokio::select! {
            changed = logged.changed(), if log_open => {
                if changed.is_err() {
                    log_open = false;
                }
            }
            _ = cancelled.changed() => return Err(cancelled_start()),
            _ = tokio::time::sleep(Duration::from_millis(250)) => {
                if let Some(origin) = ngrok_dashboard_origin(&client, target).await {
                    return Ok(origin);
                }
            }
        }
    }
}

fn token_path(store: &Store) -> PathBuf {
    store.profile_dir().join("remote-mcp").join(TOKEN_FILE)
}

#[cfg(windows)]
async fn seal(value: &str) -> Result<String> {
    crate::windows_secrets::seal(crate::windows_secrets::Purpose::RemoteMcpAuthtoken, value)
}

#[cfg(unix)]
async fn seal(value: &str) -> Result<String> {
    Vault::RemoteMcp
        .save(Zeroizing::new(value.to_owned()))
        .await
}

struct NgrokInstaller {
    executable: PathBuf,
    arguments: &'static [&'static str],
    method: &'static str,
    name: &'static str,
}

#[cfg(windows)]
fn ngrok_installer() -> Option<NgrokInstaller> {
    Some(NgrokInstaller {
        executable: find_executable("winget.exe")?,
        arguments: &[
            "install",
            "ngrok",
            "-s",
            "msstore",
            "--accept-package-agreements",
            "--accept-source-agreements",
            "--silent",
        ],
        method: "windows_store",
        name: "Microsoft Store via WinGet",
    })
}

#[cfg(target_os = "macos")]
fn ngrok_installer() -> Option<NgrokInstaller> {
    Some(NgrokInstaller {
        executable: find_executable("brew")?,
        arguments: &["install", "ngrok"],
        method: "homebrew",
        name: "Homebrew",
    })
}

#[cfg(not(any(windows, target_os = "macos")))]
fn ngrok_installer() -> Option<NgrokInstaller> {
    None
}

fn find_executable(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut roots: Vec<_> = std::env::split_paths(&path)
        .filter(|root| root.is_absolute())
        .collect();
    #[cfg(windows)]
    if let Some(local) = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        roots.push(local.join("Microsoft/WindowsApps"));
    }
    #[cfg(target_os = "macos")]
    roots.extend([
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ]);
    #[cfg(all(unix, not(target_os = "macos")))]
    roots.extend([
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/snap/bin"),
    ]);
    roots
        .into_iter()
        .map(|root| root.join(name))
        .find(|path| available_executable(path))
}

fn available_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    metadata.is_file()
}

fn ngrok_path(store: &Store) -> Option<PathBuf> {
    let managed = store
        .profile_dir()
        .join("runtime-tools")
        .join("ngrok")
        .join(if cfg!(windows) { "ngrok.exe" } else { "ngrok" });
    if is_executable(&managed) && available_executable(&managed) {
        return Some(managed);
    }
    find_executable(if cfg!(windows) { "ngrok.exe" } else { "ngrok" })
}

fn is_executable(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
        .unwrap_or(false)
}

fn normalize_origin(value: &str) -> Result<Option<String>> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let candidate = if value.contains("://") {
        value.to_owned()
    } else {
        format!("https://{value}")
    };
    let url = reqwest::Url::parse(&candidate)
        .map_err(|_| RuntimeError::Input("Enter a valid HTTPS public domain or hostname without a path, query, fragment, credentials, or port.".to_owned()))?;
    if url.scheme() != "https"
        || url.username() != ""
        || url.password().is_some()
        || url.port().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(RuntimeError::Input(
            "Enter a valid HTTPS public domain or hostname without a path, query, fragment, credentials, or port."
                .to_owned(),
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| RuntimeError::Input("The public origin is invalid".to_owned()))?;
    if host.trim_end_matches('.').eq_ignore_ascii_case("localhost")
        || host
            .trim_end_matches('.')
            .to_ascii_lowercase()
            .ends_with(".localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok()
        || !host.contains('.')
    {
        return Err(RuntimeError::Input(
            "The public origin must use a public hostname, not localhost or loopback.".to_owned(),
        ));
    }
    Ok(Some(format!("https://{host}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_public_origin_comes_from_the_started_tunnel_log_line() {
        // A real ngrok stdout line carries the assigned origin in `url`.
        assert_eq!(
            started_tunnel_origin(
                r#"{"t":"2024-01-01T00:00:00Z","lvl":"info","msg":"started tunnel","obj":"tunnels","name":"command_line","addr":"http://localhost:39145","url":"https://a1b2-c3d4.ngrok-free.app"}"#
            )
            .as_deref(),
            Some("https://a1b2-c3d4.ngrok-free.app")
        );
        // Every other log record on the same stream must not be mistaken for
        // the origin, even when it carries a `url` field.
        assert_eq!(
            started_tunnel_origin(
                r#"{"lvl":"info","msg":"client session established","url":"https://a1b2-c3d4.ngrok-free.app"}"#
            ),
            None
        );
        // A malformed or non-JSON line is ignored rather than fatal.
        assert_eq!(started_tunnel_origin("t=2024-01-01 lvl=info msg=..."), None);
        // The listener never forwards a plain-HTTP or port-qualified origin.
        assert_eq!(
            started_tunnel_origin(r#"{"msg":"started tunnel","url":"http://a1b2.ngrok-free.app"}"#),
            None
        );
        assert_eq!(
            started_tunnel_origin(
                r#"{"msg":"started tunnel","url":"https://a1b2.ngrok-free.app:8443"}"#
            ),
            None
        );
        assert_eq!(
            started_tunnel_origin(r#"{"msg":"started tunnel","url":"https://localhost:4040"}"#),
            None
        );
    }

    #[tokio::test]
    async fn public_transport_cannot_expose_local_mcp_without_oauth() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let remote = RemoteMcp::default();
        let local = Some("http://127.0.0.1:12345/mcp".to_owned());
        for transport in ["ngrok", "cloudflare", "custom"] {
            remote
                .set_transport(&store, local.clone(), transport)
                .await?;
            remote
                .set_origin(&store, local.clone(), "https://example.invalid")
                .await?;
            assert!(matches!(
                remote.start(&store, local.clone(), None).await,
                Err(RuntimeError::Denied(_))
            ));
            let status = remote.status(&store, local.clone()).await?;
            assert_eq!(status["oauthProtected"], false);
            assert!(status["publicMcpUrl"].is_null());
            assert_eq!(
                remote.reset(&store, local.clone()).await?["oauthConnected"],
                false
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn switching_transports_preserves_each_public_origin_and_explicit_clear() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let remote = RemoteMcp::default();
        // Upgrade from a native build with just one shared origin.
        write_setting(
            &*store.connection()?,
            ORIGIN,
            "https://ngrok.example.invalid",
        )?;
        assert_eq!(
            remote.set_transport(&store, None, "custom").await?["configuredPublicOrigin"],
            Value::Null
        );
        remote
            .set_origin(&store, None, "https://proxy.example.invalid")
            .await?;
        assert_eq!(
            remote.set_transport(&store, None, "ngrok").await?["configuredPublicOrigin"],
            "https://ngrok.example.invalid"
        );
        remote.set_origin(&store, None, "").await?;
        assert_eq!(
            remote.set_transport(&store, None, "cloudflare").await?["configuredPublicOrigin"],
            "https://proxy.example.invalid"
        );
        assert_eq!(
            remote.set_transport(&store, None, "local").await?["configuredPublicOrigin"],
            Value::Null
        );
        assert_eq!(
            remote.set_transport(&store, None, "ngrok").await?["configuredPublicOrigin"],
            Value::Null
        );
        assert_eq!(
            remote.set_transport(&store, None, "custom").await?["configuredPublicOrigin"],
            "https://proxy.example.invalid"
        );
        Ok(())
    }

    #[tokio::test]
    async fn verified_ngrok_origin_remains_selected_after_reopening_the_profile() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let learned = "https://account.ngrok.example";
        {
            let store = Store::open(profile.path())?;
            let remote = RemoteMcp::default();
            remote.set_transport(&store, None, "ngrok").await?;
            assert!(remote.status(&store, None).await?["configuredPublicOrigin"].is_null());
            persist_ready_gateway(&store, "ngrok", learned)?;
        }
        let store = Store::open(profile.path())?;
        let remote = RemoteMcp::default();
        let status = remote.status(&store, None).await?;
        assert_eq!(status["configuredPublicOrigin"], learned);
        assert_eq!(status["autoStartEnabled"], true);
        assert!(remote.reserve_reconnect(&store, None).await?);
        remote.set_origin(&store, None, "").await?;
        assert!(remote.status(&store, None).await?["configuredPublicOrigin"].is_null());
        Ok(())
    }

    #[tokio::test]
    async fn public_route_outage_retries_without_disrupting_a_single_failed_probe() -> Result<()> {
        use axum::{Router, extract::Request, http::StatusCode, response::IntoResponse};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let store = Arc::new(Store::open(profile.path())?);
        let workspace = store.register_workspace(project.path())?;
        let host = McpHost::new(
            crate::files::WorkspaceFiles::open(workspace)?,
            store.clone(),
            "route-outage",
        );
        let gateway = Gateway::bind(profile.path(), host, 0).await?;
        let local = gateway.local_url.clone();
        let front = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let origin = format!("http://{}", front.local_addr()?);
        let forwarding = Arc::new(AtomicBool::new(true));
        let active = forwarding.clone();
        let client = reqwest::Client::builder().no_proxy().build()?;
        let route = Router::new().fallback(move |request: Request| {
            let (client, local, active) = (client.clone(), local.clone(), active.clone());
            async move {
                if !active.load(Ordering::Acquire) {
                    return StatusCode::BAD_GATEWAY.into_response();
                }
                let reply = client
                    .request(
                        request.method().clone(),
                        format!("{local}{}", request.uri().path()),
                    )
                    .send()
                    .await;
                let Ok(upstream) = reply else {
                    return StatusCode::BAD_GATEWAY.into_response();
                };
                let mut response = upstream.status().into_response();
                for name in ["x-lnwj-gateway-proof", "www-authenticate"] {
                    if let Some(value) = upstream.headers().get(name) {
                        response.headers_mut().insert(name, value.clone());
                    }
                }
                response
            }
        });
        let relay = tokio::spawn(async move {
            let _ = axum::serve(front, route).await;
        });
        let result: Result<()> = async {
            gateway.activate(origin.clone()).await?;
            let remote = RemoteMcp::default();
            {
                let mut inner = remote.inner.lock().await;
                inner.state = Some("running");
                inner.gateway = Some(gateway);
            }
            desired(&store, true)?;
            forwarding.store(false, Ordering::Release);
            let endpoint = Some("http://127.0.0.1:12345/mcp".to_owned());
            for should_reconnect in [false, true] {
                remote.inner.lock().await.next_public_route_check = Some(Instant::now());
                assert!(!remote.reserve_reconnect(&store, endpoint.clone()).await?);
                tokio::time::timeout(Duration::from_secs(4), async {
                    loop {
                        if remote
                            .inner
                            .lock()
                            .await
                            .public_route_check
                            .as_ref()
                            .is_some_and(tokio::task::JoinHandle::is_finished)
                        {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .map_err(|_| RuntimeError::Unavailable)?;
                assert_eq!(
                    remote.reserve_reconnect(&store, endpoint.clone()).await?,
                    should_reconnect
                );
                let state = remote.status(&store, endpoint.clone()).await?;
                if should_reconnect {
                    assert_eq!(state["state"], "error");
                    assert!(state["publicMcpUrl"].is_null());
                } else {
                    assert_eq!(state["state"], "running");
                    assert_eq!(state["publicMcpUrl"], format!("{origin}/mcp"));
                }
            }
            Ok(())
        }
        .await;
        relay.abort();
        let _ = relay.await;
        result
    }

    #[tokio::test]
    async fn reconnect_reservation_backs_off_and_respects_explicit_stop() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let remote = RemoteMcp::default();
        desired(&store, true)?;
        assert!(remote.reserve_reconnect(&store, None).await?);
        remote.reconnect_failed("fixture".to_owned()).await;
        assert!(!remote.reserve_reconnect(&store, None).await?);
        remote.inner.lock().await.retry_after = Some(Instant::now());
        assert!(remote.reserve_reconnect(&store, None).await?);
        assert_eq!(remote.inner.lock().await.retry_attempts, 2);
        remote.stop(&store, None).await?;
        assert!(!remote.reserve_reconnect(&store, None).await?);
        assert_eq!(remote.inner.lock().await.retry_attempts, 0);
        Ok(())
    }

    #[tokio::test]
    async fn local_mode_stop_overrides_legacy_autostart() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        {
            let connection = store.connection()?;
            write_setting(&connection, AUTOSTART, "true")?;
        }
        let remote = RemoteMcp::default();
        let local = Some("http://127.0.0.1:12345/mcp".to_owned());
        remote.set_transport(&store, local.clone(), "local").await?;
        assert_eq!(
            remote.start(&store, local.clone(), None).await?["state"],
            "running"
        );
        assert_eq!(
            remote.stop(&store, local.clone()).await?["autoStartEnabled"],
            false
        );
        assert_eq!(
            RemoteMcp::default().status(&store, local).await?["autoStartEnabled"],
            false
        );
        Ok(())
    }
}
