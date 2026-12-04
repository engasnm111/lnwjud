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
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        response.headers_mut().insert(PEER_PROOF, proof);
    }
    response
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
    while let Some(Ok(message)) = socket.recv().await {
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
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match ProfileHost::open(self.data_path) {
                Ok(profile) => {
                    return Ok(Backend::Owner(Broker::start(profile, None, false).await?));
                }
                Err(RuntimeError::Conflict(_)) => {
                    if let Ok(socket) = attached_socket(self.data_path).await {
                        return Ok(Backend::Attached(Box::new(socket)));
                    }
                }
                Err(error) => return Err(error),
            }
            if Instant::now() >= deadline {
                return Err(RuntimeError::Conflict(
                    "Could not attach to the owner of this profile".to_owned(),
                ));
            }
            sleep(Duration::from_millis(100)).await;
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
            Backend::Attached(socket) => forward(socket, frame.id(), bytes).await,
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

async fn attached_socket(profile: &Path) -> Result<WebSocketStream<TcpStream>> {
    let marker = read_marker(&profile.join(RUNTIME_MARKER))?;
    let token = unseal_token(&marker.credential)?;
    let key = hmac::Key::new(hmac::HMAC_SHA256, &token_digest(&token)?);
    let mut request = format!("ws://127.0.0.1:{}/desktop", marker.port)
        .into_client_request()
        .map_err(|_| RuntimeError::Unavailable)?;
    // Authenticate both peers before sending any desktop command data.
    let nonce = *peer_nonce(request.headers()).ok_or(RuntimeError::Unavailable)?;
    request
        .headers_mut()
        .insert(PEER_PROOF, make_proof(&key, b"desktop", &nonce));
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_DESKTOP_REPLY_BYTES))
        .max_frame_size(Some(MAX_DESKTOP_REPLY_BYTES));
    timeout(Duration::from_millis(500), async {
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, marker.port)).await?;
        let (socket, response) = client_async_with_config(request, stream, Some(config))
            .await
            .map_err(|_| RuntimeError::Unavailable)?;
        if !matches_proof(&key, b"owner", &nonce, response.headers()) {
            return Err(RuntimeError::Unavailable);
        }
        Ok(socket)
    })
    .await
    .map_err(|_| RuntimeError::Unavailable)?
}

async fn forward(socket: &mut WebSocketStream<TcpStream>, id: u64, bytes: &[u8]) -> Result<Value> {
    let response = timeout(Duration::from_secs(30), async {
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
