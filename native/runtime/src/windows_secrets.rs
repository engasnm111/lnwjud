//! Current-user DPAPI storage and compatibility with the Electron v10 envelope.

use std::{
    fs::File,
    io::Read,
    path::Path,
    ptr::{null, null_mut},
    slice,
};

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::OptionalExtension;
use serde::Deserialize;
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    },
};
use zeroize::{Zeroize, Zeroizing};

use crate::{Result, RuntimeError};

const MAX_SECRET: usize = 64 * 1024;
const LOCAL_STATE_LIMIT: u64 = 8 * 1024 * 1024;
const NATIVE_PREFIX: &str = "lnwjud-dpapi:v1:";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    CheckpointMasterKey,
    TunnelApiKey,
    WatcherAccessToken,
    GoalEventSigningKey,
    ProfileIpc,
    FileCheckpointKey,
    RemoteMcpAuthtoken,
}

impl Purpose {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::CheckpointMasterKey => "checkpoint_master_key",
            Self::TunnelApiKey => "tunnel_api_key",
            Self::WatcherAccessToken => "watcher_access_token",
            Self::GoalEventSigningKey => "goal_event_signing_key",
            Self::ProfileIpc => "profile_ipc",
            Self::FileCheckpointKey => "file_checkpoint_key",
            Self::RemoteMcpAuthtoken => "remote_mcp_authtoken",
        }
    }

    fn entropy(self) -> String {
        format!("lnwjud-native-secret:{}", self.name())
    }
}

pub fn seal(purpose: Purpose, plaintext: &str) -> Result<String> {
    check_plaintext(plaintext)?;
    let entropy = purpose.entropy();
    let bytes = transform(plaintext.as_bytes(), Some(entropy.as_bytes()), true)?;
    Ok(format!(
        "{NATIVE_PREFIX}{}",
        STANDARD.encode(bytes.as_slice())
    ))
}

pub fn unseal(purpose: Purpose, envelope: &str) -> Result<Zeroizing<String>> {
    let encoded = envelope
        .trim()
        .strip_prefix(NATIVE_PREFIX)
        .ok_or_else(invalid)?;
    let entropy = purpose.entropy();
    let plain = transform(&base64(encoded)?, Some(entropy.as_bytes()), false)?;
    plaintext(plain.as_slice())
}

pub fn import_legacy(profile: &Path, purpose: Purpose, envelope: &str) -> Result<Option<String>> {
    let envelope = envelope.trim();
    if envelope.len() > MAX_SECRET {
        return Err(invalid());
    }
    let plain = if let Some(data) = envelope.strip_prefix("safe:v1:") {
        let body: LegacyEnvelope = serde_json::from_slice(&base64(data)?).map_err(|_| invalid())?;
        if body.v != 1 || body.purpose != purpose.name() {
            return Err(invalid());
        }
        decrypt_electron(profile, &base64(&body.payload)?)?
    } else if let Some(data) = envelope.strip_prefix("lnwjud-secret:v3:windows-dpapi:") {
        let plaintext = decrypt_electron(profile, &base64(data)?)?;
        let decoded = Zeroizing::new(base64(plaintext.trim())?);
        match purpose {
            Purpose::CheckpointMasterKey => Zeroizing::new(STANDARD.encode(decoded.as_slice())),
            _ => self::plaintext(decoded.as_slice())?,
        }
    } else if let Some(data) = envelope.strip_prefix("dpapi:v2:") {
        let plain = transform(&base64(data)?, None, false)?;
        plaintext(plain.as_slice())?
    } else if let Some(data) = envelope.strip_prefix("dpapi:v1:").or_else(|| {
        (purpose == Purpose::TunnelApiKey && envelope.starts_with("01000000d08c9ddf"))
            .then_some(envelope)
    }) {
        let ciphertext = hex::decode(data).map_err(|_| invalid())?;
        let plain = transform(&ciphertext, None, false)?;
        let (pairs, remainder) = plain.as_chunks::<2>();
        if !remainder.is_empty() {
            return Err(invalid());
        }
        let words = Zeroizing::new(
            pairs
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .collect::<Vec<_>>(),
        );
        Zeroizing::new(String::from_utf16(&words).map_err(|_| invalid())?)
    } else {
        return Ok(None);
    };
    let plain = plain.trim_end_matches(['\r', '\n']);
    if purpose == Purpose::CheckpointMasterKey {
        let checkpoint = Zeroizing::new(base64(plain)?);
        if checkpoint.len() != 32 {
            return Err(invalid());
        }
    }
    seal(purpose, plain).map(Some)
}

pub(crate) fn migrate_staged_profile(source: &Path, prepared: &Path) -> Result<Vec<&'static str>> {
    use crate::{profiles::CHECKPOINT_KEY, store::Store};
    use std::{fs, io::Write};

    let mut migrated = Vec::new();
    let key = prepared.join(CHECKPOINT_KEY);
    if key.is_file() {
        let previous = fs::read(&key)?;
        if let Ok(previous) = std::str::from_utf8(&previous)
            && let Some(sealed) = import_legacy(source, Purpose::CheckpointMasterKey, previous)?
        {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(key)?;
            file.write_all(sealed.as_bytes())?;
            file.sync_all()?;
            migrated.push(Purpose::CheckpointMasterKey.name());
        }
    }

    let store = Store::open(prepared)?;
    let mut database = store.connection()?;
    let transaction = database.transaction()?;
    for (purpose, setting) in [
        (Purpose::TunnelApiKey, Purpose::TunnelApiKey.name()),
        (
            Purpose::WatcherAccessToken,
            Purpose::WatcherAccessToken.name(),
        ),
        (Purpose::WatcherAccessToken, crate::watcher::TOKEN_SETTING),
        (
            Purpose::GoalEventSigningKey,
            Purpose::GoalEventSigningKey.name(),
        ),
    ] {
        let previous: Option<String> = transaction
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [setting],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(previous) = previous {
            let imported = import_legacy(source, purpose, &Zeroizing::new(previous));
            let sealed = match imported {
                Err(_) if purpose == Purpose::WatcherAccessToken => continue,
                result => result?,
            };
            let Some(sealed) = sealed else {
                continue;
            };
            transaction.execute(
                "UPDATE settings SET value = ?2 WHERE key = ?1",
                (setting, sealed),
            )?;
            if !migrated.contains(&purpose.name()) {
                migrated.push(purpose.name());
            }
        }
    }
    transaction.commit()?;
    Ok(migrated)
}

pub(crate) fn backup_chromium_state(source: &Path, backup: &Path) -> Result<()> {
    crate::profiles::copy_profile_file(
        &source.join("Local State"),
        &backup.join("Local State"),
        LOCAL_STATE_LIMIT,
    )?;
    Ok(())
}

#[derive(Deserialize)]
struct LegacyEnvelope {
    v: u8,
    purpose: String,
    payload: String,
}

#[derive(Deserialize)]
struct ChromiumState {
    os_crypt: ChromiumCrypt,
}

#[derive(Deserialize)]
struct ChromiumCrypt {
    encrypted_key: String,
}

fn decrypt_electron(profile: &Path, data: &[u8]) -> Result<Zeroizing<String>> {
    if !data.starts_with(b"v10") {
        let raw = transform(data, None, false)?;
        return plaintext(raw.as_slice());
    }
    let path = profile.join("Local State");
    if !crate::profiles::is_regular(&std::fs::symlink_metadata(&path)?) {
        return Err(invalid());
    }
    let mut state = String::new();
    File::open(path)?
        .take(LOCAL_STATE_LIMIT + 1)
        .read_to_string(&mut state)?;
    if state.len() as u64 > LOCAL_STATE_LIMIT {
        return Err(invalid());
    }
    let state: ChromiumState = serde_json::from_str(&state).map_err(|_| invalid())?;
    let wrapped = base64(&state.os_crypt.encrypted_key)?;
    let protected = wrapped.strip_prefix(b"DPAPI").ok_or_else(invalid)?;
    let key = transform(protected, None, false)?;
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).map_err(|_| invalid())?);
    let raw_nonce = data.get(3..15).ok_or_else(invalid)?;
    let nonce = Nonce::try_assume_unique_for_key(raw_nonce).map_err(|_| invalid())?;
    let mut cipher = Zeroizing::new(data.get(15..).ok_or_else(invalid)?.to_owned());
    let plain = key
        .open_in_place(nonce, Aad::empty(), &mut cipher)
        .map_err(|_| invalid())?;
    plaintext(plain)
}

fn base64(value: &str) -> Result<Vec<u8>> {
    if value.is_empty() || value.len() > MAX_SECRET * 2 {
        return Err(invalid());
    }
    STANDARD.decode(value).map_err(|_| invalid())
}

fn plaintext(data: &[u8]) -> Result<Zeroizing<String>> {
    let value = std::str::from_utf8(data).map_err(|_| invalid())?;
    check_plaintext(value)?;
    Ok(Zeroizing::new(value.to_owned()))
}

fn check_plaintext(value: &str) -> Result<()> {
    if value.trim().is_empty() || value.len() > MAX_SECRET || value.contains('\0') {
        return Err(invalid());
    }
    Ok(())
}

fn invalid() -> RuntimeError {
    RuntimeError::Conflict(
        "The protected secret could not be read for this Windows user".to_owned(),
    )
}

struct OwnedBlob(CRYPT_INTEGER_BLOB);

impl Drop for OwnedBlob {
    fn drop(&mut self) {
        if !self.0.pbData.is_null() {
            // DPAPI allocates and returns the readable buffer released by LocalFree.
            unsafe {
                slice::from_raw_parts_mut(self.0.pbData, self.0.cbData as usize).zeroize();
                LocalFree(self.0.pbData.cast());
            }
        }
    }
}

fn borrowed(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr().cast_mut(),
    }
}

fn transform(data: &[u8], entropy: Option<&[u8]>, protect: bool) -> Result<Zeroizing<Vec<u8>>> {
    if data.is_empty() || data.len() > MAX_SECRET {
        return Err(invalid());
    }
    let data = borrowed(data);
    let entropy = entropy.map(borrowed);
    let optional = entropy.as_ref().map_or(null(), std::ptr::from_ref);
    let mut output = OwnedBlob(CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    });
    // These API inputs are borrowed for the duration of the call. The output
    // is owned by the DPAPI allocator and wiped before it is released.
    let ok = unsafe {
        if protect {
            CryptProtectData(
                &data,
                null(),
                optional,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output.0,
            )
        } else {
            CryptUnprotectData(
                &data,
                null_mut(),
                optional,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output.0,
            )
        }
    };
    if ok == 0 || output.0.pbData.is_null() || output.0.cbData as usize > MAX_SECRET {
        return Err(invalid());
    }
    // A successful call returns the pointer and exact byte count of its buffer.
    let value = unsafe { slice::from_raw_parts(output.0.pbData, output.0.cbData as usize) };
    Ok(Zeroizing::new(value.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dpapi_keeps_protected_values_bound_to_the_windows_user_and_purpose() -> Result<()> {
        let value = "lnwjud fixture runtime key";
        let protected = seal(Purpose::TunnelApiKey, value)?;
        assert_eq!(unseal(Purpose::TunnelApiKey, &protected)?.as_str(), value);
        assert!(unseal(Purpose::WatcherAccessToken, &protected).is_err());
        Ok(())
    }

    #[test]
    fn imports_the_legacy_dpapi_key_format_without_loosening_its_scope() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let key = STANDARD.encode([42_u8; 32]);
        let legacy = transform(key.as_bytes(), None, true)?;
        let envelope = format!("dpapi:v2:{}", STANDARD.encode(legacy.as_slice()));
        let current = import_legacy(profile.path(), Purpose::CheckpointMasterKey, &envelope)?
            .expect("recognized legacy DPAPI data");
        assert_eq!(
            unseal(Purpose::CheckpointMasterKey, &current)?.as_str(),
            key
        );
        assert!(unseal(Purpose::TunnelApiKey, &current).is_err());
        Ok(())
    }

    #[test]
    fn upgrade_reprotects_legacy_keys_and_keeps_the_backup_in_its_original_format() -> Result<()> {
        use crate::{
            profiles::{CHECKPOINT_KEY, stage_legacy_profile},
            store::{DATABASE_NAME, Store},
        };

        let original = tempfile::tempdir()?;
        let staging = tempfile::tempdir()?;
        let source = rusqlite::Connection::open(original.path().join(DATABASE_NAME))?;
        source.execute_batch(include_str!(
            "../../../packages/storage/src/migrations/001_initial.sql"
        ))?;
        source.execute_batch(
            "CREATE TABLE schema_migrations (id TEXT NOT NULL PRIMARY KEY);
            INSERT INTO schema_migrations VALUES ('001_initial');",
        )?;
        let legacy = |secret: &str| -> Result<String> {
            Ok(format!(
                "dpapi:v2:{}",
                STANDARD.encode(transform(secret.as_bytes(), None, true)?.as_slice())
            ))
        };
        let checkpoint = STANDARD.encode([19_u8; 32]);
        let old_key = legacy(&checkpoint)?;
        std::fs::write(original.path().join(CHECKPOINT_KEY), &old_key)?;
        let watcher = "synthetic watcher fixture";
        let old_token = legacy(watcher)?;
        source.execute(
            "INSERT INTO settings VALUES ('watcher_access_token', ?1)",
            [&old_token],
        )?;
        drop(source);

        let tunnel = tempfile::tempdir()?;
        let runtime_key = "synthetic runtime API key";
        let old_runtime = legacy(runtime_key)?;
        std::fs::write(tunnel.path().join("lnwjud.runtime.secret"), &old_runtime)?;
        std::fs::write(tunnel.path().join("lnwjud.yaml"), b"fixture profile")?;
        let receipt = stage_legacy_profile(original.path(), staging.path(), Some(tunnel.path()))?;
        assert_eq!(
            receipt.migrated_secrets,
            [
                "checkpoint_master_key",
                "watcher_access_token",
                "tunnel_api_key"
            ]
        );
        let tunnel_receipt = receipt.tunnel_backup.expect("staged tunnel profile");
        assert!(
            tunnel_receipt.profile_saved
                && tunnel_receipt.secret_saved
                && tunnel_receipt.secret_migrated
        );
        let runtime = std::fs::read_to_string(
            receipt
                .prepared_data_path
                .join("tunnel-client/lnwjud.runtime.secret"),
        )?;
        assert_eq!(
            unseal(Purpose::TunnelApiKey, &runtime)?.as_str(),
            runtime_key
        );
        assert_eq!(
            std::fs::read_to_string(tunnel.path().join("lnwjud.runtime.secret"))?,
            old_runtime
        );
        let migrated_key =
            std::fs::read_to_string(receipt.prepared_data_path.join(CHECKPOINT_KEY))?;
        assert_eq!(
            unseal(Purpose::CheckpointMasterKey, &migrated_key)?.as_str(),
            checkpoint
        );
        assert_eq!(
            std::fs::read_to_string(original.path().join(CHECKPOINT_KEY))?,
            old_key
        );
        assert_eq!(
            std::fs::read_to_string(
                receipt
                    .backup_database
                    .parent()
                    .expect("backup directory")
                    .join(CHECKPOINT_KEY)
            )?,
            old_key,
        );
        let prepared = Store::open(&receipt.prepared_data_path)?;
        let migrated_token = prepared
            .setting("watcher_access_token")?
            .expect("watcher key");
        assert_eq!(
            unseal(Purpose::WatcherAccessToken, &migrated_token)?.as_str(),
            watcher
        );
        let backup = rusqlite::Connection::open(receipt.backup_database)?;
        let value: String = backup.query_row(
            "SELECT value FROM settings WHERE key = 'watcher_access_token'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(value, old_token);
        Ok(())
    }

    #[test]
    #[ignore = "requires an isolated Electron safeStorage fixture generated for this Windows user"]
    fn imports_a_real_electron_v10_payload() -> Result<()> {
        let fixture =
            std::env::var_os("LNWJUD_LEGACY_ELECTRON_FIXTURE").expect("isolated fixture directory");
        let root = Path::new(&fixture);
        let payload = std::fs::read(root.join("legacy-payload.bin"))?;
        let body = json!({
            "v": 1, "purpose": "tunnel_api_key", "payload": STANDARD.encode(payload)
        })
        .to_string();
        let envelope = format!("safe:v1:{}", STANDARD.encode(body));
        let relocated = import_legacy(
            &root.join("isolated-user-data"),
            Purpose::TunnelApiKey,
            &envelope,
        )?
        .expect("recognized actual Electron safeStorage payload");
        assert_eq!(
            unseal(Purpose::TunnelApiKey, &relocated)?.as_str(),
            "lnwjud synthetic secret migration fixture"
        );
        Ok(())
    }
}
