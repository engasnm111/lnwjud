use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{Result, RuntimeError, store::Store};

pub(crate) const TOKEN_SETTING: &str = "watcher_access_token_v1";
const OLD_TOKEN_SETTING: &str = "watcher_access_token";
const INSTANCE_SETTING: &str = "watcher_instance_id_v1";

pub(super) fn recorded_token(store: &Store) -> Result<Option<Zeroizing<String>>> {
    if let Some(token) = store.setting(TOKEN_SETTING)?.map(Zeroizing::new)
        && !token.trim().is_empty()
    {
        return Ok(Some(token));
    }
    Ok(store
        .setting(OLD_TOKEN_SETTING)?
        .map(Zeroizing::new)
        .filter(|token| !token.trim().is_empty()))
}

pub(super) fn instance(store: &Store) -> Result<String> {
    if let Some(id) = store.setting(INSTANCE_SETTING)?
        && !id.is_empty()
        && id.len() <= 128
        && id.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return Ok(id);
    }
    let id = Uuid::new_v4().to_string();
    store.connection()?.execute(
        "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
        (INSTANCE_SETTING, &id),
    )?;
    Ok(id)
}

pub(super) async fn open(store: &Store, renew: bool) -> Result<Zeroizing<String>> {
    let previous = recorded_token(store)?;
    if let Some(recorded) = &previous
        && !renew
    {
        let (token, migrated) = unlock(store, recorded).await?;
        if !valid(&token) {
            return Err(RuntimeError::Unavailable);
        }
        if let Some(locator) = migrated {
            persist(store, &locator, None).await?;
        }
        return Ok(token);
    }
    let token = Zeroizing::new(format!(
        "{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    ));
    let locator = protect(&token).await?;
    persist(store, &locator, previous.as_deref().map(String::as_str)).await?;
    Ok(token)
}

async fn persist(store: &Store, locator: &str, retired: Option<&str>) -> Result<()> {
    let saved = (|| -> Result<()> {
        store.connection()?.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
            (TOKEN_SETTING, locator),
        )?;
        Ok(())
    })();
    if saved.is_err() {
        forget(locator).await;
    } else if let Some(previous) = retired {
        forget(previous).await;
    }
    saved
}

pub(super) fn valid(token: &str) -> bool {
    (32..=512).contains(&token.len()) && token.bytes().all(|byte| byte.is_ascii_graphic())
}

fn legacy_plain(value: &str) -> bool {
    valid(value)
        && ![
            "safe:",
            "dpapi:",
            "lnwjud-secret:",
            "lnwjud-dpapi:",
            "key-v1:",
        ]
        .iter()
        .any(|prefix| value.starts_with(prefix))
}

#[cfg(windows)]
async fn protect(token: &str) -> Result<String> {
    crate::windows_secrets::seal(crate::windows_secrets::Purpose::WatcherAccessToken, token)
}

#[cfg(windows)]
async fn forget(_locator: &str) {}

#[cfg(windows)]
async fn unlock(store: &Store, recorded: &str) -> Result<(Zeroizing<String>, Option<String>)> {
    use crate::windows_secrets::{Purpose::WatcherAccessToken, import_legacy, unseal};
    let recorded = recorded.trim();
    if recorded.starts_with("lnwjud-dpapi:v1:") {
        return Ok((unseal(WatcherAccessToken, recorded)?, None));
    }
    if legacy_plain(recorded) {
        return Ok((
            Zeroizing::new(recorded.to_owned()),
            Some(protect(recorded).await?),
        ));
    }
    let data = store.profile_dir();
    let paths = legacy_sources(data)?;
    let locator = paths
        .iter()
        .find_map(|path| {
            import_legacy(path, WatcherAccessToken, recorded)
                .ok()
                .flatten()
        })
        .ok_or(RuntimeError::Unavailable)?;
    Ok((unseal(WatcherAccessToken, &locator)?, Some(locator)))
}

#[cfg(windows)]
fn legacy_sources(data: &std::path::Path) -> Result<Vec<std::path::PathBuf>> {
    let mut paths = vec![data.to_owned()];
    let Some(source) = crate::profiles::prepared_source(data)? else {
        return Ok(paths);
    };
    let generation = data.parent().ok_or(RuntimeError::Unavailable)?;
    let backup = generation.join("legacy-backup");
    if dunce::canonicalize(&backup).is_ok_and(|path| path == backup && path.is_dir()) {
        paths.insert(0, backup);
    }
    if dunce::canonicalize(&source).is_ok_and(|path| path == source && path.is_dir()) {
        paths.push(source);
    }
    Ok(paths)
}

#[cfg(unix)]
async fn protect(token: &str) -> Result<String> {
    crate::unix_vault::Vault::Watcher
        .save(Zeroizing::new(token.to_owned()))
        .await
}

#[cfg(unix)]
async fn forget(locator: &str) {
    crate::unix_vault::Vault::Watcher.forget(locator).await;
}

#[cfg(unix)]
async fn unlock(_store: &Store, recorded: &str) -> Result<(Zeroizing<String>, Option<String>)> {
    use crate::unix_vault::Vault;
    let recorded = recorded.trim();
    if Vault::has_locator(recorded) {
        return Ok((Vault::Watcher.load(recorded).await?, None));
    }
    if legacy_plain(recorded) {
        return Ok((
            Zeroizing::new(recorded.to_owned()),
            Some(protect(recorded).await?),
        ));
    }
    Err(RuntimeError::Unavailable)
}
