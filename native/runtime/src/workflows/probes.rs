//! Connection checks use only the owned loopback listener or an in-process STDIO transport.
use super::*;
use crate::{files::WorkspaceFiles, mcp::McpHost, profile_ipc::STDIO_ACTOR};
use rmcp::ServiceExt;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    time::timeout,
};

const PROTOCOL: &str = "2025-11-25";
const BUDGET: Duration = Duration::from_secs(4);
const MAX_REPLY: usize = 256 * 1024;
type ProbeResult = std::result::Result<&'static str, &'static str>;

fn initialize() -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":PROTOCOL,
        "capabilities":{},"clientInfo":{"name":"lnwjud-local-check","version":"1"}}})
}
fn initialized() -> Value {
    json!({"jsonrpc":"2.0","method":"notifications/initialized"})
}
fn health() -> Value {
    json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"health","arguments":{}}})
}

pub(super) fn record(out: &mut Value, result: ProbeResult, name: &str) {
    match result {
        Ok(status) => {
            out["toolCall"] = json!("verified");
            out["health"] = json!(status);
            out["summary"] = json!(format!(
                "{name} protocol check succeeded. Registry health: {status}."
            ));
        }
        Err(reason) => {
            out["reason"] = json!(reason);
            out["summary"] = json!(format!("{name} health call was not verified. {reason}"));
        }
    }
}

fn frame(text: &str, stream: bool, id: u64) -> Option<Value> {
    let matches = |v: &Value| v["jsonrpc"] == "2.0" && v["id"] == id;
    if !stream {
        return serde_json::from_str(text).ok().filter(matches);
    }
    text.replace("\r\n", "\n").split("\n\n").find_map(|event| {
        let data = event
            .lines()
            .filter_map(|s| s.strip_prefix("data:"))
            .collect::<Vec<_>>()
            .join("\n");
        serde_json::from_str(&data).ok().filter(matches)
    })
}

fn validate(reply: &Value) -> ProbeResult {
    if reply.get("error").is_some() || reply["result"]["isError"] == true {
        return Err("The health tool refused the request.");
    }
    match reply["result"]["structuredContent"]["status"].as_str() {
        Some("ok") => Ok("ok"),
        Some("degraded") => Ok("degraded"),
        _ => Err("The health response is invalid."),
    }
}

fn http_error(e: reqwest::Error) -> &'static str {
    match e.status().map(|s| s.as_u16()) {
        Some(401 | 403) => "The listener denied authorization.",
        Some(404) => "No MCP endpoint was found on this port.",
        _ if e.is_timeout() => "The listener timed out.",
        _ => "Cannot reach the local MCP listener.",
    }
}

async fn response(
    mut reply: reqwest::Response,
    id: u64,
) -> std::result::Result<Value, &'static str> {
    let stream = reply
        .headers()
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .is_some_and(|h| h.starts_with("text/event-stream"));
    let mut body = Vec::new();
    while let Some(chunk) = reply.chunk().await.map_err(http_error)? {
        if body.len() + chunk.len() > MAX_REPLY {
            return Err("The listener response is too large.");
        }
        body.extend_from_slice(&chunk);
        if let Ok(text) = std::str::from_utf8(&body)
            && let Some(message) = frame(text, stream, id)
        {
            return Ok(message);
        }
    }
    Err("The listener did not return the requested MCP response.")
}

pub(super) async fn gateway(url: &str, token: &str) -> ProbeResult {
    let target = reqwest::Url::parse(url).map_err(|_| "Invalid listener URL.")?;
    if target.scheme() != "http"
        || target.host_str() != Some("127.0.0.1")
        || target.path() != "/mcp"
    {
        return Err("Unsupported local endpoint.");
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(BUDGET)
        .build()
        .map_err(http_error)?;
    let request = |body: Value| {
        client
            .post(url)
            .bearer_auth(token)
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .header("mcp-protocol-version", PROTOCOL)
            .body(body.to_string())
    };
    let deadline = tokio::time::Instant::now() + BUDGET;
    let initial = request(initialize())
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(http_error)?;
    let session = initial
        .headers()
        .get("mcp-session-id")
        .ok_or("The listener did not establish a session.")?
        .clone();
    let session_request = |body| request(body).header("mcp-session-id", session.clone());
    let check = tokio::time::timeout_at(deadline, async {
        if response(initial, 1).await?["result"]["protocolVersion"] != PROTOCOL {
            return Err("Unsupported MCP protocol version.");
        }
        session_request(initialized())
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(http_error)?;
        let reply = session_request(health())
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(http_error)?;
        validate(&response(reply, 2).await?)
    })
    .await
    .unwrap_or(Err("The local MCP request timed out."));
    let _ = timeout(
        Duration::from_millis(500),
        client
            .delete(url)
            .bearer_auth(token)
            .header("mcp-session-id", session)
            .header("mcp-protocol-version", PROTOCOL)
            .send(),
    )
    .await;
    check
}

pub(super) async fn stdio(files: WorkspaceFiles, store: Arc<Store>) -> ProbeResult {
    let host = McpHost::new(files, store, STDIO_ACTOR).with_active_project_only();
    let (server, client) = tokio::io::duplex(64 * 1024);
    let exchange = async {
        let (input, mut output) = tokio::io::split(client);
        let mut lines = BufReader::new(input).lines();
        for request in [initialize(), initialized(), health()] {
            output
                .write_all(format!("{request}\n").as_bytes())
                .await
                .map_err(|_| "STDIO write failed.")?;
            let Some(id) = request["id"].as_u64() else {
                continue;
            };
            loop {
                let line = lines
                    .next_line()
                    .await
                    .map_err(|_| "STDIO read failed.")?
                    .ok_or("STDIO closed.")?;
                if line.len() > MAX_REPLY {
                    return Err("The STDIO response is too large.");
                }
                if let Some(reply) = frame(&line, false, id) {
                    if id == 2 {
                        return validate(&reply);
                    }
                    if reply["result"]["protocolVersion"] != PROTOCOL {
                        return Err("Unsupported STDIO protocol.");
                    }
                    break;
                }
            }
        }
        Err("The STDIO check was incomplete.")
    };
    timeout(BUDGET, async {
        tokio::select! {
            result=exchange=>result,
            _=async {
                if let Ok(service)=host.serve(server).await {
                    let _=service.waiting().await;
                }
            }=>Err("The STDIO transport closed before the check finished.")
        }
    })
    .await
    .unwrap_or(Err("The STDIO health call timed out."))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verifies_the_requested_rpc_reply_in_json_and_event_streams() {
        let data = json!({"jsonrpc":"2.0","id":2,"result":{"structuredContent":{"status":"ok"},"isError":false}});
        let stream = format!(
            ": keep-alive\r\n\r\ndata: {{\"jsonrpc\":\"2.0\",\"id\":9}}\r\n\r\ndata: {data}\r\n\r\n"
        );
        for (text, sse) in [(stream, true), (data.to_string(), false)] {
            assert_eq!(validate(&frame(&text, sse, 2).unwrap()), Ok("ok"));
            assert!(frame(&text, sse, 1).is_none());
        }
        assert!(validate(&json!({"result":{}})).is_err());
        assert!(
            validate(&json!({"result":{"isError":true,"structuredContent":{"status":"ok"}}}))
                .is_err()
        );
    }

    #[tokio::test]
    async fn live_gateway_and_stdio_health_checks_cannot_claim_a_rejected_call() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = tempfile::tempdir()?;
        let store = Arc::new(Store::open(dir.path())?);
        let project = store.register_workspace(root.path())?;
        {
            let db = store.connection()?;
            crate::store::write_setting(
                &db,
                crate::host::ACTIVE_WORKSPACES,
                &json!([project.id]).to_string(),
            )?;
            crate::store::write_setting(&db, crate::host::SELECTED_WORKSPACE, &project.id)?;
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = format!("http://{}/mcp", listener.local_addr()?);
        let host = McpHost::new(
            WorkspaceFiles::open(project.clone())?,
            store.clone(),
            "desktop-mcp-http",
        );
        let token = "a".repeat(64);
        let digest = crate::mcp_http::token_digest(&token)?;
        let (stop, wait) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(crate::mcp_http::serve(listener, host, digest, async {
            let _ = wait.await;
        }));
        assert_eq!(gateway(&address, &token).await, Ok("ok"));
        assert_eq!(
            gateway(&address, &"b".repeat(64)).await,
            Err("The listener denied authorization.")
        );
        assert_eq!(stdio(WorkspaceFiles::open(project)?, store).await, Ok("ok"));
        let _ = stop.send(());
        server.await.unwrap()?;
        Ok(())
    }
}
