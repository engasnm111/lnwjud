//! Authenticated per-profile single-instance coordination for Desktop launches.

use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use axum::{Router, extract::State, http::StatusCode, middleware, routing::post};
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::{
    net::TcpListener,
    sync::mpsc,
    task::JoinHandle,
    time::{Instant, sleep},
};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    Result, RuntimeError,
    mcp_http::{authorize, token_digest},
    profiles::is_regular,
};

use super::{seal_token, unseal_token};

const INSTANCE_LOCK: &str = "desktop-instance.lock";
const INSTANCE_MARKER: &str = "desktop-instance-v1.json";
const MARKER_LIMIT: u64 = 4096;
const ACTIVATION_DEADLINE: Duration = Duration::from_secs(5);

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InstanceMarker {
    port: u16,
    pid: u32,
    credential: String,
}

#[derive(Clone)]
struct ActivateState {
    pending: Arc<AtomicBool>,
    notify: mpsc::Sender<()>,
    shutting_down: Arc<AtomicBool>,
}

pub enum DesktopInstanceOutcome {
    Primary(DesktopInstanceGuard),
    ActivatedExisting,
}

pub struct DesktopInstanceGuard {
    marker: PathBuf,
    task: JoinHandle<()>,
    pending_activation: Arc<AtomicBool>,
    activations: Option<mpsc::Receiver<()>>,
    shutting_down: Arc<AtomicBool>,
    _lock: File,
}

impl DesktopInstanceGuard {
    pub fn take_pending_activation(&self) -> bool {
        self.pending_activation.swap(false, Ordering::AcqRel)
    }

    pub fn take_receiver(&mut self) -> Option<mpsc::Receiver<()>> {
        self.activations.take()
    }

    /// Announce that this window is closing while keeping the instance lock.
    ///
    /// The lock is what makes a relaunch wait; the marker is what makes it
    /// decide a running window is still worth activating. Dropping the marker
    /// first means a relaunch that races the shutdown no longer posts
    /// `/activate` at a window that is already exiting — it retries until the
    /// lock is released and then promotes itself to primary.
    pub fn begin_shutdown(&self) {
        self.shutting_down.store(true, Ordering::Release);
        let _ = fs::remove_file(&self.marker);
    }
}

impl Drop for DesktopInstanceGuard {
    fn drop(&mut self) {
        self.task.abort();
        let _ = fs::remove_file(&self.marker);
    }
}

pub async fn acquire_or_activate_desktop(lock_dir: &Path) -> Result<DesktopInstanceOutcome> {
    fs::create_dir_all(lock_dir)?;
    let lock_dir = dunce::canonicalize(lock_dir)?;
    let lock_path = lock_dir.join(INSTANCE_LOCK);
    let marker_path = lock_dir.join(INSTANCE_MARKER);
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(lock_path)?;

    let deadline = Instant::now() + ACTIVATION_DEADLINE;
    loop {
        match lock.try_lock() {
            Ok(()) => {
                let guard = start_primary(lock, &lock_dir, marker_path).await?;
                return Ok(DesktopInstanceOutcome::Primary(guard));
            }
            Err(fs::TryLockError::WouldBlock) => {
                if try_activate_existing(&marker_path).await {
                    return Ok(DesktopInstanceOutcome::ActivatedExisting);
                }
            }
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        if Instant::now() >= deadline {
            return Err(RuntimeError::Conflict(
                "Another lnwjud Desktop window is already running for this profile and did not respond"
                    .to_owned(),
            ));
        }
        sleep(Duration::from_millis(100)).await;
    }
}

async fn start_primary(
    lock: File,
    lock_dir: &Path,
    marker_path: PathBuf,
) -> Result<DesktopInstanceGuard> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = listener.local_addr()?.port();
    let token = Zeroizing::new(format!(
        "{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    ));
    let credential = seal_token(&token)?;
    let digest = token_digest(&token)?;
    let marker = InstanceMarker {
        port,
        pid: std::process::id(),
        credential,
    };
    let mut staged = NamedTempFile::new_in(lock_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        staged
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    serde_json::to_writer(staged.as_file_mut(), &marker).map_err(|_| RuntimeError::Unavailable)?;
    staged.as_file_mut().write_all(b"\n")?;
    staged.as_file().sync_all()?;
    staged.persist(&marker_path).map_err(|error| error.error)?;

    let pending_activation = Arc::new(AtomicBool::new(false));
    let shutting_down = Arc::new(AtomicBool::new(false));
    let (notify, activations) = mpsc::channel(8);
    let state = ActivateState {
        pending: Arc::clone(&pending_activation),
        notify,
        shutting_down: Arc::clone(&shutting_down),
    };
    let app = Router::new()
        .route("/activate", post(handle_activate))
        .layer(middleware::from_fn_with_state(digest, authorize))
        .with_state(state);
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    Ok(DesktopInstanceGuard {
        marker: marker_path,
        task,
        pending_activation,
        activations: Some(activations),
        shutting_down,
        _lock: lock,
    })
}

async fn handle_activate(State(state): State<ActivateState>) -> StatusCode {
    // A window that already started closing must not be asked to show itself:
    // the caller treats `SERVICE_UNAVAILABLE` as "retry" and ends up promoting
    // to primary once the lock is released, instead of exiting as if it had
    // handed the launch to a live window.
    if state.shutting_down.load(Ordering::Acquire) {
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    state.pending.store(true, Ordering::Release);
    let _ = state.notify.try_send(());
    StatusCode::NO_CONTENT
}

async fn try_activate_existing(marker_path: &Path) -> bool {
    let Ok(marker) = read_instance_marker(marker_path) else {
        return false;
    };
    let Ok(token) = unseal_token(&marker.credential) else {
        return false;
    };
    if token_digest(&token).is_err() {
        return false;
    }
    #[cfg(windows)]
    if marker.pid > 0 {
        // Grant the running primary Desktop permission to bring its window to foreground.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(marker.pid);
        }
    }
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_millis(500))
        .timeout(Duration::from_millis(1500))
        .build()
    else {
        return false;
    };
    let Ok(response) = client
        .post(format!("http://127.0.0.1:{}/activate", marker.port))
        .bearer_auth(token.as_str())
        .send()
        .await
    else {
        return false;
    };
    response.status() == StatusCode::NO_CONTENT
}

fn read_instance_marker(path: &Path) -> Result<InstanceMarker> {
    let metadata = fs::symlink_metadata(path)?;
    if !is_regular(&metadata) || metadata.len() > MARKER_LIMIT {
        return Err(RuntimeError::Unavailable);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // Only the current user's desktop launches may read this activation marker.
        if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0 {
            return Err(RuntimeError::Unavailable);
        }
    }
    let mut bytes = Zeroizing::new(Vec::new());
    File::open(path)?
        .take(MARKER_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MARKER_LIMIT {
        return Err(RuntimeError::Unavailable);
    }
    serde_json::from_slice(&bytes).map_err(|_| RuntimeError::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn secondary_launch_activates_primary_and_exits_without_conflict() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let DesktopInstanceOutcome::Primary(mut primary) =
            acquire_or_activate_desktop(dir.path()).await?
        else {
            panic!("first instance must become primary");
        };
        assert!(!primary.take_pending_activation());
        let mut rx = primary.take_receiver().expect("receiver available once");
        assert!(primary.take_receiver().is_none());

        let secondary = acquire_or_activate_desktop(dir.path()).await?;
        assert!(matches!(
            secondary,
            DesktopInstanceOutcome::ActivatedExisting
        ));
        assert!(primary.take_pending_activation());
        assert!(!primary.take_pending_activation());
        tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("activation signal received")
            .expect("channel still open");

        drop(primary);
        assert!(!dir.path().join(INSTANCE_MARKER).exists());
        Ok(())
    }

    #[tokio::test]
    async fn activation_endpoint_rejects_unauthenticated_and_origin_requests() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let DesktopInstanceOutcome::Primary(primary) =
            acquire_or_activate_desktop(dir.path()).await?
        else {
            panic!("first instance must become primary");
        };
        let marker = read_instance_marker(&dir.path().join(INSTANCE_MARKER))?;
        let token = unseal_token(&marker.credential)?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .build()?;
        let url = format!("http://127.0.0.1:{}/activate", marker.port);

        let missing = client.post(&url).send().await?;
        assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);

        let cross_origin = client
            .post(&url)
            .header("Origin", "https://example.invalid")
            .bearer_auth(token.as_str())
            .send()
            .await?;
        assert_eq!(cross_origin.status(), StatusCode::FORBIDDEN);
        assert!(!primary.take_pending_activation());
        Ok(())
    }

    #[tokio::test]
    async fn distinct_profile_lock_dirs_acquire_independent_primaries() -> Result<()> {
        let first = tempfile::tempdir()?;
        let second = tempfile::tempdir()?;
        let one = acquire_or_activate_desktop(first.path()).await?;
        let two = acquire_or_activate_desktop(second.path()).await?;
        assert!(matches!(one, DesktopInstanceOutcome::Primary(_)));
        assert!(matches!(two, DesktopInstanceOutcome::Primary(_)));
        Ok(())
    }

    #[tokio::test]
    async fn secondary_promotes_to_primary_when_previous_owner_exits() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let DesktopInstanceOutcome::Primary(primary) =
            acquire_or_activate_desktop(dir.path()).await?
        else {
            panic!("first instance must become primary");
        };
        // Remove the marker to force retry, then drop primary so secondary acquires lock.
        fs::remove_file(dir.path().join(INSTANCE_MARKER))?;
        let handle = tokio::spawn({
            let path = dir.path().to_path_buf();
            async move { acquire_or_activate_desktop(&path).await }
        });
        sleep(Duration::from_millis(250)).await;
        drop(primary);
        let outcome = handle.await.map_err(|_| RuntimeError::Unavailable)??;
        assert!(matches!(outcome, DesktopInstanceOutcome::Primary(_)));
        Ok(())
    }

    /// A window that is already closing must not answer `/activate` with
    /// success: the restart that follows an in-app update races the previous
    /// process's shutdown, and a false `ActivatedExisting` made the new window
    /// exit while the old one was tearing down — leaving nothing running.
    #[tokio::test]
    async fn a_launch_during_shutdown_promotes_to_primary_instead_of_exiting() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let DesktopInstanceOutcome::Primary(primary) =
            acquire_or_activate_desktop(dir.path()).await?
        else {
            panic!("first instance must become primary");
        };
        let marker = read_instance_marker(&dir.path().join(INSTANCE_MARKER))?;
        let token = unseal_token(&marker.credential)?;
        let url = format!("http://127.0.0.1:{}/activate", marker.port);

        primary.begin_shutdown();
        assert!(!dir.path().join(INSTANCE_MARKER).exists());

        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .build()?;
        let closing = client.post(&url).bearer_auth(token.as_str()).send().await?;
        assert_eq!(closing.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(!primary.take_pending_activation());

        // The lock is still held, so the relaunch retries instead of returning
        // `ActivatedExisting`, and becomes primary as soon as the old window drops.
        let handle = tokio::spawn({
            let path = dir.path().to_path_buf();
            async move { acquire_or_activate_desktop(&path).await }
        });
        sleep(Duration::from_millis(250)).await;
        drop(primary);
        let outcome = handle.await.map_err(|_| RuntimeError::Unavailable)??;
        assert!(matches!(outcome, DesktopInstanceOutcome::Primary(_)));
        Ok(())
    }
}
