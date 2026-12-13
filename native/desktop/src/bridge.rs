use std::{
    io::{self, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use lnwjud_runtime::{
    RuntimeError,
    host::{MAX_DESKTOP_REPLY_BYTES, MAX_REQUEST_BYTES, serve_desktop, validate_desktop_request},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tauri::async_runtime::{self, JoinHandle};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    sync::{mpsc, oneshot},
};
use zeroize::{Zeroize, Zeroizing};

use crate::cli::Profile;

const COMMAND_QUEUE_CAPACITY: usize = 16;
const PIPE_CAPACITY: usize = 64 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize, thiserror::Error)]
#[serde(deny_unknown_fields)]
#[error("{message}")]
pub struct IpcError {
    code: String,
    message: String,
}

impl IpcError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    pub(crate) fn is_conflict(&self) -> bool {
        self.code == "CONFLICT"
    }

    fn disconnected() -> Self {
        Self::new("UNAVAILABLE", "The desktop runtime connection closed")
    }
}

impl From<RuntimeError> for IpcError {
    fn from(error: RuntimeError) -> Self {
        Self::new(error.code(), error.to_string())
    }
}

pub type IpcResult<T> = Result<T, IpcError>;

struct Pending {
    id: u64,
    frame: Zeroizing<Vec<u8>>,
    kind: RequestKind,
    reply: oneshot::Sender<IpcResult<Value>>,
}

#[derive(Clone, Copy)]
enum RequestKind {
    Snapshot,
    SaveSettings,
    ChangeLocale(bool),
    StartMcp,
    Other,
}

impl RequestKind {
    fn from_request(request: &Map<String, Value>) -> Self {
        match request.get("command").and_then(Value::as_str) {
            Some("snapshot") => Self::Snapshot,
            Some("setUserSettings") => Self::SaveSettings,
            Some("setLocale") => {
                Self::ChangeLocale(request.get("locale").and_then(Value::as_str) == Some("en"))
            }
            Some("startMcp") => Self::StartMcp,
            _ => Self::Other,
        }
    }
}

#[derive(Default)]
struct Preferences {
    close_to_tray: AtomicBool,
    english: AtomicBool,
}

impl Preferences {
    fn apply_reply(&self, kind: RequestKind, reply: &Value) {
        let settings = match kind {
            RequestKind::Snapshot => {
                self.english
                    .store(reply["locale"] == "en", Ordering::Release);
                reply.get("userSettings")
            }
            RequestKind::SaveSettings => reply.get("settings"),
            RequestKind::ChangeLocale(english) => {
                self.english.store(english, Ordering::Release);
                None
            }
            _ => None,
        };
        if let Some(behavior) = settings.and_then(|settings| settings.get("closeBehavior")) {
            self.close_to_tray
                .store(behavior == "tray", Ordering::Release);
        }
    }
}

struct Worker {
    stop: oneshot::Sender<()>,
    task: JoinHandle<IpcResult<()>>,
    core_stopped: oneshot::Receiver<()>,
}

struct ActiveBridge {
    commands: mpsc::Sender<Pending>,
    worker: Worker,
}

/// Owns one profile session for the window lifetime. Keeping the request and
/// response in the worker preserves framing when a JavaScript caller leaves.
pub struct RuntimeSession {
    profile: Profile,
    next_id: AtomicU64,
    active: Arc<Mutex<Option<ActiveBridge>>>,
    reconfigure: Arc<tokio::sync::Mutex<()>>,
    shutting_down: AtomicBool,
    shutdown_started: AtomicBool,
    preferences: Arc<Preferences>,
}

impl RuntimeSession {
    pub fn start(profile: Profile) -> Self {
        let preferences = Arc::new(Preferences::default());
        let active = spawn_worker(profile.clone(), preferences.clone());
        Self {
            profile,
            next_id: AtomicU64::new(1),
            active: Arc::new(Mutex::new(Some(active))),
            reconfigure: Arc::new(tokio::sync::Mutex::new(())),
            shutting_down: AtomicBool::new(false),
            shutdown_started: AtomicBool::new(false),
            preferences,
        }
    }

    fn try_send_pending(&self, pending: Pending) -> IpcResult<std::result::Result<(), Pending>> {
        let commands = {
            let guard = self
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.as_ref().map(|bridge| bridge.commands.clone())
        };
        let Some(commands) = commands else {
            return Err(if self.reconfigure.try_lock().is_err() {
                IpcError::new("CONFLICT", "The desktop profile is reloading")
            } else {
                IpcError::disconnected()
            });
        };
        match commands.try_send(pending) {
            Ok(()) => Ok(Ok(())),
            Err(mpsc::error::TrySendError::Full(_)) => Err(IpcError::new(
                "RESOURCE_LIMIT",
                "The desktop runtime is busy",
            )),
            Err(mpsc::error::TrySendError::Closed(pending)) => Ok(Err(pending)),
        }
    }

    /// Respawn the worker after its profile session ended, waiting for the old
    /// one to release the profile first.
    ///
    /// Aborting the previous task used to leave its `ProfileHost` open until the
    /// runtime got around to dropping it, so the replacement worker could fail
    /// with `ProfileLocked` while the window looked otherwise healthy.
    async fn respawn_if_closed(&self) {
        let previous = {
            let mut guard = self
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let needs_respawn = guard
                .as_ref()
                .is_none_or(|bridge| bridge.commands.is_closed());
            if !needs_respawn || self.shutting_down.load(Ordering::Acquire) {
                return;
            }
            guard.take()
        };
        if let Some(bridge) = previous {
            let _ = stop_worker(bridge).await;
        }
        let mut guard = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.shutting_down.load(Ordering::Acquire) {
            return;
        }
        if guard.is_none() {
            *guard = Some(spawn_worker(self.profile.clone(), self.preferences.clone()));
        }
    }

    pub async fn request(&self, request: Map<String, Value>) -> IpcResult<Value> {
        let id = self
            .next_id
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| IpcError::new("RESOURCE_LIMIT", "Desktop request IDs exhausted"))?;
        let kind = RequestKind::from_request(&request);
        let frame = encode_request(id, request)?;
        let (reply, response) = oneshot::channel();
        let pending = Pending {
            id,
            frame,
            kind,
            reply,
        };
        let pending = match self.try_send_pending(pending)? {
            Ok(()) => return response.await.map_err(|_| IpcError::disconnected())?,
            Err(pending) => pending,
        };
        if !self.shutting_down.load(Ordering::Acquire) {
            let _reconfigure = self
                .reconfigure
                .try_lock()
                .map_err(|_| IpcError::new("CONFLICT", "The desktop profile is reloading"))?;
            if !self.shutting_down.load(Ordering::Acquire) {
                self.respawn_if_closed().await;
                if self.try_send_pending(pending)?.is_ok() {
                    return response.await.map_err(|_| IpcError::disconnected())?;
                }
            }
        }
        Err(IpcError::disconnected())
    }

    pub async fn rebind_after_profile_change<T, F>(&self, commit: F) -> IpcResult<T>
    where
        T: Send + 'static,
        F: FnOnce() -> lnwjud_runtime::Result<T> + Send + 'static,
    {
        let _reconfigure = self.reconfigure.lock().await;
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(IpcError::disconnected());
        }
        let previous = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(bridge) = previous {
            let _ = stop_worker(bridge).await;
        }
        let outcome = async_runtime::spawn_blocking(commit)
            .await
            .map_err(|_| IpcError::new("INTERNAL_ERROR", "Could not switch the active profile"))?
            .map_err(IpcError::from);
        let mut next = Some(spawn_worker(self.profile.clone(), self.preferences.clone()));
        // The slot is empty for the whole commit, so a shutdown that started in
        // that window found nothing to stop. Re-check under the lock and stop the
        // replacement here rather than leaving a worker running after `app.exit`.
        let installed = {
            let mut guard = self
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.shutting_down.load(Ordering::Acquire) {
                false
            } else {
                *guard = next.take();
                true
            }
        };
        if !installed && let Some(next) = next {
            let _ = stop_worker(next).await;
        }
        outcome
    }

    pub fn close_to_tray(&self) -> bool {
        self.preferences.close_to_tray.load(Ordering::Acquire)
    }

    pub fn english(&self) -> bool {
        self.preferences.english.load(Ordering::Acquire)
    }

    pub fn begin_shutdown(&self) -> Option<JoinHandle<IpcResult<()>>> {
        self.shutting_down.store(true, Ordering::Release);
        // Only the first quit request owns the shutdown task; a second one would
        // otherwise race the first for a worker slot that is already empty and
        // report a spurious disconnect.
        if self.shutdown_started.swap(true, Ordering::AcqRel) {
            return None;
        }
        let active = Arc::clone(&self.active);
        let reconfigure = Arc::clone(&self.reconfigure);
        Some(async_runtime::spawn(async move {
            // A profile switch empties the worker slot while it copies and
            // commits the staged generation, so taking a snapshot of the slot
            // here could miss the worker that the switch installs right after.
            // Waiting for the reconfigure lock makes the shutdown see the final
            // state of the switch instead of a transient one.
            let _reconfigure = reconfigure.lock().await;
            let bridge = active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            match bridge {
                Some(bridge) => stop_worker(bridge).await,
                None => Ok(()),
            }
        }))
    }
}

fn spawn_worker(profile: Profile, preferences: Arc<Preferences>) -> ActiveBridge {
    let (commands, requests) = mpsc::channel(COMMAND_QUEUE_CAPACITY);
    let (stop, shutdown) = oneshot::channel();
    let (core_done, core_stopped) = oneshot::channel();
    let task = async_runtime::spawn(serve(profile, requests, shutdown, preferences, core_done));
    ActiveBridge {
        commands,
        worker: Worker {
            stop,
            task,
            core_stopped,
        },
    }
}

/// Stop one worker and wait for its task to end.
///
/// Awaiting instead of aborting is what releases the profile host and the
/// authenticated broker session: an aborted task drops them only when the
/// runtime eventually polls the cancellation, which used to leave the profile
/// locked against the relaunch that follows an in-app update.
async fn stop_worker(bridge: ActiveBridge) -> IpcResult<()> {
    let ActiveBridge { commands, worker } = bridge;
    drop(commands);
    let _ = worker.stop.send(());
    let result = worker.task.await;
    // If the bridge was aborted, its JoinHandle for serve_desktop was dropped.
    // The core still owns the profile until it sees EOF and finishes cleanup.
    // A dropped sender means no core started, or the core itself was dropped.
    let _ = worker.core_stopped.await;
    result.map_err(|error| {
        IpcError::new(
            "INTERNAL_ERROR",
            format!("The desktop runtime worker did not stop: {error}"),
        )
    })?
}

struct FrameWriter(Zeroizing<Vec<u8>>);

impl Write for FrameWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_REQUEST_BYTES - 1 - self.0.len() {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode_request(id: u64, mut request: Map<String, Value>) -> IpcResult<Zeroizing<Vec<u8>>> {
    let supplied_id = request
        .insert("requestId".into(), Value::from(id))
        .is_some();
    let mut frame = FrameWriter(Zeroizing::new(Vec::new()));
    let encoded = serde_json::to_writer(&mut frame, &request);
    remove_secret(&mut request, "runtimeKey");
    if supplied_id {
        return Err(IpcError::new(
            "INVALID_INPUT",
            "The desktop host assigns request IDs",
        ));
    }
    encoded.map_err(|error| {
        if error.is_io() {
            IpcError::new(
                "RESOURCE_LIMIT",
                "Desktop IPC request exceeds its size limit",
            )
        } else {
            IpcError::new("INVALID_INPUT", "Could not encode the desktop request")
        }
    })?;
    validate_desktop_request(&frame.0)?;
    frame.0.push(b'\n');
    Ok(frame.0)
}

fn remove_secret(object: &mut Map<String, Value>, key: &str) {
    if let Some(Value::String(mut secret)) = object.remove(key) {
        secret.zeroize();
    }
}

fn decode_reply(
    bytes: &[u8],
    request_id: u64,
    redact_mcp_token: bool,
) -> IpcResult<IpcResult<Value>> {
    let invalid_reply = || IpcError::new("INTERNAL_ERROR", "Invalid desktop runtime reply");
    let mut reply: Map<String, Value> =
        serde_json::from_slice(bytes).map_err(|_| invalid_reply())?;
    if reply.len() != 2
        || reply.remove("requestId").and_then(|value| value.as_u64()) != Some(request_id)
    {
        return Err(invalid_reply());
    }
    if let Some(mut value) = reply.remove("value") {
        if redact_mcp_token && let Some(endpoint) = value.as_object_mut() {
            remove_secret(endpoint, "accessToken");
        }
        return Ok(Ok(value));
    }
    let error = reply
        .remove("error")
        .ok_or_else(invalid_reply)
        .and_then(|error| serde_json::from_value(error).map_err(|_| invalid_reply()))?;
    Ok(Err(error))
}

async fn serve(
    profile: Profile,
    mut requests: mpsc::Receiver<Pending>,
    mut shutdown: oneshot::Receiver<()>,
    preferences: Arc<Preferences>,
    core_done: oneshot::Sender<()>,
) -> IpcResult<()> {
    let (data, first) = loop {
        let Some(pending) = next_request(&mut requests, &mut shutdown).await else {
            return Ok(());
        };
        if pending.reply.is_closed() {
            continue;
        }
        let profile = profile.clone();
        let data = async_runtime::spawn_blocking(move || profile.resolve())
            .await
            .map_err(|_| {
                IpcError::new("INTERNAL_ERROR", "Could not prepare the desktop profile")
            })?;
        match data {
            Ok(data) => break (data, pending),
            Err(error) => {
                let _ = pending.reply.send(Err(error.into()));
            }
        }
    };
    if !matches!(
        shutdown.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ) {
        return Ok(());
    }

    let (desktop, runtime) = tokio::io::duplex(PIPE_CAPACITY);
    let core = async_runtime::spawn(async move {
        let (input, output) = tokio::io::split(runtime);
        let result = serve_desktop(&data, input, output).await;
        let _ = core_done.send(());
        result
    });
    let (input, mut output) = tokio::io::split(desktop);
    let mut input = BufReader::new(input);
    let mut reply = Zeroizing::new(Vec::new());
    let mut first = Some(first);
    let result = loop {
        let pending = match first.take() {
            Some(pending) => pending,
            None => match next_request(&mut requests, &mut shutdown).await {
                Some(pending) => pending,
                None => break Ok(()),
            },
        };
        if pending.reply.is_closed() {
            continue;
        }
        let result = async {
            output
                .write_all(&pending.frame)
                .await
                .map_err(|_| IpcError::disconnected())?;
            (&mut input)
                .take(MAX_DESKTOP_REPLY_BYTES as u64)
                .read_until(b'\n', &mut reply)
                .await
                .map_err(|_| IpcError::disconnected())?;
            if reply.last() != Some(&b'\n') {
                return Err(IpcError::disconnected());
            }
            decode_reply(
                &reply,
                pending.id,
                matches!(pending.kind, RequestKind::StartMcp),
            )
        }
        .await;
        reply.zeroize();
        match result {
            Ok(value) => {
                if let Ok(response) = &value {
                    preferences.apply_reply(pending.kind, response);
                }
                let _ = pending.reply.send(value);
            }
            Err(error) => {
                let _ = pending.reply.send(Err(error.clone()));
                break Err(error);
            }
        }
    };

    drop(requests);
    let _ = output.shutdown().await;
    drop(input);
    let closed = core
        .await
        .map_err(|_| IpcError::disconnected())?
        .map_err(IpcError::from);
    result.and(closed)
}

async fn next_request(
    requests: &mut mpsc::Receiver<Pending>,
    shutdown: &mut oneshot::Receiver<()>,
) -> Option<Pending> {
    tokio::select! {
        biased;
        _ = shutdown => None,
        pending = requests.recv() => pending,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use lnwjud_runtime::host::ProfileHost;
    use serde_json::json;

    fn object(value: Value) -> Map<String, Value> {
        let Value::Object(object) = value else {
            panic!("test request must be an object");
        };
        object
    }

    #[test]
    fn frames_assign_the_id_and_reject_invalid_or_oversized_requests() {
        let frame = encode_request(7, object(json!({"command": "snapshot"}))).unwrap();
        assert_eq!(frame.last(), Some(&b'\n'));
        assert_eq!(
            serde_json::from_slice::<Value>(&frame).unwrap()["requestId"],
            7
        );
        for value in [
            json!({"command": "snapshot", "requestId": 7}),
            json!({"command": "snapshot", "extra": true}),
            json!({"command": "execute", "path": "no"}),
        ] {
            assert_eq!(
                encode_request(7, object(value)).unwrap_err().code,
                "INVALID_INPUT"
            );
        }
        let value = json!({"command": "addProject", "path": "a".repeat(MAX_REQUEST_BYTES)});
        assert_eq!(
            encode_request(7, object(value)).unwrap_err().code,
            "RESOURCE_LIMIT"
        );
    }

    #[test]
    fn only_correlated_complete_runtime_replies_pass() {
        let endpoint =
            br#"{"requestId":7,"value":{"url":"http://localhost","accessToken":"secret"}}"#;
        assert_eq!(
            decode_reply(endpoint, 7, true).unwrap().unwrap(),
            json!({"url": "http://localhost"})
        );
        assert!(decode_reply(endpoint, 8, false).is_err());
        assert!(decode_reply(br#"{"requestId":7,"value":false,"error":{}}"#, 7, false).is_err());
        let error = br#"{"requestId":7,"error":{"code":"CONFLICT","message":"Busy"}}"#;
        assert_eq!(
            decode_reply(error, 7, false).unwrap().unwrap_err().code,
            "CONFLICT"
        );
    }

    #[tokio::test]
    async fn invalid_request_leaves_the_live_profile_and_mcp_session_intact() {
        let root = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let args = crate::cli::Args::parse_from([
            "lnwjud".as_ref(),
            "--data-root".as_ref(),
            root.path().as_os_str(),
        ]);
        let runtime = RuntimeSession::start(args.profile);
        let command = |value| runtime.request(object(value));
        command(json!({"command":"snapshot"})).await.unwrap();
        assert!(runtime.close_to_tray());
        command(json!({"command":"setUserSettings","settings":{"closeBehavior":"quit"}}))
            .await
            .unwrap();
        assert!(!runtime.close_to_tray());
        let profile = lnwjud_runtime::desktop_profile::initialize_isolated(root.path(), None, None)
            .unwrap()
            .data_path;
        let added = command(json!({"command":"addProject","path":workspace.path()}))
            .await
            .unwrap();
        let endpoint = command(json!({"command":"startMcp","workspaceId":added["id"]}))
            .await
            .unwrap();
        assert!(endpoint.get("accessToken").is_none());
        assert!(ProfileHost::open(&profile).is_err());
        assert!(
            command(json!({"command":"snapshot","extra":true}))
                .await
                .is_err()
        );
        let next = command(json!({"command":"snapshot"})).await.unwrap();
        assert_eq!(next["mcpUrl"], endpoint["url"]);
        assert!(next["mcpUrl"].as_str().is_some());
        runtime.begin_shutdown().unwrap().await.unwrap().unwrap();
        assert!(ProfileHost::open(&profile).is_ok());
    }

    #[tokio::test]
    async fn rebinding_after_profile_change_releases_the_old_profile_and_activates_the_new_one() {
        let root = tempfile::tempdir().unwrap();
        let ws1 = tempfile::tempdir().unwrap();
        let ws2 = tempfile::tempdir().unwrap();
        let args = crate::cli::Args::parse_from([
            "lnwjud".as_ref(),
            "--data-root".as_ref(),
            root.path().as_os_str(),
        ]);
        let runtime = RuntimeSession::start(args.profile);
        let added = runtime
            .request(object(json!({"command":"addProject","path":ws1.path()})))
            .await
            .unwrap();
        assert!(added["id"].as_str().is_some());
        let first_profile =
            lnwjud_runtime::desktop_profile::initialize_isolated(root.path(), None, None)
                .unwrap()
                .data_path;
        assert!(ProfileHost::open(&first_profile).is_err());

        let switched = runtime
            .rebind_after_profile_change(|| Ok(42usize))
            .await
            .unwrap();
        assert_eq!(switched, 42);
        let added2 = runtime
            .request(object(json!({"command":"addProject","path":ws2.path()})))
            .await
            .unwrap();
        assert!(added2["id"].as_str().is_some());
        runtime.begin_shutdown().unwrap().await.unwrap().unwrap();
        assert!(ProfileHost::open(&first_profile).is_ok());
    }

    #[tokio::test]
    async fn closed_worker_respawns_automatically_until_shutdown() {
        let root = tempfile::tempdir().unwrap();
        let args = crate::cli::Args::parse_from([
            "lnwjud".as_ref(),
            "--data-root".as_ref(),
            root.path().as_os_str(),
        ]);
        let runtime = RuntimeSession::start(args.profile);
        runtime
            .request(object(json!({"command":"snapshot"})))
            .await
            .unwrap();

        let commands = {
            let guard = runtime.active.lock().unwrap();
            let active = guard.as_ref().unwrap();
            active.worker.task.abort();
            active.commands.clone()
        };
        commands.closed().await;

        let recovered = runtime
            .request(object(json!({"command":"snapshot"})))
            .await
            .unwrap();
        assert!(recovered["version"].as_str().is_some());

        runtime.begin_shutdown().unwrap().await.unwrap().unwrap();
        assert_eq!(
            runtime
                .request(object(json!({"command":"snapshot"})))
                .await
                .unwrap_err()
                .code,
            "UNAVAILABLE"
        );
    }

    /// A profile switch empties the worker slot while it copies and commits the
    /// staged generation. A shutdown that only looked at that slot found nothing
    /// and reported "already stopped", so the quit path returned without ever
    /// calling `app.exit` — the window stayed open with no runtime behind it.
    #[tokio::test]
    async fn shutdown_during_a_profile_switch_still_stops_the_replacement_worker() {
        let root = tempfile::tempdir().unwrap();
        let args = crate::cli::Args::parse_from([
            "lnwjud".as_ref(),
            "--data-root".as_ref(),
            root.path().as_os_str(),
        ]);
        let runtime = std::sync::Arc::new(RuntimeSession::start(args.profile));
        let profile = lnwjud_runtime::desktop_profile::initialize_isolated(root.path(), None, None)
            .unwrap()
            .data_path;
        runtime
            .request(object(json!({"command":"snapshot"})))
            .await
            .unwrap();

        let (entered, waiting) = tokio::sync::oneshot::channel();
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let switching = {
            let runtime = std::sync::Arc::clone(&runtime);
            tokio::spawn(async move {
                runtime
                    .rebind_after_profile_change(move || {
                        let _ = entered.send(());
                        let _ = blocked.recv();
                        Ok(9usize)
                    })
                    .await
            })
        };
        waiting.await.unwrap();
        let shutdown = runtime
            .begin_shutdown()
            .expect("shutdown must be owned while the worker slot is empty");
        release.send(()).unwrap();
        shutdown.await.unwrap().unwrap();
        assert_eq!(switching.await.unwrap().unwrap(), 9);
        assert!(runtime.begin_shutdown().is_none());
        assert!(
            ProfileHost::open(&profile).is_ok(),
            "the replacement worker outlived the shutdown"
        );
    }
}
