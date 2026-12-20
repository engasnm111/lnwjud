//! The public OAuth endpoint and the separate loopback-only consent listener.
//! The unprotected local MCP listener is never forwarded to a public provider.
use super::oauth::{Authorization, OAuthStore, param, token};
use crate::{Result, RuntimeError, mcp::McpHost};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{any, get, post},
};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};

const PROOF_HEADER: &str = "x-lnwj-gateway-proof";
struct Pending {
    auth: Authorization,
    csrf: String,
    expires: Instant,
}
struct GatewayState {
    store: OAuthStore,
    origin: OnceLock<String>,
    local: String,
    proof: String,
    active: AtomicBool,
    pending: Mutex<BTreeMap<String, Pending>>,
}
impl GatewayState {
    fn active_origin(&self) -> Option<&str> {
        self.active
            .load(Ordering::Acquire)
            .then(|| self.origin.get())
            .flatten()
            .map(String::as_str)
    }
    fn reset(&self) -> Result<()> {
        let mut pending = self.pending.lock().map_err(|_| RuntimeError::Unavailable)?;
        self.store.reset()?;
        pending.clear();
        Ok(())
    }
}
pub(super) struct Gateway {
    state: Arc<GatewayState>,
    pub(super) local_url: String,
    stop_public: Option<oneshot::Sender<()>>,
    stop_approval: Option<oneshot::Sender<()>>,
    public: JoinHandle<()>,
    approval: JoinHandle<()>,
}
impl Gateway {
    pub(super) async fn bind(profile: &Path, host: McpHost, port: u16) -> Result<Self> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
        let approval_listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let local_url = format!("http://{}", listener.local_addr()?);
        let state = Arc::new(GatewayState {
            store: OAuthStore::open(profile)?,
            origin: OnceLock::new(),
            local: format!("http://{}", approval_listener.local_addr()?),
            proof: token()?,
            active: AtomicBool::new(false),
            pending: Mutex::new(BTreeMap::new()),
        });
        let host = host.with_transport("external_mcp").with_stateless_scope();
        let service = StreamableHttpService::new(
            move || Ok(host.clone().with_new_session()),
            Arc::new(LocalSessionManager::default()),
            StreamableHttpServerConfig::default()
                .with_json_response(true)
                .with_max_request_body_bytes(256 * 1024),
        );
        let mcp = Router::new()
            .nest_service("/mcp", service)
            .route_layer(middleware::from_fn_with_state(state.clone(), authorize_mcp));
        let public_router = Router::new()
            .route(
                "/.well-known/oauth-protected-resource",
                get(resource_metadata),
            )
            .route(
                "/.well-known/oauth-protected-resource/mcp",
                get(resource_metadata),
            )
            .route(
                "/.well-known/oauth-authorization-server",
                get(server_metadata),
            )
            .route("/oauth/register", post(register))
            .route("/oauth/authorize", any(authorize))
            .route("/oauth/token", post(exchange))
            .with_state(state.clone())
            .merge(mcp);
        let approval_router = Router::new()
            .route("/approve/{id}", any(approve))
            .with_state(state.clone());
        let (stop_public, public_stopped) = oneshot::channel();
        let (stop_approval, approval_stopped) = oneshot::channel();
        let public = tokio::spawn(async move {
            let _ = axum::serve(listener, public_router)
                .with_graceful_shutdown(async {
                    let _ = public_stopped.await;
                })
                .await;
        });
        let approval = tokio::spawn(async move {
            let _ = axum::serve(approval_listener, approval_router)
                .with_graceful_shutdown(async {
                    let _ = approval_stopped.await;
                })
                .await;
        });
        Ok(Self {
            state,
            local_url,
            stop_public: Some(stop_public),
            stop_approval: Some(stop_approval),
            public,
            approval,
        })
    }

    pub(super) async fn activate(&self, origin: String) -> Result<()> {
        self.state
            .origin
            .set(origin.clone())
            .map_err(|_| RuntimeError::Conflict("Gateway origin is already fixed".to_owned()))?;
        verify_public_route(&origin, &self.state.proof).await?;
        self.state.active.store(true, Ordering::Release);
        Ok(())
    }

    pub(super) fn check_public_route(&self) -> Option<JoinHandle<Result<()>>> {
        let origin = self.origin()?.to_owned();
        let state = self.state.clone();
        Some(tokio::spawn(async move {
            verify_public_route(&origin, &state.proof).await
        }))
    }

    pub(super) fn running(&self) -> bool {
        self.state.active_origin().is_some()
            && !self.public.is_finished()
            && !self.approval.is_finished()
    }
    pub(super) fn origin(&self) -> Option<&str> {
        self.running().then(|| self.state.active_origin()).flatten()
    }
    pub(super) fn connected(&self) -> bool {
        self.origin()
            .is_some_and(|origin| self.state.store.connected(origin))
    }
    pub(super) async fn close(mut self) {
        self.state.active.store(false, Ordering::Release);
        if let Some(stop) = self.stop_public.take() {
            let _ = stop.send(());
        }
        if let Some(stop) = self.stop_approval.take() {
            let _ = stop.send(());
        }
        if tokio::time::timeout(Duration::from_secs(2), &mut self.public)
            .await
            .is_err()
        {
            self.public.abort();
            let _ = (&mut self.public).await;
        }
        if tokio::time::timeout(Duration::from_secs(2), &mut self.approval)
            .await
            .is_err()
        {
            self.approval.abort();
            let _ = (&mut self.approval).await;
        }
    }
    pub(super) fn reset(&self) -> Result<()> {
        self.state.reset()
    }
}

async fn verify_public_route(origin: &str, proof: &str) -> Result<()> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8))
        .build()
        .map_err(|_| RuntimeError::Unavailable)?;
    let response = client
        .get(format!("{origin}/.well-known/oauth-authorization-server"))
        .header("ngrok-skip-browser-warning", "1")
        .send()
        .await
        .map_err(|_| RuntimeError::Unavailable)?;
    if !response.status().is_success()
        || response
            .headers()
            .get(PROOF_HEADER)
            .and_then(|v| v.to_str().ok())
            != Some(proof)
    {
        return Err(RuntimeError::Denied(
            "The configured public origin is not forwarding to this OAuth gateway".to_owned(),
        ));
    }
    let response = client
        .post(format!("{origin}/mcp"))
        .header("ngrok-skip-browser-warning", "1")
        .send()
        .await
        .map_err(|_| RuntimeError::Unavailable)?;
    let expected =
        format!("Bearer resource_metadata=\"{origin}/.well-known/oauth-protected-resource/mcp\"");
    if response.status().as_u16() != 401
        || response
            .headers()
            .get("www-authenticate")
            .and_then(|v| v.to_str().ok())
            != Some(expected.as_str())
    {
        return Err(RuntimeError::Denied(
            "The public MCP endpoint did not enforce OAuth authorization".to_owned(),
        ));
    }
    Ok(())
}
impl Drop for Gateway {
    fn drop(&mut self) {
        self.state.active.store(false, Ordering::Release);
        if let Some(stop) = self.stop_public.take() {
            let _ = stop.send(());
        }
        if let Some(stop) = self.stop_approval.take() {
            let _ = stop.send(());
        }
        self.public.abort();
        self.approval.abort();
    }
}

fn json_response(status: StatusCode, value: Value) -> Response {
    (
        status,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::PRAGMA, "no-cache"),
        ],
        Json(value),
    )
        .into_response()
}
fn oauth_error(error: RuntimeError) -> Response {
    let (status, code) = match error {
        RuntimeError::Input(message) => (StatusCode::BAD_REQUEST, message),
        RuntimeError::Denied(message) => (
            if message == "invalid_client" {
                StatusCode::UNAUTHORIZED
            } else {
                StatusCode::FORBIDDEN
            },
            message,
        ),
        RuntimeError::Limit(_) => (
            StatusCode::TOO_MANY_REQUESTS,
            "temporarily_unavailable".to_owned(),
        ),
        _ => (
            StatusCode::SERVICE_UNAVAILABLE,
            "temporarily_unavailable".to_owned(),
        ),
    };
    json_response(status, json!({"error":code}))
}
fn unavailable() -> Response {
    json_response(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"error":"temporarily_unavailable"}),
    )
}
fn redirect(location: &str) -> Response {
    match HeaderValue::from_str(location) {
        Ok(value) => (
            StatusCode::FOUND,
            [
                (header::LOCATION, value),
                (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            ],
        )
            .into_response(),
        Err(_) => unavailable(),
    }
}
async fn resource_metadata(State(state): State<Arc<GatewayState>>) -> Response {
    let Some(origin) = state.origin.get() else {
        return unavailable();
    };
    json_response(
        StatusCode::OK,
        json!({"resource":format!("{origin}/mcp"),"authorization_servers":[origin],"bearer_methods_supported":["header"]}),
    )
}
async fn server_metadata(State(state): State<Arc<GatewayState>>) -> Response {
    let Some(origin) = state.origin.get() else {
        return unavailable();
    };
    let mut response = json_response(
        StatusCode::OK,
        json!({"issuer":origin,"authorization_endpoint":format!("{origin}/oauth/authorize"),"token_endpoint":format!("{origin}/oauth/token"),"registration_endpoint":format!("{origin}/oauth/register"),"response_types_supported":["code"],"grant_types_supported":["authorization_code","refresh_token"],"token_endpoint_auth_methods_supported":["none","client_secret_post"],"code_challenge_methods_supported":["S256"]}),
    );
    if let Ok(value) = HeaderValue::from_str(&state.proof) {
        response.headers_mut().insert(PROOF_HEADER, value);
    }
    response
}
fn unauthorized(origin: Option<&String>) -> Response {
    let challenge = origin
        .map(|origin| {
            format!(
                "Bearer resource_metadata=\"{origin}/.well-known/oauth-protected-resource/mcp\""
            )
        })
        .unwrap_or_else(|| "Bearer".to_owned());
    let mut response = StatusCode::UNAUTHORIZED.into_response();
    if let Ok(value) = HeaderValue::from_str(&challenge) {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, value);
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
async fn authorize_mcp(
    State(state): State<Arc<GatewayState>>,
    mut request: Request,
    next: Next,
) -> Response {
    if request.headers().contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let value = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"))
        .map(|(_, value)| value);
    if let (Some(origin), Some(value)) = (state.active_origin(), value) {
        if state.store.valid_access(origin, value) {
            // Tunnel providers may preserve the HTTPS public Host instead of
            // rewriting it to loopback. Only normalize the exact verified
            // gateway hostname after OAuth validation. All other hosts still
            // pass through rmcp's default DNS-rebinding protection.
            let public_host = origin.strip_prefix("https://").unwrap_or("");
            let matches_public = |authority: &str| {
                !public_host.is_empty()
                    && (authority.eq_ignore_ascii_case(public_host)
                        || authority
                            .strip_suffix(":443")
                            .is_some_and(|host| host.eq_ignore_ascii_case(public_host)))
            };
            let hosts = request.headers().get_all(header::HOST);
            let mut values = hosts.iter();
            let host = values.next();
            if values.next().is_some() {
                return StatusCode::FORBIDDEN.into_response();
            }
            let uri_authority = request.uri().authority();
            let public_request = match host {
                Some(value) => value.to_str().is_ok_and(matches_public),
                None => uri_authority.is_some_and(|authority| matches_public(authority.as_str())),
            };
            if public_request {
                if uri_authority.is_some_and(|authority| !matches_public(authority.as_str())) {
                    return StatusCode::FORBIDDEN.into_response();
                }
                request
                    .headers_mut()
                    .insert(header::HOST, HeaderValue::from_static("127.0.0.1"));
            }
            return next.run(request).await;
        }
    }
    unauthorized(state.origin.get())
}
fn has_content_type(request: &Request, expected: &str) -> bool {
    request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .is_some_and(|s| s.trim().eq_ignore_ascii_case(expected))
}
async fn register(State(state): State<Arc<GatewayState>>, request: Request) -> Response {
    if state.active_origin().is_none() {
        return unavailable();
    }
    if !has_content_type(&request, "application/json") {
        return json_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            json!({"error":"invalid_client_metadata"}),
        );
    }
    let Ok(body) = to_bytes(request.into_body(), 64 * 1024).await else {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({"error":"invalid_client_metadata"}),
        );
    };
    let Ok(input) = serde_json::from_slice::<Value>(&body) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({"error":"invalid_client_metadata"}),
        );
    };
    let Some(origin) = state.active_origin() else {
        return unavailable();
    };
    match state.store.register(origin, &input) {
        Ok(v) => json_response(StatusCode::CREATED, v),
        Err(e) => oauth_error(e),
    }
}
fn parse_form(raw: &str) -> Result<BTreeMap<String, String>> {
    if raw.len() > 32 * 1024 {
        return Err(RuntimeError::Input("invalid_request".to_owned()));
    }
    let mut url =
        reqwest::Url::parse("http://127.0.0.1/").map_err(|_| RuntimeError::Unavailable)?;
    url.set_query(Some(raw));
    let mut output = BTreeMap::new();
    for (key, value) in url.query_pairs() {
        if output.len() >= 64
            || output
                .insert(key.into_owned(), value.into_owned())
                .is_some()
        {
            return Err(RuntimeError::Input("invalid_request".to_owned()));
        }
    }
    Ok(output)
}
async fn request_params(request: Request, allow_get: bool) -> Result<BTreeMap<String, String>> {
    if request.method() == Method::GET && allow_get {
        return parse_form(request.uri().query().unwrap_or(""));
    }
    if request.method() != Method::POST
        || !has_content_type(&request, "application/x-www-form-urlencoded")
    {
        return Err(RuntimeError::Input("invalid_request".to_owned()));
    }
    let body = to_bytes(request.into_body(), 32 * 1024)
        .await
        .map_err(|_| RuntimeError::Input("invalid_request".to_owned()))?;
    parse_form(
        std::str::from_utf8(&body)
            .map_err(|_| RuntimeError::Input("invalid_request".to_owned()))?,
    )
}
async fn authorize(State(state): State<Arc<GatewayState>>, request: Request) -> Response {
    let params = match request_params(request, true).await {
        Ok(v) => v,
        Err(e) => return oauth_error(e),
    };
    let Some(origin) = state.active_origin() else {
        return unavailable();
    };
    let (auth, _) = match state.store.authorization(origin, &params) {
        Ok(v) => v,
        Err(e) => return oauth_error(e),
    };
    // A public client_id is not proof that this browser owns the original
    // grant. Every new authorization code needs local consent; refresh does not.
    let (id, csrf) = match (token(), token()) {
        (Ok(id), Ok(csrf)) => (id, csrf),
        _ => return unavailable(),
    };
    let Ok(mut pending) = state.pending.lock() else {
        return unavailable();
    };
    pending.retain(|_, p| p.expires > Instant::now());
    if pending.len() >= 8 {
        return oauth_error(RuntimeError::Limit(
            "Pending approvals exhausted".to_owned(),
        ));
    }
    pending.insert(
        id.clone(),
        Pending {
            auth,
            csrf,
            expires: Instant::now() + Duration::from_secs(60),
        },
    );
    redirect(&format!("{}/approve/{id}", state.local))
}
fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
// Only the already validated ChatGPT callback origin is allowed for the
// browser's post-approval redirect. Chromium also enforces form-action on
// redirected form submissions. The CSS nonce is independent of the CSRF token.
fn approval_page(status: StatusCode, title: &str, body: &str, allow_form: bool) -> Response {
    let Ok(nonce) = token() else {
        return unavailable();
    };
    let form_action = if allow_form {
        "'self' https://chatgpt.com"
    } else {
        "'none'"
    };
    let policy = format!(
        "default-src 'none'; style-src 'nonce-{nonce}'; form-action {form_action}; base-uri 'none'; frame-ancestors 'none'"
    );
    let html = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>{} · lnwjud</title><style nonce="{}">{}</style></head><body><main><div class="brand"><div class="mark" aria-hidden="true">L</div><div><strong>lnwjud</strong><span class="eyebrow">Secure local authorization</span></div></div><h1>{}</h1>{body}</main></body></html>"#,
        html_escape(title),
        nonce,
        include_str!("approval.css"),
        html_escape(title),
    );
    (
        status,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_SECURITY_POLICY, policy.as_str()),
            (header::REFERRER_POLICY, "same-origin"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::X_FRAME_OPTIONS, "DENY"),
        ],
        html,
    )
        .into_response()
}
fn approval_expired() -> Response {
    approval_page(
        StatusCode::GONE,
        "Connection request expired",
        "<p>This local approval request has expired or was already used.</p><p>Keep lnwjud and Remote MCP running on this computer, then return to ChatGPT and start a new connection.</p>",
        false,
    )
}
fn approval_denied() -> Response {
    approval_page(
        StatusCode::FORBIDDEN,
        "Connection request blocked",
        "<p>The request did not match this local approval session. No access was granted.</p><p>Open ChatGPT in a regular browser on the computer running lnwjud and start a new connection. Do not reuse an old approval link.</p>",
        false,
    )
}
async fn approve(State(state): State<Arc<GatewayState>>, request: Request) -> Response {
    // A public reverse proxy must never be able to route the approval endpoint.
    let authority = state.local.strip_prefix("http://").unwrap_or("");
    if request
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        != Some(authority)
        || request.headers().contains_key("forwarded")
        || request.headers().contains_key("x-forwarded-host")
    {
        return approval_denied();
    }
    let id = request
        .uri()
        .path()
        .strip_prefix("/approve/")
        .unwrap_or("")
        .to_owned();
    if id.len() != 43 {
        return approval_page(
            StatusCode::NOT_FOUND,
            "Connection request not found",
            "<p>Return to ChatGPT and start a new connection on this computer.</p>",
            false,
        );
    }
    if request.method() == Method::GET {
        let Some(origin) = state.active_origin() else {
            return unavailable();
        };
        let Ok(pending) = state.pending.lock() else {
            return unavailable();
        };
        let Some(p) = pending.get(&id).filter(|p| p.expires > Instant::now()) else {
            return approval_expired();
        };
        let body = format!(
            r#"<p>Allow ChatGPT to connect to lnwjud on this computer.</p><div class="notice">Only approve a connection you initiated. This request is valid for 60 seconds.</div><dl><dt>Client</dt><dd>{}</dd><dt>Callback</dt><dd><code>{}</code></dd><dt>Remote MCP</dt><dd><code>{}</code></dd></dl><form method="post"><input type="hidden" name="csrf" value="{}"><button type="submit">Approve connection</button></form><p class="foot">Close this tab to deny the request. You will return to ChatGPT after approval.</p>"#,
            html_escape(p.auth.name.as_deref().unwrap_or("ChatGPT")),
            html_escape(&p.auth.redirect),
            html_escape(origin),
            html_escape(&p.csrf)
        );
        return approval_page(StatusCode::OK, "Approve ChatGPT connection?", &body, true);
    }
    if request.method() != Method::POST
        || request
            .headers()
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            != Some(state.local.as_str())
    {
        return approval_denied();
    }
    let params = match request_params(request, false).await {
        Ok(v) => v,
        Err(e) => {
            return approval_page(
                oauth_error(e).status(),
                "Invalid approval request",
                "<p>Return to ChatGPT and start a new connection.</p>",
                false,
            );
        }
    };
    let Some(origin) = state.active_origin() else {
        return unavailable();
    };
    let Ok(mut pending) = state.pending.lock() else {
        return unavailable();
    };
    let Some(p) = pending.get(&id).filter(|p| p.expires > Instant::now()) else {
        return approval_expired();
    };
    if !bool::from(p.csrf.as_bytes().ct_eq(param(&params, "csrf").as_bytes())) {
        return approval_denied();
    }
    let Some(p) = pending.remove(&id) else {
        return approval_expired();
    };
    match state.store.code(origin, &p.auth, true) {
        Ok(v) => redirect(&v),
        Err(e) => approval_page(
            oauth_error(e).status(),
            "Connection could not be approved",
            "<p>Return to lnwjud to check Remote MCP status, then retry from ChatGPT.</p>",
            false,
        ),
    }
}
async fn exchange(State(state): State<Arc<GatewayState>>, request: Request) -> Response {
    let params = match request_params(request, false).await {
        Ok(v) => v,
        Err(e) => return oauth_error(e),
    };
    let Some(origin) = state.active_origin() else {
        return unavailable();
    };
    match state.store.exchange(origin, &params) {
        Ok(v) => json_response(StatusCode::OK, v),
        Err(e) => oauth_error(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{files::WorkspaceFiles, store::Store};
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};
    // Streamable HTTP may return JSON or an SSE event stream for session calls.
    async fn rpc_response(response: reqwest::Response, id: u64) -> Value {
        let body = response.text().await.unwrap();
        if let Ok(message) = serde_json::from_str::<Value>(&body) {
            assert_eq!(message["id"], id, "{message}");
            return message;
        }
        body.lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
            .find(|message| message["id"] == id)
            .unwrap_or_else(|| panic!("Missing JSON-RPC response {id}: {body}"))
    }

    #[tokio::test]
    async fn gateway_enforces_local_consent_pkce_and_revocation() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let workspace = store.register_workspace(project.path())?;
        let host = McpHost::new(WorkspaceFiles::open(workspace)?, store, "gateway-fixture");
        let gateway = Gateway::bind(profile.path(), host, 0).await?;
        let origin = "https://gateway.example.invalid";
        gateway.state.origin.set(origin.to_owned()).unwrap();
        gateway.state.active.store(true, Ordering::Release);
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let mcp = format!("{}/mcp", gateway.local_url);
        assert_eq!(
            client.post(&mcp).send().await.unwrap().status().as_u16(),
            401
        );
        let callback = "https://chatgpt.com/connector/oauth/fixture";
        let registered = client
            .post(format!("{}/oauth/register", gateway.local_url))
            .header("content-type", "application/json")
            .body(
                json!({"redirect_uris":[callback],"token_endpoint_auth_method":"none"}).to_string(),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(registered.status().as_u16(), 201);
        let registered: Value = serde_json::from_slice(&registered.bytes().await.unwrap()).unwrap();
        let id = registered["client_id"].as_str().unwrap();
        let verifier = "v".repeat(43);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut auth =
            reqwest::Url::parse(&format!("{}/oauth/authorize", gateway.local_url)).unwrap();
        auth.query_pairs_mut()
            .append_pair("client_id", id)
            .append_pair("redirect_uri", callback)
            .append_pair("response_type", "code")
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &challenge);
        let auth_response = client.get(auth).send().await.unwrap();
        assert_eq!(auth_response.status().as_u16(), 302);
        let approval = auth_response.headers()["location"]
            .to_str()
            .unwrap()
            .to_owned();
        let path = reqwest::Url::parse(&approval).unwrap().path().to_owned();
        assert_eq!(
            client
                .get(format!("{}{}", gateway.local_url, path))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            404
        );
        assert_eq!(
            client
                .post(&approval)
                .header("content-type", "application/x-www-form-urlencoded")
                .header("origin", "https://evil.invalid")
                .body("csrf=wrong")
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            403
        );
        let approval_page = client.get(&approval).send().await.unwrap();
        assert_eq!(approval_page.status().as_u16(), 200);
        // Chromium's form POST retains its same-origin Origin header with
        // this policy; no-referrer would instead serialize Origin as null.
        assert_eq!(
            approval_page.headers()[header::REFERRER_POLICY],
            "same-origin"
        );
        // The browser must be able to follow the POST redirect to the exact
        // supported ChatGPT origin, without permitting arbitrary form targets.
        let csp = approval_page.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap();
        assert_eq!(
            csp.split("; ")
                .find(|directive| directive.starts_with("form-action ")),
            Some("form-action 'self' https://chatgpt.com")
        );
        let html = approval_page.text().await.unwrap();
        let csrf = html
            .split("name=\"csrf\" value=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        for rejected_origin in ["null", "https://evil.invalid"] {
            assert_eq!(
                client
                    .post(&approval)
                    .header("origin", rejected_origin)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(format!("csrf={csrf}"))
                    .send()
                    .await
                    .unwrap()
                    .status()
                    .as_u16(),
                403
            );
        }
        assert_eq!(
            client
                .post(&approval)
                .header("origin", &gateway.state.local)
                .header("content-type", "application/x-www-form-urlencoded")
                .body("csrf=wrong")
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            403
        );
        let destination = if std::env::var_os("LNWJUD_OAUTH_BROWSER_SMOKE").is_some() {
            let script = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../scripts/test-native-oauth-browser.mjs");
            let output = tokio::process::Command::new("node")
                .arg(script)
                .arg(&approval)
                .arg(callback)
                .output()
                .await?;
            assert!(
                output.status.success(),
                "Browser approval failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            reqwest::Url::parse(std::str::from_utf8(&output.stdout).unwrap().trim()).unwrap()
        } else {
            let response = client
                .post(&approval)
                .header("origin", &gateway.state.local)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(format!("csrf={csrf}"))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status().as_u16(), 302);
            reqwest::Url::parse(response.headers()["location"].to_str().unwrap()).unwrap()
        };
        let code = destination
            .query_pairs()
            .find(|(k, _)| k == "code")
            .unwrap()
            .1
            .into_owned();
        let mut form = reqwest::Url::parse("http://localhost/").unwrap();
        form.query_pairs_mut()
            .append_pair("grant_type", "authorization_code")
            .append_pair("client_id", id)
            .append_pair("code", &code)
            .append_pair("redirect_uri", callback)
            .append_pair("code_verifier", &verifier);
        let token_response = client
            .post(format!("{}/oauth/token", gateway.local_url))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(form.query().unwrap().to_owned())
            .send()
            .await
            .unwrap();
        assert_eq!(token_response.status().as_u16(), 200);
        let tokens: Value = serde_json::from_slice(&token_response.bytes().await.unwrap()).unwrap();
        let access = tokens["access_token"].as_str().unwrap();
        let initialize = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"fixture","version":"1"}}}).to_string();
        let public_host = origin.strip_prefix("https://").unwrap();
        let request = |host: &str| {
            client
                .post(&mcp)
                .header("host", host)
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .body(initialize.clone())
        };
        assert_eq!(
            request(public_host).send().await.unwrap().status().as_u16(),
            401
        );
        for rejected_host in [
            "evil.invalid".to_owned(),
            format!("{public_host}.evil.invalid"),
            format!("{public_host}:8443"),
        ] {
            assert_eq!(
                request(&rejected_host)
                    .bearer_auth(access)
                    .send()
                    .await
                    .unwrap()
                    .status()
                    .as_u16(),
                403
            );
        }
        assert_eq!(
            request(public_host)
                .header("origin", "https://evil.invalid")
                .bearer_auth(access)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            403
        );
        let response = request(public_host)
            .bearer_auth(access)
            .header("x-forwarded-host", public_host)
            .header("x-forwarded-proto", "https")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 200);
        let session = response.headers()["mcp-session-id"]
            .to_str()
            .unwrap()
            .to_owned();
        let notification = client
            .post(&mcp)
            .bearer_auth(access)
            .header("host", public_host)
            .header("mcp-session-id", &session)
            .header("mcp-protocol-version", "2025-11-25")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(notification.status().as_u16(), 202);
        let listing = client
            .post(&mcp)
            .bearer_auth(access)
            .header("host", public_host)
            .header("mcp-session-id", &session)
            .header("mcp-protocol-version", "2025-11-25")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(listing.status().as_u16(), 200);
        let listing = rpc_response(listing, 2).await;
        assert!(
            listing["result"]["tools"]
                .as_array()
                .is_some_and(|tools| !tools.is_empty())
        );
        let called = client
            .post(&mcp)
            .bearer_auth(access)
            .header("host", public_host)
            .header("mcp-session-id", &session)
            .header("mcp-protocol-version", "2025-11-25")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"workspace_list","arguments":{}}}).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(called.status().as_u16(), 200);
        let called = rpc_response(called, 3).await;
        assert!(called.get("error").is_none(), "{called}");
        assert!(called["result"].is_object(), "{called}");
        assert_ne!(called["result"]["isError"], true, "{called}");
        let loopback = gateway.local_url.strip_prefix("http://").unwrap();
        assert_eq!(
            request(loopback)
                .bearer_auth(access)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            200
        );
        gateway.reset()?;
        assert_eq!(
            client
                .post(&mcp)
                .bearer_auth(access)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            401
        );
        gateway.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn gateway_publishes_normalized_issue_309_schemas_and_tracking() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        crate::optional_tools::set_enabled(&store, crate::optional_tools::Provider::Browser, true)?;
        let workspace = store.register_workspace(project.path())?;
        let host = McpHost::new(
            WorkspaceFiles::open(workspace.clone())?,
            store,
            "gateway-fixture",
        );
        let gateway = Gateway::bind(profile.path(), host, 0).await?;
        let origin = "https://gateway.example.invalid";
        gateway.state.origin.set(origin.to_owned()).unwrap();
        gateway.state.active.store(true, Ordering::Release);
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let callback = "https://chatgpt.com/connector/oauth/fixture";
        let registered: Value = serde_json::from_slice(
            &client
                .post(format!("{}/oauth/register", gateway.local_url))
                .header("content-type", "application/json")
                .body(
                    json!({"redirect_uris":[callback],"token_endpoint_auth_method":"none"})
                        .to_string(),
                )
                .send()
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap(),
        )
        .unwrap();
        let id = registered["client_id"].as_str().unwrap();
        let verifier = "v".repeat(43);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut auth =
            reqwest::Url::parse(&format!("{}/oauth/authorize", gateway.local_url)).unwrap();
        auth.query_pairs_mut()
            .append_pair("client_id", id)
            .append_pair("redirect_uri", callback)
            .append_pair("response_type", "code")
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &challenge);
        let approval = client.get(auth).send().await.unwrap().headers()["location"]
            .to_str()
            .unwrap()
            .to_owned();
        let html = client
            .get(&approval)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let csrf = html
            .split("name=\"csrf\" value=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        let location = client
            .post(&approval)
            .header("origin", &gateway.state.local)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(format!("csrf={csrf}"))
            .send()
            .await
            .unwrap()
            .headers()["location"]
            .to_str()
            .unwrap()
            .to_owned();
        let code = reqwest::Url::parse(&location)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "code")
            .unwrap()
            .1
            .into_owned();
        let mut form = reqwest::Url::parse("http://localhost/").unwrap();
        form.query_pairs_mut()
            .append_pair("grant_type", "authorization_code")
            .append_pair("client_id", id)
            .append_pair("code", &code)
            .append_pair("redirect_uri", callback)
            .append_pair("code_verifier", &verifier);
        let tokens: Value = serde_json::from_slice(
            &client
                .post(format!("{}/oauth/token", gateway.local_url))
                .header("content-type", "application/x-www-form-urlencoded")
                .body(form.query().unwrap().to_owned())
                .send()
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap(),
        )
        .unwrap();
        let access = tokens["access_token"].as_str().unwrap();
        let mcp = format!("{}/mcp", gateway.local_url);
        let public_host = origin.strip_prefix("https://").unwrap();

        let init_response = client
            .post(&mcp)
            .bearer_auth(access)
            .header("host", public_host)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"fixture","version":"1"}}}).to_string())
            .send()
            .await
            .unwrap();
        let session = init_response.headers()["mcp-session-id"]
            .to_str()
            .unwrap()
            .to_owned();
        let init_rpc = rpc_response(init_response, 1).await;
        assert_eq!(
            init_rpc["result"]["capabilities"]["tools"]["listChanged"],
            true
        );

        let _ = client
            .post(&mcp)
            .bearer_auth(access)
            .header("host", public_host)
            .header("mcp-session-id", &session)
            .header("mcp-protocol-version", "2025-11-25")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string())
            .send()
            .await
            .unwrap();

        let list_rpc = rpc_response(
            client
                .post(&mcp)
                .bearer_auth(access)
                .header("host", public_host)
                .header("mcp-session-id", &session)
                .header("mcp-protocol-version", "2025-11-25")
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .body(json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}).to_string())
                .send()
                .await
                .unwrap(),
            2,
        )
        .await;
        let tools = list_rpc["result"]["tools"].as_array().unwrap();

        for (index, tool_name) in ["dom_cdp", "process_logs", "health", "mcp_health"]
            .into_iter()
            .enumerate()
        {
            let listed = tools
                .iter()
                .find(|tool| tool["name"] == tool_name)
                .unwrap_or_else(|| panic!("missing {tool_name}"));
            let described_rpc = rpc_response(
                client
                    .post(&mcp)
                    .bearer_auth(access)
                    .header("host", public_host)
                    .header("mcp-session-id", &session)
                    .header("mcp-protocol-version", "2025-11-25")
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .body(json!({"jsonrpc":"2.0","id":10 + index as u64,"method":"tools/call","params":{"name":"tool_describe","arguments":{"name":tool_name}}}).to_string())
                    .send()
                    .await
                    .unwrap(),
                10 + index as u64,
            )
            .await;
            let described = &described_rpc["result"]["structuredContent"];
            assert_eq!(
                listed["inputSchema"], described["inputSchema"],
                "{tool_name}"
            );
            let diagnostic = &described["schemaDiagnostic"];
            assert_eq!(diagnostic["transport"], "external_mcp");
            assert_eq!(diagnostic["protocolVersion"], "2025-11-25");
            assert_eq!(diagnostic["publishedSchema"]["listToolsServedCount"], 1);
            assert_eq!(
                diagnostic["publishedSchema"]["matchesLastServedCatalog"],
                true
            );
            assert_eq!(diagnostic["publishedSchema"]["listChangedSupported"], true);
            assert_eq!(diagnostic["connectorSchema"]["status"], "unavailable");
            assert!(
                diagnostic["connectorSchema"]["reason"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty())
            );
            assert_eq!(
                diagnostic["connectorSchema"]["serverPublishedCatalogDigest"],
                diagnostic["catalogInputSchemaSha256"]
            );
            assert_eq!(
                diagnostic["connectorSchema"]["serverPublishedRevision"],
                diagnostic["schemaRevision"]
            );
        }

        let health_call = rpc_response(
            client
                .post(&mcp)
                .bearer_auth(access)
                .header("host", public_host)
                .header("mcp-session-id", &session)
                .header("mcp-protocol-version", "2025-11-25")
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .body(json!({"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"health","arguments":{}}}).to_string())
                .send()
                .await
                .unwrap(),
            20,
        )
        .await;
        assert_ne!(health_call["result"]["isError"], true, "{health_call}");
        assert_eq!(health_call["result"]["structuredContent"]["status"], "ok");
        assert_eq!(
            health_call["result"]["structuredContent"]["publishedCatalog"]["matchesLastServed"],
            true
        );

        let logs_call = rpc_response(
            client
                .post(&mcp)
                .bearer_auth(access)
                .header("host", public_host)
                .header("mcp-session-id", &session)
                .header("mcp-protocol-version", "2025-11-25")
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .body(json!({"jsonrpc":"2.0","id":21,"method":"tools/call","params":{"name":"process_logs","arguments":{"workspaceId":workspace.id,"processId":"missing","maxLines":10}}}).to_string())
                .send()
                .await
                .unwrap(),
            21,
        )
        .await;
        assert_ne!(logs_call["result"]["isError"], true, "{logs_call}");

        let dom_call = rpc_response(
            client
                .post(&mcp)
                .bearer_auth(access)
                .header("host", public_host)
                .header("mcp-session-id", &session)
                .header("mcp-protocol-version", "2025-11-25")
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .body(json!({"jsonrpc":"2.0","id":22,"method":"tools/call","params":{"name":"dom_cdp","arguments":{"workspaceId":workspace.id,"action":"list_tabs"}}}).to_string())
                .send()
                .await
                .unwrap(),
            22,
        )
        .await;
        assert_ne!(
            dom_call["result"]["structuredContent"]["error"]["code"], "INVALID_INPUT",
            "{dom_call}"
        );

        let mcp_health_call = rpc_response(
            client
                .post(&mcp)
                .bearer_auth(access)
                .header("host", public_host)
                .header("mcp-session-id", &session)
                .header("mcp-protocol-version", "2025-11-25")
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .body(json!({"jsonrpc":"2.0","id":23,"method":"tools/call","params":{"name":"mcp_health","arguments":{"workspaceId":workspace.id,"server":"missing"}}}).to_string())
                .send()
                .await
                .unwrap(),
            23,
        )
        .await;
        assert_ne!(
            mcp_health_call["result"]["structuredContent"]["error"]["code"], "INVALID_INPUT",
            "{mcp_health_call}"
        );

        gateway.close().await;
        Ok(())
    }
}
