//! Runtime key storage uses the current user's OS credential service.

use std::path::Path;

use zeroize::Zeroizing;

use crate::{Result, RuntimeError, store::Store, tunnel_process::valid_key};

pub(crate) const ID: &str = "tunnel_identity_id";
const KEY: &str = "native_openai_tunnel_key";
#[cfg(unix)]
use crate::unix_vault::Vault;

pub(crate) async fn save(store: &Store, id: &str, key: Zeroizing<String>) -> Result<()> {
    replace_key(store, Some(id), key).await
}

pub(crate) async fn save_key_only(store: &Store, key: Zeroizing<String>) -> Result<()> {
    replace_key(store, None, key).await
}

async fn replace_key(store: &Store, id: Option<&str>, key: Zeroizing<String>) -> Result<()> {
    if !valid_key(&key) {
        return Err(RuntimeError::Input(
            "Enter a valid OpenAI tunnel runtime key".to_owned(),
        ));
    }
    let previous = store.setting(KEY)?;
    let locator = save_key(key).await?;
    let persisted = (|| {
        let mut database = store.connection()?;
        let tx = database.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
            (KEY, &locator),
        )?;
        if let Some(id) = id {
            tx.execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
                (ID, id),
            )?;
        }
        tx.commit()?;
        Ok(())
    })();
    if persisted.is_err() {
        forget(&locator).await;
    } else if let Some(previous) = previous {
        forget(&previous).await;
    }
    persisted
}

pub(crate) fn has_saved(store: &Store, profile: &Path) -> Result<bool> {
    if store.setting(KEY)?.is_some_and(|value| !value.is_empty()) {
        return Ok(true);
    }
    legacy_credential_exists(profile)
}

pub(crate) async fn load(store: &Store, profile: &Path) -> Result<Zeroizing<String>> {
    if let Some(locator) = store.setting(KEY)? {
        return load_key(&locator).await;
    }
    if let Some(key) = legacy_key(profile)? {
        return Ok(key);
    }
    std::env::var("LNWJUD_OPENAI_TUNNEL_RUNTIME_KEY")
        .ok()
        .filter(|key| valid_key(key))
        .map(Zeroizing::new)
        .ok_or_else(|| RuntimeError::NotFound("Add an OpenAI tunnel runtime key".to_owned()))
}

#[cfg(windows)]
async fn save_key(key: Zeroizing<String>) -> Result<String> {
    crate::windows_secrets::seal(crate::windows_secrets::Purpose::TunnelApiKey, &key)
}

#[cfg(windows)]
async fn load_key(locator: &str) -> Result<Zeroizing<String>> {
    crate::windows_secrets::unseal(crate::windows_secrets::Purpose::TunnelApiKey, locator)
}

#[cfg(windows)]
async fn forget(_locator: &str) {}

#[cfg(windows)]
fn legacy_key(profile: &Path) -> Result<Option<Zeroizing<String>>> {
    use crate::windows_secrets::{Purpose, unseal};
    use std::{
        fs::{self, File},
        io::{self, Read},
    };

    let path = profile.join("tunnel-client").join("lnwjud.runtime.secret");
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    const LIMIT: u64 = 64 * 1024;
    if !crate::profiles::is_regular(&metadata) || metadata.len() > LIMIT {
        return Err(credential_unavailable());
    }
    let mut value = String::new();
    File::open(path)?
        .take(LIMIT + 1)
        .read_to_string(&mut value)?;
    if value.len() as u64 > LIMIT {
        return Err(credential_unavailable());
    }
    unseal(Purpose::TunnelApiKey, &value).map(Some)
}

#[cfg(windows)]
fn legacy_credential_exists(profile: &Path) -> Result<bool> {
    let file = profile.join("tunnel-client").join("lnwjud.runtime.secret");
    match std::fs::symlink_metadata(file) {
        Ok(info) => Ok(crate::profiles::is_regular(&info) && (1..=64 * 1024).contains(&info.len())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[cfg(unix)]
fn legacy_key(_profile: &Path) -> Result<Option<Zeroizing<String>>> {
    Ok(None)
}

#[cfg(unix)]
fn legacy_credential_exists(_profile: &Path) -> Result<bool> {
    Ok(false)
}

#[cfg(unix)]
async fn save_key(key: Zeroizing<String>) -> Result<String> {
    Vault::Tunnel.save(key).await
}

#[cfg(unix)]
async fn load_key(locator: &str) -> Result<Zeroizing<String>> {
    let key = Vault::Tunnel.load(locator).await?;
    if !valid_key(&key) {
        return Err(RuntimeError::Unavailable);
    }
    Ok(key)
}

#[cfg(unix)]
async fn forget(locator: &str) {
    Vault::Tunnel.forget(locator).await;
}

#[cfg(windows)]
fn credential_unavailable() -> RuntimeError {
    RuntimeError::Unavailable
}
