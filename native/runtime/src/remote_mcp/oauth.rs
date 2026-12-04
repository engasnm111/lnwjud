//! Durable, origin-bound OAuth grants. Bearer tokens, refresh tokens, codes
//! and client secrets are persisted only as SHA-256 digests.
use crate::{Result, RuntimeError};
use aws_lc_rs::rand;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path, sync::Mutex};
use subtle::ConstantTimeEq;

const MAX_STATE_BYTES: usize = 2 * 1024 * 1024;
const ACCESS_TTL: i64 = 8 * 60 * 60;
const REFRESH_TTL: i64 = 30 * 24 * 60 * 60;

#[derive(Clone, Serialize, Deserialize)]
struct Client {
    redirects: Vec<String>,
    name: Option<String>,
    secret_hash: Option<String>,
    trusted: bool,
    created: i64,
}
#[derive(Serialize, Deserialize)]
struct Code {
    client: String,
    redirect: String,
    challenge: String,
    expires: i64,
}
#[derive(Serialize, Deserialize)]
struct Grant {
    client: String,
    expires: i64,
}
#[derive(Default, Serialize, Deserialize)]
struct State {
    clients: BTreeMap<String, Client>,
    codes: BTreeMap<String, Code>,
    access: BTreeMap<String, Grant>,
    refresh: BTreeMap<String, Grant>,
}
impl State {
    fn prune(&mut self, now: i64) {
        self.clients
            .retain(|_, c| c.trusted || c.created.saturating_add(600) > now);
        self.codes.retain(|_, c| {
            c.expires > now && self.clients.get(&c.client).is_some_and(|c| c.trusted)
        });
        self.access.retain(|_, g| {
            g.expires > now && self.clients.get(&g.client).is_some_and(|c| c.trusted)
        });
        self.refresh.retain(|_, g| {
            g.expires > now && self.clients.get(&g.client).is_some_and(|c| c.trusted)
        });
    }
}

pub(super) struct OAuthStore {
    db: Mutex<Connection>,
}
#[derive(Clone)]
pub(super) struct Authorization {
    client: String,
    pub(super) redirect: String,
    state: String,
    challenge: String,
    pub(super) name: Option<String>,
}
fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}
pub(super) fn token() -> Result<String> {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes).map_err(|_| RuntimeError::Unavailable)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}
fn hash(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}
fn valid_token(s: &str) -> bool {
    s.len() == 43
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}
fn error(s: &str) -> RuntimeError {
    RuntimeError::Input(s.to_owned())
}
fn denied(s: &str) -> RuntimeError {
    RuntimeError::Denied(s.to_owned())
}
fn limit() -> RuntimeError {
    RuntimeError::Limit("OAuth capacity exhausted; retry after expiry".to_owned())
}

impl OAuthStore {
    pub(super) fn open(profile: &Path) -> Result<Self> {
        let dir = profile.join("remote-mcp");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("native-oauth.sqlite");
        if let Ok(metadata) = std::fs::symlink_metadata(&path) {
            if !crate::profiles::is_regular(&metadata) {
                return Err(RuntimeError::Unavailable);
            }
        }
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        db.pragma_update(None, "trusted_schema", "OFF")?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS oauth_origins (origin TEXT PRIMARY KEY NOT NULL, state_json TEXT NOT NULL);")?;
        Ok(Self { db: Mutex::new(db) })
    }
    fn load(db: &Connection, origin: &str) -> Result<State> {
        let saved: Option<String> = db
            .query_row(
                "SELECT state_json FROM oauth_origins WHERE origin=?1",
                [origin],
                |r| r.get(0),
            )
            .optional()?;
        match saved {
            Some(s) if s.len() <= MAX_STATE_BYTES => {
                serde_json::from_str(&s).map_err(|_| RuntimeError::Unavailable)
            }
            Some(_) => Err(RuntimeError::Unavailable),
            None => Ok(State::default()),
        }
    }
    fn change<T>(
        &self,
        origin: &str,
        operation: impl FnOnce(&mut State, i64) -> Result<T>,
    ) -> Result<T> {
        let mut db = self.db.lock().map_err(|_| RuntimeError::Unavailable)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut state = Self::load(&tx, origin)?;
        let at = now();
        state.prune(at);
        let result = operation(&mut state, at)?;
        let encoded = serde_json::to_string(&state).map_err(|_| RuntimeError::Unavailable)?;
        if encoded.len() > MAX_STATE_BYTES {
            return Err(limit());
        }
        tx.execute("INSERT INTO oauth_origins(origin,state_json) VALUES (?1,?2) ON CONFLICT(origin) DO UPDATE SET state_json=excluded.state_json", params![origin, encoded])?;
        tx.commit()?;
        Ok(result)
    }
    pub(super) fn reset(&self) -> Result<()> {
        self.db
            .lock()
            .map_err(|_| RuntimeError::Unavailable)?
            .execute("DELETE FROM oauth_origins", [])?;
        Ok(())
    }
    pub(super) fn register(&self, origin: &str, input: &Value) -> Result<Value> {
        let redirects: Vec<String> = serde_json::from_value(
            input
                .get("redirect_uris")
                .cloned()
                .ok_or_else(|| error("invalid_redirect_uri"))?,
        )
        .map_err(|_| error("invalid_redirect_uri"))?;
        if redirects.is_empty()
            || redirects.len() > 16
            || redirects.iter().any(|s| !safe_redirect(s))
        {
            return Err(error("invalid_redirect_uri"));
        }
        let method = input
            .get("token_endpoint_auth_method")
            .map(|v| v.as_str().unwrap_or(""))
            .unwrap_or("none");
        if !matches!(method, "none" | "client_secret_post")
            || !supported(
                input.get("grant_types"),
                &["authorization_code", "refresh_token"],
            )
            || !supported(input.get("response_types"), &["code"])
        {
            return Err(error("invalid_client_metadata"));
        }
        let name = input
            .get("client_name")
            .and_then(Value::as_str)
            .map(|s| s.chars().take(120).collect::<String>());
        let id = token()?;
        let secret = if method == "client_secret_post" {
            Some(token()?)
        } else {
            None
        };
        let client = Client {
            redirects: redirects.clone(),
            name: name.clone(),
            secret_hash: secret.as_deref().map(hash),
            trusted: false,
            created: now(),
        };
        self.change(origin, |state, at| {
            if state.clients.values().filter(|c| !c.trusted).count() >= 64 { return Err(limit()); }
            state.clients.insert(id.clone(), client);
            let mut result = json!({"client_id":id,"client_id_issued_at":at,"redirect_uris":redirects,"grant_types":["authorization_code","refresh_token"],"response_types":["code"],"token_endpoint_auth_method":method});
            if let Some(name) = name { result["client_name"] = json!(name); }
            if let Some(secret) = secret { result["client_secret"] = json!(secret); result["client_secret_expires_at"] = json!(0); }
            Ok(result)
        })
    }
    pub(super) fn authorization(
        &self,
        origin: &str,
        params: &BTreeMap<String, String>,
    ) -> Result<(Authorization, bool)> {
        let id = param(params, "client_id");
        let redirect = param(params, "redirect_uri");
        let challenge = param(params, "code_challenge");
        let state_value = param(params, "state");
        if param(params, "response_type") != "code"
            || param(params, "code_challenge_method") != "S256"
            || !valid_token(challenge)
            || state_value.len() > 2048
            || !resource_matches(origin, params)
            || !recognized_redirect(redirect)
        {
            return Err(error("invalid_request"));
        }
        self.change(origin, |state, at| {
            if !state.clients.contains_key(id) {
                if !(16..=256).contains(&id.len())
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                    || state_value.is_empty()
                    || param(params, "resource") != format!("{origin}/mcp")
                {
                    return Err(error("invalid_client"));
                }
                if state.clients.values().filter(|c| !c.trusted).count() >= 64 {
                    return Err(limit());
                }
                state.clients.insert(
                    id.to_owned(),
                    Client {
                        redirects: vec![redirect.to_owned()],
                        name: Some("ChatGPT (recovered registration)".to_owned()),
                        secret_hash: None,
                        trusted: false,
                        created: at,
                    },
                );
            }
            let client = state
                .clients
                .get(id)
                .ok_or_else(|| error("invalid_client"))?;
            if !client.redirects.iter().all(|uri| recognized_redirect(uri))
                || !client.redirects.iter().any(|uri| uri == redirect)
            {
                return Err(denied("access_denied"));
            }
            Ok((
                Authorization {
                    client: id.to_owned(),
                    redirect: redirect.to_owned(),
                    state: state_value.to_owned(),
                    challenge: challenge.to_owned(),
                    name: client.name.clone(),
                },
                client.trusted,
            ))
        })
    }
    pub(super) fn code(
        &self,
        origin: &str,
        auth: &Authorization,
        approved: bool,
    ) -> Result<String> {
        if !approved {
            return Err(denied("access_denied"));
        }
        self.change(origin, |state, at| {
            if state.codes.len() >= 128 {
                return Err(limit());
            }
            let trusted_count = state.clients.values().filter(|c| c.trusted).count();
            let client = state
                .clients
                .get_mut(&auth.client)
                .ok_or_else(|| error("invalid_client"))?;
            if !client.redirects.iter().any(|uri| uri == &auth.redirect)
                || !client.redirects.iter().all(|uri| recognized_redirect(uri))
            {
                return Err(denied("access_denied"));
            }
            if !client.trusted {
                if !approved {
                    return Err(denied("access_denied"));
                }
                if trusted_count >= 32 {
                    return Err(limit());
                }
                client.trusted = true;
            }
            let code = token()?;
            state.codes.insert(
                hash(&code),
                Code {
                    client: auth.client.clone(),
                    redirect: auth.redirect.clone(),
                    challenge: auth.challenge.clone(),
                    expires: at + 300,
                },
            );
            let mut callback =
                reqwest::Url::parse(&auth.redirect).map_err(|_| error("invalid_redirect_uri"))?;
            callback.query_pairs_mut().append_pair("code", &code);
            if !auth.state.is_empty() {
                callback.query_pairs_mut().append_pair("state", &auth.state);
            }
            Ok(callback.into())
        })
    }
    pub(super) fn exchange(
        &self,
        origin: &str,
        params: &BTreeMap<String, String>,
    ) -> Result<Value> {
        let id = param(params, "client_id");
        if !resource_matches(origin, params) {
            return Err(error("invalid_target"));
        }
        self.change(origin, |state, at| {
            let client = state.clients.get(id).filter(|c| c.trusted).ok_or_else(|| denied("invalid_client"))?;
            if let Some(secret_hash) = &client.secret_hash {
                if !bool::from(hash(param(params,"client_secret")).as_bytes().ct_eq(secret_hash.as_bytes())) { return Err(denied("invalid_client")); }
            } else if params.contains_key("client_secret") && !param(params,"client_secret").is_empty() { return Err(denied("invalid_client")); }
            match param(params,"grant_type") {
                "authorization_code" => {
                    let value = param(params,"code");
                    if !valid_token(value) { return Err(error("invalid_grant")); }
                    let key = hash(value);
                    let code = state.codes.get(&key).ok_or_else(|| error("invalid_grant"))?;
                    if code.client != id || code.redirect != param(params,"redirect_uri") || !verify_pkce(param(params,"code_verifier"),&code.challenge) { return Err(error("invalid_grant")); }
                    state.codes.remove(&key);
                }
                "refresh_token" => {
                    let value = param(params,"refresh_token");
                    if !valid_token(value) { return Err(error("invalid_grant")); }
                    let key = hash(value);
                    if !state.refresh.get(&key).is_some_and(|g| g.client == id) { return Err(error("invalid_grant")); }
                    state.refresh.remove(&key);
                }
                _ => return Err(error("unsupported_grant_type")),
            }
            if state.access.len() >= 256 || state.refresh.len() >= 128 { return Err(limit()); }
            let access = token()?;
            let refresh = token()?;
            state.access.insert(hash(&access),Grant{client:id.to_owned(),expires:at+ACCESS_TTL});
            state.refresh.insert(hash(&refresh),Grant{client:id.to_owned(),expires:at+REFRESH_TTL});
            Ok(json!({"access_token":access,"token_type":"Bearer","expires_in":ACCESS_TTL,"refresh_token":refresh}))
        })
    }
    pub(super) fn valid_access(&self, origin: &str, value: &str) -> bool {
        if !valid_token(value) {
            return false;
        }
        self.db
            .lock()
            .ok()
            .and_then(|db| Self::load(&db, origin).ok())
            .is_some_and(|s| {
                s.access.get(&hash(value)).is_some_and(|g| {
                    g.expires > now() && s.clients.get(&g.client).is_some_and(|c| c.trusted)
                })
            })
    }
    pub(super) fn connected(&self, origin: &str) -> bool {
        self.db
            .lock()
            .ok()
            .and_then(|db| Self::load(&db, origin).ok())
            .is_some_and(|s| s.clients.values().any(|c| c.trusted))
    }
}
pub(super) fn param<'a>(params: &'a BTreeMap<String, String>, name: &str) -> &'a str {
    params.get(name).map(String::as_str).unwrap_or("")
}
fn resource_matches(origin: &str, params: &BTreeMap<String, String>) -> bool {
    params
        .get("resource")
        .is_none_or(|s| s == &format!("{origin}/mcp"))
}
fn supported(value: Option<&Value>, allowed: &[&str]) -> bool {
    value.is_none_or(|v| {
        v.as_array().is_some_and(|a| {
            !a.is_empty()
                && a.iter()
                    .all(|v| v.as_str().is_some_and(|s| allowed.contains(&s)))
        })
    })
}
fn safe_redirect(s: &str) -> bool {
    s.len() <= 2048
        && reqwest::Url::parse(s).is_ok_and(|url| {
            url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
                && (url.scheme() == "https"
                    || (url.scheme() == "http"
                        && matches!(url.host_str(), Some("127.0.0.1" | "localhost"))))
        })
}
fn recognized_redirect(s: &str) -> bool {
    safe_redirect(s)
        && reqwest::Url::parse(s).is_ok_and(|url| {
            url.scheme() == "https"
                && url.host_str() == Some("chatgpt.com")
                && url.port().is_none()
                && url.query().is_none()
                && (matches!(
                    url.path(),
                    "/aip/oauth/callback" | "/connector_platform_oauth_redirect"
                ) || url
                    .path()
                    .strip_prefix("/connector/oauth/")
                    .is_some_and(|p| {
                        !p.is_empty()
                            && p.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                    }))
        })
}
fn verify_pkce(verifier: &str, challenge: &str) -> bool {
    (43..=128).contains(&verifier.len())
        && verifier
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
        && bool::from(
            URL_SAFE_NO_PAD
                .encode(Sha256::digest(verifier.as_bytes()))
                .as_bytes()
                .ct_eq(challenge.as_bytes()),
        )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn durable_grants_require_approval_and_reject_replay() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let origin = "https://gateway.example.invalid";
        let redirect = "https://chatgpt.com/connector/oauth/fixture";
        let store = OAuthStore::open(profile.path())?;
        let registration = store.register(
            origin,
            &json!({"redirect_uris":[redirect],"token_endpoint_auth_method":"client_secret_post"}),
        )?;
        let id = registration["client_id"].as_str().unwrap().to_owned();
        let secret = registration["client_secret"].as_str().unwrap().to_owned();
        let verifier = "v".repeat(43);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut auth_params = BTreeMap::from([
            ("client_id".into(), id.clone()),
            ("redirect_uri".into(), redirect.into()),
            ("response_type".into(), "code".into()),
            ("code_challenge_method".into(), "S256".into()),
            ("code_challenge".into(), challenge),
            ("resource".into(), format!("{origin}/mcp")),
        ]);
        let (auth, trusted) = store.authorization(origin, &auth_params)?;
        assert!(!trusted);
        assert!(store.code(origin, &auth, false).is_err());
        auth_params.insert(
            "redirect_uri".into(),
            "https://chatgpt.com.evil.invalid/aip/oauth/callback".into(),
        );
        assert!(store.authorization(origin, &auth_params).is_err());
        let callback = store.code(origin, &auth, true)?;
        let code = reqwest::Url::parse(&callback)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "code")
            .unwrap()
            .1
            .into_owned();
        let mut grant = BTreeMap::from([
            ("client_id".into(), id),
            ("client_secret".into(), secret.clone()),
            ("grant_type".into(), "authorization_code".into()),
            ("redirect_uri".into(), redirect.into()),
            ("code".into(), code.clone()),
            ("code_verifier".into(), "wrong".repeat(10)),
            ("resource".into(), format!("{origin}/mcp")),
        ]);
        assert!(store.exchange(origin, &grant).is_err());
        grant.insert("code_verifier".into(), verifier);
        let tokens = store.exchange(origin, &grant)?;
        assert!(store.exchange(origin, &grant).is_err());
        let access = tokens["access_token"].as_str().unwrap().to_owned();
        let refresh = tokens["refresh_token"].as_str().unwrap().to_owned();
        assert!(store.valid_access(origin, &access));
        assert!(!store.valid_access("https://other.example.invalid", &access));
        drop(store);
        let store = OAuthStore::open(profile.path())?;
        assert!(store.connected(origin));
        assert!(store.code(origin, &auth, false).is_err());
        assert!(store.valid_access(origin, &access));
        let stored: String = store.db.lock().unwrap().query_row(
            "SELECT state_json FROM oauth_origins WHERE origin=?1",
            [origin],
            |r| r.get(0),
        )?;
        for credential in [&access, &refresh, &secret, &code] {
            assert!(!stored.contains(credential));
        }
        grant.insert("grant_type".into(), "refresh_token".into());
        grant.insert("refresh_token".into(), refresh);
        grant.insert(
            "resource".into(),
            "https://other.example.invalid/mcp".into(),
        );
        assert!(store.exchange(origin, &grant).is_err());
        grant.insert("resource".into(), format!("{origin}/mcp"));
        let rotated = store.exchange(origin, &grant)?;
        assert!(store.exchange(origin, &grant).is_err());
        store.reset()?;
        assert!(!store.connected(origin));
        assert!(!store.valid_access(origin, &access));
        assert!(!store.valid_access(origin, rotated["access_token"].as_str().unwrap()));
        Ok(())
    }
}
