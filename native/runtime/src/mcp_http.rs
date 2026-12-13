//! Loopback MCP transport used by both the desktop profile host and CLI.

use std::{future::Future, sync::Arc};

use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;

use crate::{Result, RuntimeError, mcp::McpHost};

pub fn token_digest(token: &str) -> Result<[u8; 32]> {
    if !(32..=512).contains(&token.len())
        || !token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
    {
        return Err(RuntimeError::Input(
            "Use a URL-safe HTTP access token of at least 32 characters".to_owned(),
        ));
    }
    Ok(Sha256::digest(token.as_bytes()).into())
}

pub async fn serve(
    listener: TcpListener,
    host: McpHost,
    digest: [u8; 32],
    stop: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    if !listener.local_addr()?.ip().is_loopback() {
        return Err(RuntimeError::Denied(
            "The native MCP listener must bind to a loopback address".to_owned(),
        ));
    }
    let config = StreamableHttpServerConfig::default()
        .with_json_response(true)
        .with_max_request_body_bytes(256 * 1024);
    let host = host.with_transport("loopback_http").with_stateless_scope();
    let service = StreamableHttpService::new(
        move || Ok(host.clone().with_new_session()),
        Arc::new(LocalSessionManager::default()),
        config,
    );
    let router = Router::new()
        .nest_service("/mcp", service)
        .layer(middleware::from_fn_with_state(digest, authorize));
    axum::serve(listener, router)
        .with_graceful_shutdown(stop)
        .await?;
    Ok(())
}

pub(crate) async fn authorize(
    State(digest): State<[u8; 32]>,
    request: Request,
    next: Next,
) -> Response {
    if request.headers().contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if header_digest(request.headers()).is_some_and(|token| bool::from(token.ct_eq(&digest))) {
        return next.run(request).await;
    }
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Bearer")],
    )
        .into_response()
}

fn header_digest(headers: &HeaderMap) -> Option<[u8; 32]> {
    let header = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = header.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("Bearer") {
        return None;
    }
    token_digest(token).ok()
}
