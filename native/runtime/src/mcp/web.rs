//! One bounded public HTTPS read. Pin the checked DNS answer through TLS
//! and never forward application credentials or follow a redirect.
use super::{McpHost, ToolContract, decode_tool, policy::Permission, schema_tool};
use crate::{Result, RuntimeError, file_edit, store};
use reqwest::{Client, Url, redirect::Policy};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{net::Ipv4Addr, time::Duration};

#[derive(Deserialize, JsonSchema, Default, PartialEq)]
#[serde(rename_all = "UPPERCASE")]
enum Method {
    #[default]
    Get,
    Head,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    workspace_id: String,
    url: String,
    #[serde(default)]
    method: Method,
    #[serde(alias = "max_bytes")]
    max_bytes: Option<usize>,
    approval_id: Option<String>,
}
pub(super) fn tools() -> [ToolContract; 1] {
    [schema_tool::<Request>(
        "web_fetch",
        "Read a public HTTPS URL using GET or HEAD after approval. Returns status, content type and bounded text. Does not follow redirects or send credentials.",
    )]
}
pub(super) fn permission(name: &str) -> Option<Permission> {
    (name == "web_fetch").then_some(Permission::Read)
}
fn invalid() -> RuntimeError {
    RuntimeError::Input(
        "Use a public HTTPS domain on port 443 without credentials or a fragment".into(),
    )
}

fn address(input: &str) -> Result<Url> {
    if input.len() > 2048 || input.chars().any(|c| c.is_control() || c == '\\') {
        return Err(invalid());
    }
    let url = Url::parse(input).map_err(|_| invalid())?;
    let domain = url.domain().ok_or_else(invalid)?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || !domain.contains('.')
        || domain.ends_with('.')
        || domain.ends_with(".localhost")
        || domain.ends_with(".local")
    {
        return Err(invalid());
    }
    Ok(url)
}
fn public(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_documentation()
        || a == 0
        || a >= 224
        || (a == 100 && (64..128).contains(&b))
        || (a == 198 && matches!(b, 18 | 19))
        || (a == 192 && ((b == 0 && c == 0) || (b == 88 && c == 99))))
}
pub(super) fn invoke(host: &McpHost, name: &str, args: Map<String, Value>) -> Result<Value> {
    let req: Request = decode_tool(name, args)?;
    host.check_workspace(Some(&req.workspace_id))?;
    let url = address(&req.url)?;
    let limit = req.max_bytes.unwrap_or(64 * 1024);
    if !(1..=256 * 1024).contains(&limit) {
        return Err(RuntimeError::Input(
            "Use maxBytes between 1 and 262144".into(),
        ));
    }
    let verb = if req.method == Method::Head {
        "HEAD"
    } else {
        "GET"
    };
    if !store::full_bypass_enabled(&*host.store.connection()?, host.actor)? {
        let target = format!("{verb} {url}");
        let digest = hex::encode(Sha256::digest(format!("{target}\n{limit}")));
        file_edit::authorize_action(
            &host.store,
            &req.workspace_id,
            host.actor,
            name,
            &target,
            &digest,
            req.approval_id.as_deref(),
        )?;
    }
    tokio::runtime::Handle::current().block_on(async {
        tokio::time::timeout(Duration::from_secs(15), fetch(url, req.method, limit))
            .await
            .map_err(|_| RuntimeError::Unavailable)?
    })
}

async fn fetch(url: Url, method: Method, limit: usize) -> Result<Value> {
    let domain = url.domain().ok_or_else(invalid)?;
    let target = tokio::net::lookup_host((domain, 443))
        .await
        .map_err(|_| RuntimeError::Unavailable)?
        .find(|addr| matches!(addr.ip(),std::net::IpAddr::V4(ip) if public(ip)))
        .ok_or_else(invalid)?;
    let client = Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(Policy::none())
        .resolve(domain, target)
        .build()
        .map_err(|_| RuntimeError::Unavailable)?;
    let request = if method == Method::Head {
        client.head(url)
    } else {
        client.get(url)
    };
    let mut response = request
        .send()
        .await
        .map_err(|_| RuntimeError::Unavailable)?;
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let mut body = Vec::new();
    let mut truncated = false;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| RuntimeError::Unavailable)?
    {
        let count = chunk.len().min(limit - body.len());
        body.extend_from_slice(&chunk[..count]);
        if count < chunk.len() {
            truncated = true;
            break;
        }
    }
    let mut result = json!({"status":response.status().as_u16(),"contentType":content_type,"truncated":truncated,"bytes":body.len(),"untrustedContent":true});
    if let Ok(text) = std::str::from_utf8(&body) {
        result["text"] = json!(text)
    } else {
        use base64::Engine;
        result["base64"] = json!(base64::engine::general_purpose::STANDARD.encode(&body));
    }
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_public_dns_destinations() {
        for url in [
            "http://example.org",
            "https://[::1]/",
            "https://127.1/",
            "https://0x7f000001/",
            "https://user@example.org",
            "https://example.org:8443/",
        ] {
            assert!(address(url).is_err(), "{url}")
        }
        assert!(address("https://example.org/path").is_ok());
        for ip in [
            "127.0.0.1",
            "100.64.10.1",
            "169.254.169.254",
            "172.16.5.1",
            "192.168.1.1",
            "192.0.2.15",
            "198.19.2.3",
            "224.0.0.1",
            "255.255.255.255",
        ] {
            assert!(!public(ip.parse().unwrap()), "{ip}")
        }
        assert!(public("1.1.1.1".parse().unwrap()));
    }
}
