//! One-time migration of the Windows Electron Remote MCP settings.
//! Legacy grants were not bound to their public resource. Never promote
//! those grants into the origin-bound native OAuth database.
use super::{AUTOSTART, DESIRED, GATEWAY_PORT, ORIGIN, TRANSPORT, normalize_origin, token_path};
use crate::{
    Result, RuntimeError,
    store::{Store, setting_from, write_setting},
    windows_secrets::{Purpose, import_legacy, seal, unseal},
};
use serde_json::Value;
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};
use zeroize::Zeroizing;

const MIGRATION: &str = "native_remote_mcp_legacy_import";
const MAX_ENVELOPE: u64 = 128 * 1024;

fn read_legacy(source: &Path, name: &str) -> Result<Option<Zeroizing<String>>> {
    let path = source.join("remote-mcp").join(name);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !crate::profiles::is_regular(&metadata)
        || metadata.len() > MAX_ENVELOPE
        || !dunce::canonicalize(&path)?.starts_with(source)
    {
        return Err(RuntimeError::Conflict(
            "Legacy Remote MCP secret file is invalid".to_owned(),
        ));
    }
    let mut envelope = Zeroizing::new(String::new());
    fs::File::open(path)?
        .take(MAX_ENVELOPE + 1)
        .read_to_string(&mut envelope)?;
    if envelope.len() as u64 != metadata.len() {
        return Err(RuntimeError::Unavailable);
    }
    let protected = if envelope.starts_with("lnwjud-dpapi:v1:") {
        envelope
    } else {
        Zeroizing::new(
            import_legacy(source, Purpose::TunnelApiKey, &envelope)?
                .ok_or(RuntimeError::Unavailable)?,
        )
    };
    Ok(Some(unseal(Purpose::TunnelApiKey, &protected)?))
}

fn parse_config(raw: &str) -> Result<Vec<(&'static str, String)>> {
    let value: Value = serde_json::from_str(raw)
        .map_err(|_| RuntimeError::Conflict("Legacy Remote MCP settings are invalid".to_owned()))?;
    if !matches!(value["schemaVersion"].as_u64(), Some(1 | 2 | 3)) {
        return Err(RuntimeError::Conflict(
            "Legacy Remote MCP settings version is unsupported".to_owned(),
        ));
    }
    let desired = value["desiredRunning"]
        .as_bool()
        .ok_or(RuntimeError::Unavailable)?;
    let transport = value["transport"]
        .as_str()
        .filter(|s| matches!(*s, "ngrok" | "cloudflare" | "custom" | "local"))
        .unwrap_or("ngrok");
    let mut settings = vec![
        (TRANSPORT, transport.to_owned()),
        (DESIRED, desired.to_string()),
    ];
    let legacy = value["configuredPublicOrigin"].as_str();
    let ngrok = value["configuredNgrokOrigin"]
        .as_str()
        .or(legacy.filter(|_| matches!(transport, "ngrok" | "local")));
    let external = value["configuredExternalOrigin"]
        .as_str()
        .or(legacy.filter(|_| matches!(transport, "cloudflare" | "custom" | "local")));
    for (key, origin) in [
        (super::NGROK_ORIGIN, ngrok),
        (super::EXTERNAL_ORIGIN, external),
    ] {
        if let Some(origin) = origin.and_then(|s| normalize_origin(s).ok().flatten()) {
            settings.push((key, origin.clone()));
            if (key == super::NGROK_ORIGIN && transport == "ngrok")
                || (key == super::EXTERNAL_ORIGIN && matches!(transport, "cloudflare" | "custom"))
            {
                settings.push((ORIGIN, origin));
            }
        }
    }
    if let Some(port) = value["externalGatewayPort"]
        .as_u64()
        .filter(|n| (1..=65535).contains(n))
    {
        settings.push((GATEWAY_PORT, port.to_string()));
    }
    Ok(settings)
}

pub(super) fn migrate(store: &Store) -> Result<bool> {
    if store.setting(MIGRATION)?.is_some() {
        return Ok(false);
    }
    let Some(source) = crate::profiles::prepared_source(store.profile_dir())? else {
        return Ok(false);
    };
    if !dunce::canonicalize(&source).is_ok_and(|path| path == source && path.is_dir()) {
        return Err(RuntimeError::Conflict(
            "Legacy Remote MCP profile cannot be verified".to_owned(),
        ));
    }
    migrate_from(store, &source)
}

fn migrate_from(store: &Store, source: &Path) -> Result<bool> {
    if store.setting(MIGRATION)?.is_some() {
        return Ok(false);
    }
    // Existing native choices always win. This also prevents restoring an
    // explicit stop or cleared domain from the old Electron profile.
    let already_configured = [
        TRANSPORT,
        ORIGIN,
        DESIRED,
        AUTOSTART,
        GATEWAY_PORT,
        super::NGROK_ORIGIN,
        super::EXTERNAL_ORIGIN,
    ]
    .iter()
    .try_fold(false, |found, key| -> Result<bool> {
        Ok(found || store.setting(key)?.is_some())
    })?;
    let config = if already_configured {
        None
    } else {
        read_legacy(source, "oauth-state.secret")?
    };
    let settings = config
        .as_deref()
        .map(|raw| parse_config(raw))
        .transpose()?
        .unwrap_or_default();
    let path = token_path(store);
    let mut migrated_token = false;
    if !path.exists() {
        if let Some(token) = read_legacy(source, "ngrok-authtoken.secret")? {
            let token = token.trim();
            if token.len() < 16 || token.chars().any(char::is_whitespace) {
                return Err(RuntimeError::Conflict(
                    "Legacy ngrok authtoken is invalid".to_owned(),
                ));
            }
            let directory = path.parent().ok_or(RuntimeError::Unavailable)?;
            fs::create_dir_all(directory)?;
            let sealed = seal(Purpose::RemoteMcpAuthtoken, token)?;
            let mut staged = tempfile::NamedTempFile::new_in(directory)?;
            staged.write_all(sealed.as_bytes())?;
            staged.as_file().sync_all()?;
            staged
                .persist_noclobber(&path)
                .map_err(|error| error.error)?;
            migrated_token = true;
        }
    }
    let mut connection = store.connection()?;
    let transaction = connection.transaction()?;
    for (key, value) in &settings {
        if setting_from(&transaction, key)?.is_none() {
            write_setting(&transaction, key, value)?;
        }
    }
    write_setting(&transaction, MIGRATION, "complete")?;
    transaction.commit()?;
    Ok(migrated_token || !settings.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn migration_keeps_native_choices_and_never_restores_unbound_legacy_grants() -> Result<()> {
        let source = tempfile::tempdir()?;
        let legacy = dunce::canonicalize(source.path())?;
        let directory = legacy.join("remote-mcp");
        fs::create_dir(&directory)?;
        let profile = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let state = json!({
            "schemaVersion": 3, "transport": "ngrok", "desiredRunning": true,
            "configuredNgrokOrigin": "https://example.invalid",
            "configuredExternalOrigin": "https://proxy.example.invalid",
            "externalGatewayPort": 41234, "refreshGrants": [{"refreshToken":"fixture-legacy-secret"}]
        });
        let protected = seal(Purpose::TunnelApiKey, &state.to_string())?;
        fs::write(directory.join("oauth-state.secret"), &protected)?;
        let token = seal(Purpose::TunnelApiKey, "fixture-ngrok-secret-for-migration")?;
        fs::write(directory.join("ngrok-authtoken.secret"), &token)?;
        assert!(migrate_from(&store, &legacy)?);
        assert_eq!(store.setting(TRANSPORT)?.as_deref(), Some("ngrok"));
        assert_eq!(store.setting(DESIRED)?.as_deref(), Some("true"));
        assert_eq!(
            store.setting(super::super::NGROK_ORIGIN)?.as_deref(),
            Some("https://example.invalid")
        );
        assert_eq!(
            store.setting(super::super::EXTERNAL_ORIGIN)?.as_deref(),
            Some("https://proxy.example.invalid")
        );
        assert_eq!(store.setting(GATEWAY_PORT)?.as_deref(), Some("41234"));
        let native = fs::read_to_string(token_path(&store))?;
        assert_eq!(
            &*unseal(Purpose::RemoteMcpAuthtoken, &native)?,
            "fixture-ngrok-secret-for-migration"
        );
        assert!(
            !store
                .profile_dir()
                .join("remote-mcp/native-oauth.sqlite")
                .exists()
        );
        assert_eq!(
            fs::read_to_string(directory.join("oauth-state.secret"))?,
            protected
        );
        write_setting(&*store.connection()?, DESIRED, "false")?;
        assert!(!migrate_from(&store, &legacy)?);
        assert_eq!(store.setting(DESIRED)?.as_deref(), Some("false"));
        let other = tempfile::tempdir()?;
        let store = Store::open(other.path())?;
        write_setting(&*store.connection()?, DESIRED, "false")?;
        assert!(migrate_from(&store, &legacy)?);
        assert_eq!(store.setting(DESIRED)?.as_deref(), Some("false"));
        assert!(store.setting(ORIGIN)?.is_none());
        Ok(())
    }
}
