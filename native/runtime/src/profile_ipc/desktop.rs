use std::{net::Ipv4Addr, path::Path, sync::Arc, time::Duration};

use aws_lc_rs::hmac;
use axum::{
    extract::{
        Request, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::{
    net::TcpStream,
    sync::{Mutex, Semaphore, watch},
    time::{Instant, sleep, timeout},
};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Message as ClientMessage, client::IntoClientRequest, protocol::WebSocketConfig},
};

use crate::{
    Result, RuntimeError,
    host::{
        DesktopRequest, MAX_DESKTOP_REPLY_BYTES, MAX_REQUEST_BYTES, ProfileHost,
        encode_desktop_reply,
    },
};

use super::{Broker, RUNTIME_MARKER, RouterState, read_marker, token_digest, unseal_token};

const PEER_PROOF: &str = "x-lnwjud-profile-proof";
// Internal authenticated websocket frames, not renderer IPC commands.
const CLOSE_FOR_UPDATE: &[u8] = b"lnwjud-profile-desktop-v1/close-for-update";
const UPDATE_CLOSED: &[u8] = b"lnwjud-profile-desktop-v1/update-closed";
/// How long `Broker::stop()` waits for an attached window to release its session.
const DETACH_DEADLINE: Duration = Duration::from_secs(5);

pub(super) struct DesktopControl {
    pub(super) host: Mutex<ProfileHost>,
    session: Arc<Semaphore>,
    detach: watch::Sender<bool>,
}

impl DesktopControl {
    pub(super) fn new(host: ProfileHost) -> Self {
        let (detach, _) = watch::channel(false);
        Self {
            host: Mutex::new(host),
            session: Arc::new(Semaphore::new(1)),
            detach,
        }
    }

    /// Ask an attached Desktop window to leave so this owner can stop.
    ///
    /// Without it, `Broker::stop()` waits on the session permit forever: an idle
    /// window answers every 15-second keepalive, so its socket never closes and
    /// the profile lock is never released for the relaunch or update worker.
    pub(super) fn signal_detach(&self) {
        self.detach.send_replace(true);
    }

    /// Wait for the attached window to release its session, bounded so a
    /// wedged peer cannot hold the profile open indefinitely.
    ///
    /// The permit is released immediately on success: the caller only needs to
    /// know the previous session ended before it tears the listener down.
    pub(super) async fn wait_for_detach(&self) -> bool {
        match timeout(DETACH_DEADLINE, self.session.acquire()).await {
            Ok(Ok(permit)) => {
                drop(permit);
                true
            }
            _ => false,
        }
    }

    /// Wait for the attached window to release its session, without a deadline.
    ///
    /// The stdio handover needs this opposite wait: the window is the profile's
    /// live client once its MCP transport disconnected, so the owner keeps
    /// serving it until it leaves. `stop()` uses the bounded
    /// [`Self::wait_for_detach`] instead, because an update must not be held
    /// open by a window that never leaves.
    pub(super) async fn wait_for_session_release(&self) {
        if let Ok(permit) = self.session.acquire().await {
            drop(permit);
        }
    }
}

pub(super) async fn authorize_peer(
    State(key): State<[u8; 32]>,
    request: Request,
    next: Next,
) -> Response {
    if request.headers().contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let key = hmac::Key::new(hmac::HMAC_SHA256, &key);
    let Some(nonce) = peer_nonce(request.headers()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if !matches_proof(&key, b"desktop", nonce, request.headers()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let proof = make_proof(&key, b"owner", nonce);
    let mut response = next.run(request).await;
    if matches!(
        response.status(),
        StatusCode::SWITCHING_PROTOCOLS | StatusCode::NOT_FOUND | StatusCode::CONFLICT
    ) {
        response.headers_mut().insert(PEER_PROOF, proof);
    }
    response
}

pub(super) async fn owner_occupied() -> Response {
    StatusCode::NOT_FOUND.into_response()
}

fn peer_nonce(headers: &HeaderMap) -> Option<&[u8; 24]> {
    headers
        .get(header::SEC_WEBSOCKET_KEY)?
        .as_bytes()
        .try_into()
        .ok()
}

fn proof_message(role: &[u8], nonce: &[u8; 24]) -> Vec<u8> {
    [b"lnwjud-profile-desktop-v1/", role, b"/", nonce].concat()
}

fn make_proof(key: &hmac::Key, role: &[u8], nonce: &[u8; 24]) -> HeaderValue {
    let proof = hmac::sign(key, &proof_message(role, nonce));
    let mut value =
        HeaderValue::from_str(&hex::encode(proof.as_ref())).expect("hex is an HTTP header");
    value.set_sensitive(true);
    value
}

fn matches_proof(key: &hmac::Key, role: &[u8], nonce: &[u8; 24], headers: &HeaderMap) -> bool {
    let mut expected = [0; 32];
    headers
        .get(PEER_PROOF)
        .is_some_and(|header| hex::decode_to_slice(header.as_bytes(), &mut expected).is_ok())
        && hmac::verify(key, &proof_message(role, nonce), &expected).is_ok()
}

pub(super) async fn upgrade(
    State(state): State<Arc<RouterState>>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let control = Arc::clone(&state.desktop);
    let Ok(session) = Arc::clone(&control.session).try_acquire_owned() else {
        return StatusCode::CONFLICT.into_response();
    };
    upgrade
        .max_message_size(MAX_REQUEST_BYTES)
        .max_frame_size(MAX_REQUEST_BYTES)
        .on_upgrade(move |socket| async move {
            let _session = session;
            if !serve_attached(&control, socket).await {
                let _ = control.host.lock().await.detach_desktop().await;
            }
        })
}

async fn serve_attached(control: &DesktopControl, mut socket: WebSocket) -> bool {
    let mut keepalive = tokio::time::interval(Duration::from_secs(15));
    keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut detach = control.detach.subscribe();
    keepalive.tick().await;
    loop {
        let message = tokio::select! {
            incoming = socket.recv() => match incoming {
                Some(Ok(message)) => message,
                _ => break,
            },
            // The owner is stopping and needs this session's permit back. Report
            // `true` so the caller does not run the best-effort detach here: the
            // stop path itself performs the authenticated desktop shutdown.
            // The wait is wrapped so the borrowed `watch::Ref` it returns is
            // dropped inside the branch; holding it in the `select!` output
            // makes the upgrade callback non-`Send`.
            _ = async {
                let _ = detach.wait_for(|shutdown| *shutdown).await;
            } => {
                let _ = timeout(Duration::from_secs(2), socket.send(Message::Close(None))).await;
                return true;
            }
            _ = keepalive.tick() => {
                if !matches!(
                    timeout(Duration::from_secs(5), socket.send(Message::Ping(Vec::new().into()))).await,
                    Ok(Ok(()))
                ) {
                    break;
                }
                continue;
            }
        };
        let bytes = match message {
            Message::Binary(bytes) => bytes,
            Message::Close(_) => break,
            _ => continue,
        };
        if bytes.as_ref() == CLOSE_FOR_UPDATE {
            let result = control.host.lock().await.close_prepared_update().await;
            if result.is_ok() {
                let _ = timeout(
                    Duration::from_secs(5),
                    socket.send(Message::Binary(UPDATE_CLOSED.to_vec().into())),
                )
                .await;
            }
            // A refused update must not fall through to best-effort shutdown,
            // which would discard the tunnel without a successful stop.
            return true;
        }
        let Ok(frame) = DesktopRequest::decode(&bytes) else {
            break;
        };
        let request_id = frame.id();
        let (reply, resume_tunnel) = control.host.lock().await.desktop_request(frame).await;
        let Ok(encoded) = encode_desktop_reply(request_id, &reply) else {
            break;
        };
        if !matches!(
            timeout(
                Duration::from_secs(5),
                socket.send(Message::Binary(encoded.into()))
            )
            .await,
            Ok(Ok(()))
        ) {
            break;
        }
        if resume_tunnel {
            // Provider I/O must not run under the desktop lock: the panel keeps
            // polling status while Remote MCP reconnects.
            let work = {
                let mut host = control.host.lock().await;
                host.resume_desktop_tunnel().await
            };
            if let Some(work) = work {
                tokio::spawn(work.run_automatic());
            }
        }
    }
    false
}

enum AttachFailure {
    DesktopOwner,
    DesktopAlreadyAttached,
    Unreachable,
}

enum Backend {
    Owner(Broker),
    Attached(Box<WebSocketStream<TcpStream>>),
}

pub(crate) struct DesktopBridge<'a> {
    data_path: &'a Path,
    backend: Option<Backend>,
    update_prepared: bool,
}

impl<'a> DesktopBridge<'a> {
    pub(crate) fn new(data_path: &'a Path) -> Self {
        Self {
            data_path,
            backend: None,
            update_prepared: false,
        }
    }

    async fn connect(&self) -> Result<Backend> {
        self.connect_with_deadline(Duration::from_secs(10)).await
    }

    async fn connect_with_deadline(&self, wait: Duration) -> Result<Backend> {
        let deadline = Instant::now() + wait;
        let mut last_failure = AttachFailure::Unreachable;
        loop {
            let backoff = match ProfileHost::open(self.data_path) {
                Ok(profile) => {
                    return Ok(Backend::Owner(Broker::start(profile, None, false).await?));
                }
                Err(RuntimeError::ProfileLocked) => match attached_socket(self.data_path).await {
                    Ok(socket) => return Ok(Backend::Attached(Box::new(socket))),
                    Err(failure) => {
                        if !matches!(failure, AttachFailure::Unreachable) {
                            // Never let a later transient timeout overwrite a verified owner conflict.
                            last_failure = failure;
                            Duration::from_millis(250)
                        } else {
                            Duration::from_millis(100)
                        }
                    }
                },
                Err(error) => return Err(error),
            };
            if Instant::now() >= deadline {
                let message = match last_failure {
                    AttachFailure::DesktopOwner => {
                        "Another lnwjud Desktop window already owns this profile"
                    }
                    AttachFailure::DesktopAlreadyAttached => {
                        "Another lnwjud Desktop window is already attached to this profile"
                    }
                    AttachFailure::Unreachable => "Could not attach to the owner of this profile",
                };
                return Err(RuntimeError::Conflict(message.to_owned()));
            }
            sleep(backoff).await;
        }
    }

    pub(crate) async fn request(
        &mut self,
        frame: DesktopRequest,
        bytes: &[u8],
    ) -> Result<(Value, bool)> {
        if self.backend.is_none() {
            if self.update_prepared {
                return Err(RuntimeError::Conflict(
                    "The prepared update lost its profile owner".to_owned(),
                ));
            }
            self.backend = Some(self.connect().await?);
        }
        let request_timeout = forward_timeout(&frame);
        let result = match self.backend.as_mut().expect("backend established") {
            Backend::Owner(broker) => {
                return Ok(broker
                    .desktop
                    .host
                    .lock()
                    .await
                    .desktop_request(frame)
                    .await);
            }
            Backend::Attached(socket) => forward(socket, frame.id(), bytes, request_timeout).await,
        };
        self.settle_update_state(&frame, &result);
        if result.is_err() {
            // A command can have been committed before the peer disconnects.
            // A later frame can reconnect without replaying this one.
            self.backend.take();
        }
        result.map(|reply| (reply, false))
    }

    /// Records what a forwarded command means for the prepared-update state.
    ///
    /// A cancel is a release. A dropped connection while it was in flight is
    /// indistinguishable from a committed cancel — the owner clears its own
    /// update guard when the socket dies — so keeping `update_prepared` set
    /// refused every later command, and `close()`, with "The prepared update
    /// lost its profile owner" long after the update had been cancelled.
    fn settle_update_state(&mut self, frame: &DesktopRequest, result: &Result<Value>) {
        match (frame, result) {
            (DesktopRequest::PrepareAppUpdate { .. }, Ok(reply)) if reply["value"] == true => {
                self.update_prepared = true;
            }
            (DesktopRequest::CancelAppUpdate { .. }, _) => self.update_prepared = false,
            _ => {}
        }
    }

    /// Keeps the attached socket polled while no command is in flight.
    ///
    /// `serve_attached()` pings every 15 seconds. A bridge that reads its
    /// socket only inside `request()` lets those frames pile up in the TCP
    /// buffer: tungstenite answers a ping as soon as the frame is read, so an
    /// unread ping leaves the owner believing the window is gone, and the next
    /// `forward()` has to drain the backlog before it can see its own reply.
    /// Polling here also drops a dead peer immediately, which lets the next
    /// command reconnect instead of failing once first. An owning bridge talks
    /// to the in-process host and has nothing to poll, so the future stays
    /// pending and the caller keeps waiting on its own input.
    ///
    /// Pong tracking on the owner is deliberately left alone: a window that is
    /// stuck inside a synchronous host call cannot answer any frame, so a
    /// pong deadline would drop live windows instead of frozen ones.
    pub(crate) async fn keepalive(&mut self) {
        loop {
            let alive = {
                let Some(Backend::Attached(socket)) = self.backend.as_mut() else {
                    std::future::pending::<()>().await;
                    return;
                };
                match socket.next().await {
                    // Replies to commands that already gave up carry no state:
                    // the owner commits any side effect before it answers. The
                    // protocol layer answers pings itself as they are read.
                    Some(Ok(_)) => true,
                    Some(Err(_)) | None => false,
                }
            };
            if !alive {
                self.backend = None;
                return;
            }
        }
    }

    pub(crate) async fn resume_tunnel(&self) {
        if let Some(Backend::Owner(broker)) = &self.backend {
            let work = {
                let mut host = broker.desktop.host.lock().await;
                host.resume_desktop_tunnel().await
            };
            if let Some(work) = work {
                // Detached so the reply that asked for the resume is not held
                // by provider I/O; the work reclaims its own gateway if the
                // owner closes first.
                tokio::spawn(work.run_automatic());
            }
        }
    }

    pub(crate) async fn close(mut self) -> Result<()> {
        match self.backend.take() {
            Some(Backend::Owner(broker)) => broker.stop().await?,
            Some(Backend::Attached(mut socket)) if self.update_prepared => {
                let confirmed = timeout(Duration::from_secs(60), async {
                    socket
                        .send(ClientMessage::Binary(CLOSE_FOR_UPDATE.to_vec().into()))
                        .await
                        .ok()?;
                    while let Some(Ok(message)) = socket.next().await {
                        match message {
                            ClientMessage::Binary(bytes) => {
                                return (bytes.as_ref() == UPDATE_CLOSED).then_some(());
                            }
                            ClientMessage::Close(_) => return None,
                            _ => {}
                        }
                    }
                    None
                })
                .await;
                if !matches!(confirmed, Ok(Some(()))) {
                    return Err(RuntimeError::Conflict(
                        "The profile owner did not confirm a clean update shutdown".to_owned(),
                    ));
                }
            }
            None if self.update_prepared => {
                return Err(RuntimeError::Conflict(
                    "The prepared update lost its profile owner".to_owned(),
                ));
            }
            _ => {}
        }
        Ok(())
    }
}

fn forward_timeout(frame: &DesktopRequest) -> Duration {
    match frame {
        DesktopRequest::InstallRemoteMcpProvider { .. } => Duration::from_secs(210),
        DesktopRequest::StartTunnel { .. }
        | DesktopRequest::StopTunnel { .. }
        | DesktopRequest::StartRemoteMcp { .. }
        | DesktopRequest::StopRemoteMcp { .. }
        | DesktopRequest::StopMcp { .. }
        | DesktopRequest::RestartMcp { .. }
        | DesktopRequest::PrepareAppUpdate { .. }
        | DesktopRequest::InstallPdfProvider { .. } => Duration::from_secs(90),
        _ => Duration::from_secs(45),
    }
}

async fn attached_socket(
    profile: &Path,
) -> std::result::Result<WebSocketStream<TcpStream>, AttachFailure> {
    let Ok(marker) = read_marker(&profile.join(RUNTIME_MARKER)) else {
        return Err(AttachFailure::Unreachable);
    };
    let Ok(token) = unseal_token(&marker.credential) else {
        return Err(AttachFailure::Unreachable);
    };
    let Ok(digest) = token_digest(&token) else {
        return Err(AttachFailure::Unreachable);
    };
    let key = hmac::Key::new(hmac::HMAC_SHA256, &digest);
    let Ok(mut request) = format!("ws://127.0.0.1:{}/desktop", marker.port).into_client_request()
    else {
        return Err(AttachFailure::Unreachable);
    };
    // Authenticate both peers before sending any desktop command data.
    let Some(nonce) = peer_nonce(request.headers()).copied() else {
        return Err(AttachFailure::Unreachable);
    };
    request
        .headers_mut()
        .insert(PEER_PROOF, make_proof(&key, b"desktop", &nonce));
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_DESKTOP_REPLY_BYTES))
        .max_frame_size(Some(MAX_DESKTOP_REPLY_BYTES));
    timeout(Duration::from_millis(1500), async {
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, marker.port))
            .await
            .map_err(|_| AttachFailure::Unreachable)?;
        let (socket, response) = client_async_with_config(request, stream, Some(config))
            .await
            .map_err(|error| match error {
                tokio_tungstenite::tungstenite::Error::Http(response)
                    if matches_proof(&key, b"owner", &nonce, response.headers()) =>
                {
                    match response.status() {
                        StatusCode::NOT_FOUND => AttachFailure::DesktopOwner,
                        StatusCode::CONFLICT => AttachFailure::DesktopAlreadyAttached,
                        _ => AttachFailure::Unreachable,
                    }
                }
                _ => AttachFailure::Unreachable,
            })?;
        if !matches_proof(&key, b"owner", &nonce, response.headers()) {
            return Err(AttachFailure::Unreachable);
        }
        Ok(socket)
    })
    .await
    .unwrap_or(Err(AttachFailure::Unreachable))
}

async fn forward(
    socket: &mut WebSocketStream<TcpStream>,
    id: u64,
    bytes: &[u8],
    deadline: Duration,
) -> Result<Value> {
    let response = timeout(deadline, async {
        socket
            .send(ClientMessage::Binary(bytes.to_vec().into()))
            .await
            .ok()?;
        while let Some(Ok(message)) = socket.next().await {
            match message {
                ClientMessage::Binary(bytes) => {
                    let reply: Value = serde_json::from_slice(&bytes).ok()?;
                    return (reply.get("requestId")?.as_u64()? == id).then_some(reply);
                }
                ClientMessage::Ping(payload) => {
                    let _ = socket.send(ClientMessage::Pong(payload)).await;
                }
                ClientMessage::Close(_) => return None,
                _ => {}
            }
        }
        None
    })
    .await;
    response.ok().flatten().ok_or_else(|| {
        RuntimeError::Conflict(
            "Lost the shared profile connection. Refresh before retrying this command.".to_owned(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[tokio::test]
    async fn non_lock_conflicts_surface_immediately_without_attach_mask() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Connection::open(dir.path().join(crate::store::DATABASE_NAME))?;
        db.execute_batch("CREATE TABLE legacy_only (id INTEGER);")?;
        drop(db);

        let mut bridge = DesktopBridge::new(dir.path());
        let bytes = br#"{"command":"snapshot","requestId":1}"#;
        let result = timeout(
            Duration::from_secs(1),
            bridge.request(DesktopRequest::decode(bytes)?, bytes),
        )
        .await
        .expect("legacy DB conflict must fail immediately without waiting 10s");
        match result {
            Err(RuntimeError::Conflict(message)) => {
                assert!(message.contains("legacy database"), "{message}");
            }
            other => panic!("expected legacy database Conflict, got {other:?}"),
        }
        Ok(())
    }

    #[tokio::test]
    async fn desktop_owner_conflict_reports_desktop_owner_instead_of_generic_attach() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let owner = Broker::start(ProfileHost::open(dir.path())?, None, false).await?;
        let bridge = DesktopBridge::new(dir.path());
        let error = match bridge
            .connect_with_deadline(Duration::from_millis(350))
            .await
        {
            Ok(_) => panic!("expected desktop-owner conflict"),
            Err(error) => error,
        };
        assert_eq!(
            error.to_string(),
            "Another lnwjud Desktop window already owns this profile"
        );
        owner.stop().await?;
        Ok(())
    }

    #[tokio::test]
    async fn desktop_owner_conflict_survives_a_later_unreachable_retry() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let _lock = crate::desktop_profile::lock_profile_host(dir.path())?;
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let credential = crate::profile_ipc::seal_token(&token)?;
        let digest = token_digest(&token)?;
        let marker_path = dir.path().join(RUNTIME_MARKER);
        let mut staged = tempfile::NamedTempFile::new_in(dir.path())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            staged
                .as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        serde_json::to_writer(
            staged.as_file_mut(),
            &serde_json::json!({
                "port": port,
                "credential": credential,
            }),
        )
        .map_err(|_| RuntimeError::Unavailable)?;
        staged.persist(&marker_path).map_err(|error| error.error)?;

        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_counter = Arc::clone(&hits);
        let hit = Arc::new(tokio::sync::Notify::new());
        let hit_signal = Arc::clone(&hit);
        let shutdown_signal = Arc::clone(&hit);
        let marker_for_handler = marker_path.clone();
        let app = axum::Router::new()
            .route(
                "/desktop",
                axum::routing::get(move || {
                    let hits_counter = Arc::clone(&hits_counter);
                    let hit_signal = Arc::clone(&hit_signal);
                    let marker_for_handler = marker_for_handler.clone();
                    async move {
                        hits_counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        // Remove the marker so subsequent retries deterministically become Unreachable.
                        let _ = std::fs::remove_file(&marker_for_handler);
                        hit_signal.notify_one();
                        owner_occupied().await
                    }
                }),
            )
            .layer(axum::middleware::from_fn_with_state(digest, authorize_peer));
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = timeout(Duration::from_secs(2), shutdown_signal.notified()).await;
                })
                .await;
        });

        let bridge = DesktopBridge::new(dir.path());
        let error = match bridge
            .connect_with_deadline(Duration::from_millis(450))
            .await
        {
            Ok(_) => panic!("expected desktop-owner conflict"),
            Err(error) => error,
        };
        hit.notify_one();
        let _ = timeout(Duration::from_secs(2), server).await;
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "owner endpoint must be hit once before later retries become unreachable"
        );
        assert_eq!(
            error.to_string(),
            "Another lnwjud Desktop window already owns this profile"
        );
        Ok(())
    }

    #[tokio::test]
    async fn desktop_bridge_attaches_when_stdio_owner_publishes_marker_asynchronously() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let profile = ProfileHost::open(dir.path())?;
        let data_path = dir.path().to_path_buf();
        let owner_task = tokio::spawn(async move {
            sleep(Duration::from_millis(300)).await;
            Broker::start(profile, None, true).await
        });
        let mut bridge = DesktopBridge::new(&data_path);
        let bytes = br#"{"command":"snapshot","requestId":1}"#;
        let (reply, _) = bridge
            .request(DesktopRequest::decode(bytes)?, bytes)
            .await?;
        assert!(reply.get("value").is_some(), "{reply:?}");
        bridge.close().await?;
        let owner = owner_task.await.map_err(|_| RuntimeError::Unavailable)??;
        owner.stop().await?;
        Ok(())
    }

    /// A dropped socket during `CancelAppUpdate` used to leave the prepared
    /// update armed, so every later command — including `close()` — failed with
    /// "The prepared update lost its profile owner" even though the owner had
    /// already cleared its guard in `detach_desktop()`. A cancel is a release
    /// whether or not its reply survived the connection.
    #[test]
    fn a_cancel_whose_reply_is_lost_still_releases_the_prepared_update() {
        let dir = tempfile::tempdir().unwrap();
        let mut bridge = DesktopBridge::new(dir.path());
        let armed: Result<Value> = Ok(serde_json::json!({ "value": true }));
        let lost = Err(RuntimeError::Conflict(
            "Lost the shared profile connection. Refresh before retrying this command.".to_owned(),
        ));

        bridge.settle_update_state(&DesktopRequest::PrepareAppUpdate { request_id: 1 }, &armed);
        assert!(bridge.update_prepared);

        bridge.settle_update_state(&DesktopRequest::CancelAppUpdate { request_id: 2 }, &lost);
        assert!(
            !bridge.update_prepared,
            "a cancel with a lost reply must release the prepared update"
        );

        // A lost reply to any other command still keeps the handoff armed: only
        // the owner may clear it.
        bridge.settle_update_state(&DesktopRequest::PrepareAppUpdate { request_id: 3 }, &armed);
        bridge.settle_update_state(&DesktopRequest::Snapshot { request_id: 4 }, &lost);
        assert!(bridge.update_prepared);

        bridge.settle_update_state(&DesktopRequest::CancelAppUpdate { request_id: 5 }, &armed);
        assert!(!bridge.update_prepared);
    }

    /// A fake profile owner that pings every 20 ms, answers every forwarded
    /// command with a matching `requestId`, and counts the pongs it receives.
    async fn keepalive_owner(
        dir: &Path,
    ) -> Result<(
        Arc<std::sync::atomic::AtomicUsize>,
        tokio::task::JoinHandle<()>,
    )> {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let credential = crate::profile_ipc::seal_token(&token)?;
        let digest = token_digest(&token)?;
        let marker_path = dir.join(RUNTIME_MARKER);
        let mut staged = tempfile::NamedTempFile::new_in(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            staged
                .as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        serde_json::to_writer(
            staged.as_file_mut(),
            &serde_json::json!({
                "port": port,
                "credential": credential,
            }),
        )
        .map_err(|_| RuntimeError::Unavailable)?;
        staged.persist(&marker_path).map_err(|error| error.error)?;

        let pongs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&pongs);
        let app = axum::Router::new()
            .route(
                "/desktop",
                axum::routing::get(move |upgrade: WebSocketUpgrade| {
                    let counter = Arc::clone(&counter);
                    async move {
                        upgrade.on_upgrade(move |mut socket: WebSocket| async move {
                            let mut keepalive = tokio::time::interval(Duration::from_millis(20));
                            loop {
                                tokio::select! {
                                    incoming = socket.recv() => match incoming {
                                        Some(Ok(Message::Pong(_))) => {
                                            counter.fetch_add(
                                                1,
                                                std::sync::atomic::Ordering::SeqCst,
                                            );
                                        }
                                        Some(Ok(Message::Binary(bytes))) => {
                                            let id = serde_json::from_slice::<Value>(&bytes)
                                                .ok()
                                                .and_then(|frame| {
                                                    frame.get("requestId")?.as_u64()
                                                });
                                            if let Some(id) = id {
                                                let reply = serde_json::json!({
                                                    "requestId": id,
                                                    "value": {},
                                                });
                                                let bytes = serde_json::to_vec(&reply)
                                                    .unwrap_or_default();
                                                if socket
                                                    .send(Message::Binary(bytes.into()))
                                                    .await
                                                    .is_err()
                                                {
                                                    return;
                                                }
                                            }
                                        }
                                        Some(Ok(_)) => {}
                                        _ => return,
                                    },
                                    _ = keepalive.tick() => {
                                        if socket
                                            .send(Message::Ping(Vec::new().into()))
                                            .await
                                            .is_err()
                                        {
                                            return;
                                        }
                                    }
                                }
                            }
                        })
                    }
                }),
            )
            .layer(axum::middleware::from_fn_with_state(digest, authorize_peer));
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok((pongs, server))
    }

    /// An idle Desktop window used to read its socket only inside `request()`,
    /// so the owner's 15-second keepalives queued in the TCP buffer and a dead
    /// owner was noticed only when the next command failed. The idle poll has
    /// to answer them with no command in flight.
    #[tokio::test]
    async fn an_idle_bridge_answers_the_owner_keepalive_without_a_request() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let _lock = crate::desktop_profile::lock_profile_host(dir.path())?;
        let (pongs, server) = keepalive_owner(dir.path()).await?;

        let mut bridge = DesktopBridge::new(dir.path());
        bridge.backend = Some(bridge.connect_with_deadline(Duration::from_secs(2)).await?);
        assert!(
            timeout(Duration::from_millis(500), bridge.keepalive())
                .await
                .is_err(),
            "an idle attached bridge must keep polling instead of returning"
        );
        assert!(
            pongs.load(std::sync::atomic::Ordering::SeqCst) >= 1,
            "the idle bridge never answered an owner keepalive"
        );
        server.abort();
        Ok(())
    }

    /// The session has to keep the attached socket polled between commands.
    /// Polling it only inside `request()` leaves the owner's keepalives unread
    /// until the desktop sends its next command.
    #[tokio::test]
    async fn an_idle_desktop_session_answers_owner_keepalives_between_commands() -> Result<()> {
        use std::sync::atomic::Ordering;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex};

        let dir = tempfile::tempdir()?;
        let _lock = crate::desktop_profile::lock_profile_host(dir.path())?;
        let (pongs, server) = keepalive_owner(dir.path()).await?;

        let (mut desktop_input, session_input) = duplex(8 * 1024);
        let (session_output, mut desktop_output) = duplex(8 * 1024);
        let profile = dir.path().to_path_buf();
        let session = tokio::spawn(async move {
            crate::host::serve_desktop(&profile, session_input, session_output).await
        });

        desktop_input
            .write_all(b"{\"command\":\"snapshot\",\"requestId\":1}\n")
            .await?;
        desktop_input.flush().await?;
        let mut reply = String::new();
        let read = timeout(
            Duration::from_secs(5),
            BufReader::new(&mut desktop_output).read_line(&mut reply),
        )
        .await
        .expect("the desktop session must answer its first command")?;
        assert!(read > 0, "the desktop session closed instead of answering");
        assert!(reply.contains("\"requestId\":1"), "{reply}");

        // The first command attached the socket. Nothing else is written from
        // here, so only the idle poll can answer the following keepalives.
        let before = pongs.load(Ordering::SeqCst);
        sleep(Duration::from_millis(400)).await;
        assert!(
            pongs.load(Ordering::SeqCst) >= before + 5,
            "an idle desktop session stopped answering the owner's keepalives"
        );
        session.abort();
        server.abort();
        Ok(())
    }
}
