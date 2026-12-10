//! Watcher protocol v1 on two loopback listeners owned by the Desktop profile.

mod control;
mod credentials;
mod projection;

pub(crate) use control::{WatcherControl, WatcherStatus};
// The key is platform-neutral: the Windows credential store and the backup
// restore both have to keep pointing at the live token locator.
pub(crate) use credentials::TOKEN_SETTING;
pub(crate) use projection::{date, public_text};

use std::{net::Ipv4Addr, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::{
        State, WebSocketUpgrade,
        ws::{CloseFrame, Message, WebSocket},
    },
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::{
    net::TcpListener,
    sync::{OwnedSemaphorePermit, Semaphore, broadcast, watch},
    task::JoinHandle,
    time::{Instant, interval_at, timeout},
};
use zeroize::Zeroizing;

use crate::store::Store;

const AUTH_TIMEOUT: Duration = Duration::from_secs(5);
const SEND_TIMEOUT: Duration = Duration::from_secs(2);
const HEARTBEAT: Duration = Duration::from_secs(20);
const MAX_CLIENTS: usize = 32;

#[derive(Clone, Copy)]
enum StartError {
    Credential,
    Listener,
    State,
}

struct Watcher {
    api_port: u16,
    pair_port: u16,
    stop: watch::Sender<bool>,
    tasks: [JoinHandle<()>; 2],
}

struct Api {
    store: Arc<Store>,
    digest: [u8; 32],
    instance: String,
    sockets: Arc<Semaphore>,
    snapshots: Arc<Semaphore>,
    stop: watch::Receiver<bool>,
}

struct Pairing {
    token: Zeroizing<String>,
    endpoint: String,
    port: u16,
}

impl Watcher {
    async fn start(store: Arc<Store>, renew: bool) -> Result<Self, StartError> {
        let api = listen(port("LNWJUD_WATCHER_PORT", 17890)?).await?;
        let pair = listen(port("LNWJUD_WATCHER_PAIR_PORT", 17891)?).await?;
        let api_port = api.local_addr().map_err(|_| StartError::Listener)?.port();
        let pair_port = pair.local_addr().map_err(|_| StartError::Listener)?.port();
        let instance = credentials::instance(&store).map_err(|_| StartError::State)?;
        let token = credentials::open(&store, renew)
            .await
            .map_err(|_| StartError::Credential)?;
        let (stop, stopped) = watch::channel(false);
        let state = Arc::new(Api {
            store,
            digest: digest(&token),
            instance,
            sockets: Arc::new(Semaphore::new(MAX_CLIENTS)),
            snapshots: Arc::new(Semaphore::new(2)),
            stop: stopped.clone(),
        });
        let api_app = Router::new()
            .route("/api/v1/snapshot", get(snapshot).options(preflight))
            .route("/api/v1/events", get(upgrade))
            .with_state(state);
        let pair_app = Router::new()
            .route("/api/v1/pair", get(pairing))
            .with_state(Arc::new(Pairing {
                token,
                endpoint: format!("http://127.0.0.1:{api_port}"),
                port: pair_port,
            }));
        Ok(Self {
            api_port,
            pair_port,
            stop,
            tasks: [
                serve(api, api_app, stopped.clone()),
                serve(pair, pair_app, stopped),
            ],
        })
    }

    fn ready(&self) -> bool {
        self.tasks.iter().all(|task| !task.is_finished())
    }

    fn endpoint(&self) -> String {
        format!("http://127.0.0.1:{}", self.api_port)
    }

    fn pairing_url(&self) -> String {
        format!("http://127.0.0.1:{}/api/v1/pair", self.pair_port)
    }

    async fn close(mut self) {
        self.stop.send_replace(true);
        let _ = timeout(SEND_TIMEOUT, async {
            for task in &mut self.tasks {
                let _ = task.await;
            }
        })
        .await;
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.send_replace(true);
        for task in &self.tasks {
            task.abort();
        }
    }
}

fn port(name: &str, default: u16) -> Result<u16, StartError> {
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => {
            value.trim().parse().map_err(|_| StartError::Listener)
        }
        Err(std::env::VarError::NotUnicode(_)) => Err(StartError::Listener),
        _ => Ok(default),
    }
}

async fn listen(port: u16) -> Result<TcpListener, StartError> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(|_| StartError::Listener)
}

fn serve(listener: TcpListener, app: Router, mut stopped: watch::Receiver<bool>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move { stopping(&mut stopped).await })
            .await;
    })
}

async fn stopping(stopped: &mut watch::Receiver<bool>) {
    let _ = stopped.wait_for(|stopped| *stopped).await;
}

fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

fn authenticated(expected: &[u8; 32], token: &str) -> bool {
    credentials::valid(token) && bool::from(expected.ct_eq(&digest(token)))
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let mut words = values.next()?.to_str().ok()?.split_ascii_whitespace();
    let kind = words.next()?;
    let token = words.next()?;
    (kind.eq_ignore_ascii_case("bearer") && words.next().is_none() && values.next().is_none())
        .then_some(token)
}

fn api_response(body: impl IntoResponse) -> Response {
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Authorization, Content-Type"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, OPTIONS"),
    );
    response
}

async fn preflight() -> Response {
    api_response(StatusCode::NO_CONTENT)
}

async fn snapshot(State(state): State<Arc<Api>>, headers: HeaderMap) -> Response {
    if !bearer(&headers).is_some_and(|token| authenticated(&state.digest, token)) {
        return api_response((
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            Json(json!({ "error": "unauthorized" })),
        ));
    }
    let Ok(permit) = state.snapshots.clone().try_acquire_owned() else {
        return api_response((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "busy" })),
        ));
    };
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        projection::snapshot(&state.store, &state.instance)
    })
    .await;
    match result {
        Ok(Ok(value)) => api_response(Json(value)),
        _ => api_response((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "snapshot_unavailable" })),
        )),
    }
}

async fn upgrade(State(state): State<Arc<Api>>, socket: WebSocketUpgrade) -> Response {
    let Ok(permit) = state.sockets.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    socket
        .max_message_size(2048)
        .max_frame_size(2048)
        .on_upgrade(move |socket| serve_socket(socket, state, permit))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Auth {
    #[serde(rename = "type")]
    kind: String,
    token: String,
}

async fn serve_socket(mut socket: WebSocket, state: Arc<Api>, _permit: OwnedSemaphorePermit) {
    let mut stopped = state.stop.clone();
    let message = tokio::select! {
        () = stopping(&mut stopped) => return,
        message = timeout(AUTH_TIMEOUT, socket.recv()) => message,
    };
    match message {
        Ok(Some(Ok(Message::Text(value)))) => {
            let Ok(auth) = serde_json::from_str::<Auth>(value.as_str()) else {
                close_socket(&mut socket, 4400, "invalid authentication frame").await;
                return;
            };
            let token = Zeroizing::new(auth.token);
            if auth.kind != "auth" || !authenticated(&state.digest, &token) {
                close_socket(&mut socket, 4401, "authentication failed").await;
                return;
            }
        }
        Err(_) => {
            close_socket(&mut socket, 4401, "authentication required").await;
            return;
        }
        Ok(Some(Ok(Message::Close(_))) | Some(Err(_)) | None) => return,
        _ => {
            close_socket(&mut socket, 4400, "invalid authentication frame").await;
            return;
        }
    }
    let mut events = state.store.activity.subscribe();
    if !send(
        &mut socket,
        Message::Text(r#"{"type":"ready","protocolVersion":1}"#.into()),
    )
    .await
    {
        return;
    }
    let mut heartbeat = interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = stopping(&mut stopped) => {
                close_socket(&mut socket, 1001, "runtime shutdown").await;
                break;
            }
            received = socket.recv() => {
                match received {
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                    Some(Ok(Message::Text(_) | Message::Binary(_))) => {
                        close_socket(&mut socket, 1008, "Watcher reads events only").await;
                        break;
                    }
                    _ => break,
                }
            }
            _ = heartbeat.tick() => {
                if !send(&mut socket, Message::Ping(Vec::new().into())).await {
                    break;
                }
            }
            event = events.recv() => {
                let event = match event {
                    Ok(event) => event,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                let store = state.store.clone();
                let workspace = event.workspace.clone();
                let visible = tokio::task::spawn_blocking(move || projection::visible_workspaces(&store)
                    .is_ok_and(|workspaces| workspaces.iter().any(|entry| entry.id == workspace)))
                    .await.unwrap_or(false);
                if visible && !send(&mut socket, Message::Text(projection::event_json(&event).to_string().into())).await {
                    break;
                }
            }
        }
    }
}

async fn send(socket: &mut WebSocket, message: Message) -> bool {
    timeout(SEND_TIMEOUT, socket.send(message))
        .await
        .is_ok_and(|result| result.is_ok())
}

async fn close_socket(socket: &mut WebSocket, code: u16, reason: &'static str) {
    let _ = send(
        socket,
        Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        })),
    )
    .await;
}

fn same_host(value: &str, port: u16) -> bool {
    ["127.0.0.1", "localhost"].into_iter().any(|host| {
        value.eq_ignore_ascii_case(&format!("{host}:{port}"))
            || port == 80 && value.eq_ignore_ascii_case(host)
    })
}

fn local_pairing(headers: &HeaderMap, port: u16) -> bool {
    if [
        "forwarded",
        "x-forwarded-for",
        "x-forwarded-host",
        "x-forwarded-proto",
        "via",
    ]
    .into_iter()
    .any(|name| headers.contains_key(name))
    {
        return false;
    }
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    if !host.is_some_and(|host| same_host(host, port)) {
        return false;
    }
    if headers
        .get("sec-fetch-site")
        .is_some_and(|site| site != "none" && site != "same-origin")
    {
        return false;
    }
    headers.get(header::ORIGIN).is_none_or(|origin| {
        origin
            .to_str()
            .ok()
            .and_then(|origin| origin.strip_prefix("http://"))
            .is_some_and(|origin| same_host(origin, port))
    })
}

async fn pairing(State(pairing): State<Arc<Pairing>>, uri: Uri, headers: HeaderMap) -> Response {
    if !local_pairing(&headers, pairing.port) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "pairing_is_local" })),
        )
            .into_response();
    }
    let json_requested = uri
        .query()
        .is_some_and(|query| query.split('&').any(|item| item == "format=json"));
    let html_requested = headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("text/html"));
    let mut response = if html_requested && !json_requested {
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let html = include_str!("watcher/pairing.html")
            .replace("{{NONCE}}", &nonce)
            .replace("{{ENDPOINT}}", &escape_html(&pairing.endpoint))
            .replace("{{TOKEN}}", &escape_html(&pairing.token));
        let mut response = Html(html).into_response();
        let policy = format!(
            "default-src 'none'; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
        );
        if let Ok(policy) = HeaderValue::try_from(policy) {
            response
                .headers_mut()
                .insert(header::CONTENT_SECURITY_POLICY, policy);
        }
        response
    } else {
        Json(json!({ "protocolVersion": 1, "endpoint": pairing.endpoint, "token": pairing.token.as_str() })).into_response()
    };
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
