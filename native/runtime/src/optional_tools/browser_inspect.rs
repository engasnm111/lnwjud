//! Read-only diagnostics for an exact page of the opt-in local browser.
//! Never relay arbitrary CDP commands, request bodies, headers or form values.
use super::*;
use futures_util::{SinkExt, StreamExt};
use std::net::Ipv4Addr;
use tokio::net::TcpStream;
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};

pub(crate) fn handles(name: &str) -> bool {
    matches!(
        name,
        "dom_cdp"
            | "dom_snapshot"
            | "inspect_web_app"
            | "browser_debug_context"
            | "console_context"
            | "network_context"
    )
}
#[derive(Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Action {
    ListTabs,
    Query,
    Snapshot,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Inspect {
    #[serde(rename = "workspaceId")]
    workspace_id: Option<String>,
    action: Option<Action>,
    tab_id: Option<String>,
    origin: Option<String>,
    selector: Option<String>,
    parameters: Option<Map<String, Value>>,
    steps: Option<Vec<Value>>,
    allow_protected_tab_action: Option<bool>,
    display_id: Option<String>,
    timeout_seconds: Option<f64>,
    approval: Option<Value>,
    request_id: Option<String>,
    metadata: Option<Value>,
    dry_run: Option<bool>,
    #[serde(rename = "userConfirmed")]
    user_confirmed: Option<bool>,
    #[serde(rename = "approvalId")]
    approval_id: Option<String>,
}
pub(super) fn tools() -> [ToolContract; 6] {
    [
        schema_tool::<Inspect>(
            "dom_cdp",
            "Use list_tabs for managed HTTP(S) page IDs and origins. Use query with selector, tab_id and origin for matching DOM nodes, or snapshot for structure.",
        ),
        schema_tool::<Inspect>(
            "dom_snapshot",
            "Read the bounded element tree of a tab_id and origin from dom_cdp. Omits field values and page text.",
        ),
        schema_tool::<Inspect>(
            "inspect_web_app",
            "Inspect DOM structure, accessibility roles and layout metrics for an exact tab_id and origin.",
        ),
        schema_tool::<Inspect>(
            "browser_debug_context",
            "Combine layout and live console and network event counts for one tab_id and origin.",
        ),
        schema_tool::<Inspect>(
            "console_context",
            "Observe console levels and exception counts for a 1 second sample on an exact tab_id and origin.",
        ),
        schema_tool::<Inspect>(
            "network_context",
            "Observe response status classes and failure counts for a 1 second sample on an exact tab_id and origin.",
        ),
    ]
}
fn invalid() -> RuntimeError {
    RuntimeError::Input("Use list_tabs to choose an exact tab_id and matching HTTP(S) origin. Supply a selector only for query.".into())
}
fn changed() -> RuntimeError {
    RuntimeError::Conflict("Browser target changed or is no longer available".into())
}
fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_hexdigit())
}
fn origin(text: &str) -> Option<String> {
    let url = reqwest::Url::parse(text).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.origin().ascii_serialization())
}
pub(super) async fn invoke(
    store: &Store,
    workspace: &str,
    actor: &str,
    name: &str,
    mut args: Map<String, Value>,
) -> Result<Value> {
    let req: Inspect = decode_tool(name, args.clone())?;
    require_workspace(workspace, req.workspace_id.as_deref())?;
    let list = matches!(req.action, Some(Action::ListTabs));
    let query = matches!(req.action, Some(Action::Query));
    let parameter = |key: &str| {
        req.parameters
            .as_ref()
            .and_then(|values| values.get(key))
            .and_then(Value::as_str)
    };
    let tab_id = req.tab_id.as_deref().or_else(|| parameter("tab_id"));
    let expected_origin = req.origin.as_deref().or_else(|| parameter("origin"));
    let selector = req.selector.as_deref().or_else(|| parameter("selector"));
    if req.steps.is_some()
        || (name != "dom_cdp" && req.action.is_some())
        || (name == "dom_cdp" && req.action.is_none())
        || (req.action.is_some_and(|action| {
            !matches!(action, Action::ListTabs | Action::Query | Action::Snapshot)
        }))
        || (query != selector.is_some())
        || selector.is_some_and(|s| {
            s.trim().is_empty() || s.len() > 256 || s.chars().any(char::is_control)
        })
    {
        return Err(invalid());
    }
    let tab = tab_id.unwrap_or("");
    let expected = expected_origin.unwrap_or("");
    if (list && (tab_id.is_some() || expected_origin.is_some()))
        || (!list && (!valid_id(tab) || origin(expected).as_deref() != Some(expected)))
    {
        return Err(invalid());
    }
    let port = crate::browser::managed_port();
    args.remove("approvalId");
    let digest = hex::encode(Sha256::digest(json!([port, args]).to_string()));
    if !crate::store::full_bypass_enabled(&*store.connection()?, actor)? {
        let label = if list {
            format!("List managed browser origins on localhost:{port}")
        } else {
            format!("{expected} • tab {tab} • {}", selector.unwrap_or(name))
        };
        crate::file_edit::authorize_action(
            store,
            workspace,
            actor,
            name,
            &label,
            &digest,
            req.approval_id.as_deref(),
        )?;
    }
    tokio::time::timeout(Duration::from_secs(6),async{
        let pages=pages(port).await?;
        if list{return Ok(json!({"tabs":pages}))}
        if !pages.iter().any(|v|v["tab_id"]==tab&&v["origin"]==expected){return Err(changed())}
        let mut page=Page::connect(port,tab).await?;
        page.confirm(expected).await?;
        let mut result=json!({"tab_id":tab,"origin":expected});
        if matches!(name,"dom_cdp"|"dom_snapshot"|"inspect_web_app"){
            let tree=page.send("DOM.getDocument",json!({"depth":if query{0}else{6},"pierce":false})).await?;
            let root=&tree["root"];
            if query{
                let matches=page.send("DOM.querySelectorAll",json!({"nodeId":root["nodeId"],"selector":selector})).await?;
                let ids=matches["nodeIds"].as_array().ok_or_else(changed)?;
                result["count"]=json!(ids.len());
                let mut nodes=vec![];
                for id in ids.iter().take(16){
                    let node=page.send("DOM.describeNode",json!({"nodeId":id,"depth":0})).await?;
                    nodes.push(json!({"tag":node["node"]["nodeName"],"childCount":node["node"]["childNodeCount"]}));
                }
                result["matches"]=json!(nodes);
            }else{
                let mut nodes=Vec::new();
                elements(root,0,&mut nodes);
                result["elements"]=json!(nodes);
                result["depthLimit"]=json!(6);
                result["nodeLimit"]=json!(256);
            }
        }
        if matches!(name,"inspect_web_app"|"browser_debug_context"){
            let layout=page.send("Page.getLayoutMetrics",json!({})).await?;
            result["viewport"]=layout["cssLayoutViewport"].clone();
            result["contentSize"]=layout["cssContentSize"].clone();
        }
        if name=="inspect_web_app"{
            let ax=page.send("Accessibility.getFullAXTree",json!({"depth":5})).await?;
            let roles=ax["nodes"].as_array().ok_or_else(changed)?.iter().filter_map(|node|node["role"]["value"].as_str()).take(256).collect::<Vec<_>>();
            result["roles"]=json!(roles);
        }
        if matches!(name,"browser_debug_context"|"network_context"|"console_context"){
            let net=name!="console_context";
            let log=name!="network_context";
            if net{page.send("Network.enable",json!({})).await?;}
            if log{page.send("Runtime.enable",json!({})).await?;}
            // Only count new events following the enable acknowledgements.
            let mut counts=json!({"errors":0,"warnings":0,"consoleMessages":0,"responses":0,"httpErrors":0,"failedRequests":0});
            let end=tokio::time::Instant::now()+Duration::from_secs(1);
            let mut total=0;
            while let Ok(frame)=tokio::time::timeout_at(end,page.next()).await{
                count(&mut counts,&frame?);
                total+=1;
                if total>=2048{return Err(RuntimeError::Unavailable)}
            }
            result["sampleMs"]=json!(1000);
            if net{result["network"]=json!({"responses":counts["responses"],"httpErrors":counts["httpErrors"],"failed":counts["failedRequests"]})}
            if log{result["console"]=json!({"messages":counts["consoleMessages"],"warnings":counts["warnings"],"errors":counts["errors"]})}
        }
        page.confirm(expected).await?;
        Ok(result)
    }).await.map_err(|_|RuntimeError::Unavailable)?
}

fn elements(node: &Value, depth: usize, out: &mut Vec<Value>) {
    if out.len() >= 256 || depth > 6 {
        return;
    }
    if node["nodeType"] == 1 {
        out.push(json!({"tag":node["nodeName"],"depth":depth,"childCount":node["childNodeCount"]}));
    }
    if let Some(children) = node["children"].as_array() {
        for child in children {
            elements(child, depth + 1, out)
        }
    }
}
fn count(values: &mut Value, frame: &Value) {
    let mut inc = |key: &str| {
        values[key] = json!(values[key].as_u64().unwrap_or_default() + 1);
    };
    match frame["method"].as_str() {
        Some("Network.responseReceived") => {
            inc("responses");
            if frame["params"]["response"]["status"]
                .as_f64()
                .unwrap_or_default()
                >= 400.
            {
                inc("httpErrors")
            }
        }
        Some("Network.loadingFailed") => inc("failedRequests"),
        Some("Runtime.exceptionThrown") => inc("errors"),
        Some("Runtime.consoleAPICalled") => {
            inc("consoleMessages");
            match frame["params"]["type"].as_str() {
                Some("error" | "assert") => inc("errors"),
                Some("warning") => inc("warnings"),
                _ => (),
            }
        }
        _ => (),
    }
}

async fn pages(port: u16) -> Result<Vec<Value>> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| RuntimeError::Unavailable)?;
    let mut reply = client
        .get(format!("http://127.0.0.1:{port}/json/list"))
        .send()
        .await
        .map_err(|_| RuntimeError::Unavailable)?;
    if !reply.status().is_success() {
        return Err(changed());
    }
    let mut data = Vec::new();
    while let Some(chunk) = reply.chunk().await.map_err(|_| changed())? {
        if data.len() + chunk.len() > 512 * 1024 {
            return Err(changed());
        }
        data.extend_from_slice(&chunk);
    }
    let targets: Vec<Value> = serde_json::from_slice(&data).map_err(|_| changed())?;
    Ok(targets
        .iter()
        .filter(|t| t["type"] == "page")
        .filter_map(|t| {
            let id = t["id"].as_str().filter(|id| valid_id(id))?;
            let site = origin(t["url"].as_str()?)?;
            Some(json!({"tab_id":id,"origin":site}))
        })
        .take(128)
        .collect())
}
struct Page {
    socket: WebSocketStream<TcpStream>,
    seq: u64,
}
impl Page {
    async fn connect(port: u16, tab: &str) -> Result<Self> {
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
        let url = format!("ws://127.0.0.1:{port}/devtools/page/{tab}");
        let limit = Some(2 * 1024 * 1024);
        let config = WebSocketConfig::default()
            .max_message_size(limit)
            .max_frame_size(limit);
        let (socket, _) = client_async_with_config(url, stream, Some(config))
            .await
            .map_err(|_| changed())?;
        Ok(Self { socket, seq: 0 })
    }
    async fn next(&mut self) -> Result<Value> {
        let frame = self
            .socket
            .next()
            .await
            .ok_or_else(changed)?
            .map_err(|_| changed())?;
        serde_json::from_str(frame.to_text().map_err(|_| changed())?).map_err(|_| changed())
    }
    async fn send(&mut self, method: &str, params: Value) -> Result<Value> {
        self.seq += 1;
        let msg = json!({"id":self.seq,"method":method,"params":params});
        self.socket
            .send(Message::Text(msg.to_string().into()))
            .await
            .map_err(|_| changed())?;
        for _ in 0..2048 {
            let mut frame = self.next().await?;
            if frame["id"] == self.seq {
                return frame
                    .as_object_mut()
                    .and_then(|map| map.remove("result"))
                    .ok_or_else(changed);
            }
        }
        Err(changed())
    }
    async fn confirm(&mut self, expected: &str) -> Result<()> {
        let data = self.send("Page.getFrameTree", json!({})).await?;
        if data["frameTree"]["frame"]["url"]
            .as_str()
            .and_then(origin)
            .as_deref()
            != Some(expected)
        {
            return Err(changed());
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dom_cdp_schema_keeps_legacy_client_inputs_while_workspace_is_optional() {
        let schema = &tools()[0].input_schema;
        let properties = &schema["properties"];
        assert!(properties.get("workspaceId").is_some());
        assert!(
            !schema["required"]
                .as_array()
                .is_some_and(|required| required.iter().any(|field| field == "workspaceId"))
        );
        for field in [
            "action",
            "parameters",
            "tab_id",
            "approval",
            "dry_run",
            "request_id",
        ] {
            assert!(
                properties.get(field).is_some(),
                "missing compatibility field {field}"
            );
        }
        let legacy =
            serde_json::from_value::<Inspect>(json!({"action":"list_tabs","dry_run":false}));
        assert!(legacy.is_ok());
    }

    #[test]
    fn structured_results_omit_attributes_values_and_bodies() {
        let mut nodes = Vec::new();
        elements(
            &json!({"nodeType":1,"nodeName":"INPUT","attributes":["value","private"]}),
            1,
            &mut nodes,
        );
        assert_eq!(nodes.len(), 1);
        assert!(!json!(nodes).to_string().contains("private"));
        let mut counts = json!({});
        count(
            &mut counts,
            &json!({"method":"Network.responseReceived","params":{"response":{"status":404,"body":"private"}}}),
        );
        assert_eq!(counts, json!({"responses":1,"httpErrors":1}));
        assert_eq!(
            origin("https://example.org/q?name=private").as_deref(),
            Some("https://example.org")
        );
        assert!(!valid_id("../other"));
    }
}
