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
    sync::{Mutex, Semaphore, SemaphorePermit},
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

pub(super) struct DesktopControl {
    pub(super) host: Mutex<ProfileHost>,
    session: Arc<Semaphore>,
}

impl DesktopControl {
    pub(super) fn new(host: ProfileHost) -> Self {
        Self {
            host: Mutex::new(host),
            session: Arc::new(Semaphore::new(1)),
        }
    }

    pub(super) async fn wait_for_detach(&self) -> SemaphorePermit<'_> {
        self.session
            .acquire()
            .await
            .expect("session semaphore stays open")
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
    keepalive.tick().await;
    loop {
        let message = tokio::select! {
            incoming = socket.recv() => match incoming {
                Some(Ok(message)) => message,
                _ => break,
            },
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
            control.host.lock().await.resume_desktop_tunnel().await;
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
        let prepares_update = matches!(&frame, DesktopRequest::PrepareAppUpdate { .. });
        let cancels_update = matches!(&frame, DesktopRequest::CancelAppUpdate { .. });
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
            Backend::Attached(socket) => {
                forward(socket, frame.id(), bytes, request_timeout).await
            }
        };
        if result.as_ref().is_ok_and(|reply| reply["value"] == true) {
            if prepares_update {
                self.update_prepared = true;
            } else if cancels_update {
                self.update_prepared = false;
            }
        }
        if result.is_err() {
            // A command can have been committed before the peer disconnects.
            // A later frame can reconnect without replaying this one.
            self.backend.take();
        }
        result.map(|reply| (reply, false))
    }

    pub(crate) async fn resume_tunnel(&self) {
        if let Some(Backend::Owner(broker)) = &self.backend {
            broker
                .desktop
                .host
                .lock()
                .await
                .resume_desktop_tunnel()
                .await;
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
        let error = match bridge.connect_with_deadline(Duration::from_millis(350)).await {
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
        let error = match bridge.connect_with_deadline(Duration::from_millis(450)).await {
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
    async fn desktop_bridge_attaches_when_stdio_owner_publishes_marker_asynchronously()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let profile = ProfileHost::open(dir.path())?;
        let data_path = dir.path().to_path_buf();
        let owner_task = tokio::spawn(async move {
            sleep(Duration::from_millis(300)).await;
            Broker::start(profile, None, true).await
        });
        let mut bridge = DesktopBridge::new(&data_path);
        let bytes = br#"{"command":"snapshot","requestId":1}"#;
        let (reply, _) = bridge.request(DesktopRequest::decode(bytes)?, bytes).await?;
        assert!(reply.get("value").is_some(), "{reply:?}");
        bridge.close().await?;
        let owner = owner_task.await.map_err(|_| RuntimeError::Unavailable)??;
        owner.stop().await?;
        Ok(())
    }
}
