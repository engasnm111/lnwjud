//! Durable, authenticated copies of files replaced through the native runtime.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use aws_lc_rs::{
    aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey},
    rand,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{Result, RuntimeError, profiles::is_regular, store::Store};

const ROOT: &str = "file-checkpoints-v1";
const KEY_NAME: &str = "file-checkpoints-v1.key";
const MAX_HEADER: usize = 16 * 1024;
const MAX_CONTENT: usize = 2 * 1024 * 1024;
const MAX_DIRECTORY_ENTRIES: usize = 4096;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Checkpoint {
    checkpoint_id: Uuid,
    workspace_id: String,
    pub(crate) path: PathBuf,
    pub(crate) previous_sha256: String,
    pub(crate) replacement_sha256: String,
    created_at: String,
    // Derived on read so existing encrypted checkpoints keep their original header.
    #[serde(skip)]
    previous_bytes: u64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ListCheckpoints {
    pub workspace_id: Option<String>,
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<usize>,
    #[serde(default, rename = "userConfirmed")]
    _user_confirmed: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RestoreCheckpoint {
    pub workspace_id: Option<String>,
    #[schemars(length(min = 36, max = 36))]
    pub checkpoint_id: String,
    #[schemars(length(min = 36, max = 36))]
    pub approval_id: Option<String>,
    #[serde(default, rename = "userConfirmed")]
    _user_confirmed: bool,
}

#[derive(Serialize)]
pub(crate) struct Listing {
    checkpoints: Vec<Checkpoint>,
    truncated: bool,
}

pub(crate) struct PendingCheckpoint {
    file: PathBuf,
    id: Uuid,
    retained: bool,
}

impl PendingCheckpoint {
    pub(crate) fn id(&self) -> Uuid {
        self.id
    }
    pub fn retain(mut self) -> Uuid {
        self.retained = true;
        self.id
    }
}

impl Drop for PendingCheckpoint {
    fn drop(&mut self) {
        if !self.retained {
            let _ = fs::remove_file(&self.file);
        }
    }
}

pub(crate) fn stage(
    store: &Store,
    workspace: &str,
    path: &Path,
    previous: &[u8],
    previous_sha: &str,
    replacement_sha: &str,
) -> Result<PendingCheckpoint> {
    if previous.len() > MAX_CONTENT {
        return Err(invalid_checkpoint());
    }
    let id = Uuid::new_v4();
    let header = Checkpoint {
        checkpoint_id: id,
        workspace_id: workspace.to_owned(),
        path: path.to_path_buf(),
        previous_sha256: previous_sha.to_owned(),
        replacement_sha256: replacement_sha.to_owned(),
        previous_bytes: previous.len() as u64,
        created_at: time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|_| RuntimeError::Unavailable)?,
    };
    let associated = serde_json::to_vec(&header).map_err(|_| invalid_checkpoint())?;
    if associated.len() > MAX_HEADER {
        return Err(RuntimeError::Limit(
            "The checkpoint path is too long".to_owned(),
        ));
    }
    let key = open_key(store.profile_dir())?;
    let mut nonce_bytes = [0; NONCE_LEN];
    rand::fill(&mut nonce_bytes).map_err(|_| RuntimeError::Unavailable)?;
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);
    let mut contents = Zeroizing::new(previous.to_vec());
    key.seal_in_place_append_tag(nonce, Aad::from(&associated), &mut *contents)
        .map_err(|_| invalid_checkpoint())?;
    let directory = workspace_checkpoints(store, workspace);
    fs::create_dir_all(&directory)?;
    if dunce::canonicalize(&directory)? != directory {
        return Err(invalid_checkpoint());
    }
    let mut staging = tempfile::NamedTempFile::new_in(&directory)?;
    staging.write_all(&(associated.len() as u32).to_le_bytes())?;
    staging.write_all(&associated)?;
    staging.write_all(&nonce_bytes)?;
    staging.write_all(&contents)?;
    staging.as_file().sync_all()?;
    let file = directory.join(format!("{id}.bin"));
    staging
        .persist_noclobber(&file)
        .map_err(|error| error.error)?;
    Ok(PendingCheckpoint {
        file,
        id,
        retained: false,
    })
}

pub(crate) fn list(store: &Store, workspace: &str, limit: Option<usize>) -> Result<Listing> {
    listing(store, workspace, limit, false)
}

pub(crate) const REMOVED: &str = "deleted";

// Legacy recovery IDs allow letters, digits, hyphens and underscores. Use a
// disjoint namespace so a missing record can never fall back to the other store.
pub(crate) const TRASH_PREFIX: &str = "encrypted:";

/// Match the exact IDs emitted by desktop_trash. Legacy IDs never contain a colon.
pub fn encrypted_recovery_id(value: &str) -> Option<Uuid> {
    let suffix = value.strip_prefix(TRASH_PREFIX)?;
    let id = Uuid::parse_str(suffix).ok()?;
    (id.to_string() == suffix).then_some(id)
}

pub(crate) fn desktop_trash(store: &Store, workspace: &str) -> Result<Vec<serde_json::Value>> {
    let deleted = listing(store, workspace, Some(100), true)?;
    Ok(deleted.checkpoints.into_iter().map(|item|serde_json::json!({
        "recoveryId": format!("{TRASH_PREFIX}{}",item.checkpoint_id),
        "workspaceId":item.workspace_id,"relativePath":item.path,
        "deletedAt":item.created_at,"isDirectory":false,"payloadAvailable":true,"kind":"deleted"
    })).collect())
}

pub(crate) fn remove_restored(store: &Store, workspace: &str, id: Uuid) -> Result<()> {
    let path = workspace_checkpoints(store, workspace);
    if dunce::canonicalize(&path)? != path {
        return Err(invalid_checkpoint());
    }
    let directory = cap_std::fs::Dir::open_ambient_dir(path, cap_std::ambient_authority())?;
    directory.remove_file(format!("{id}.bin"))?;
    Ok(())
}

pub(crate) fn purge_edits(store: &Store) -> Result<u64> {
    let _handoff = store.mcp_handoff.try_write().map_err(|_| {
        RuntimeError::Conflict("Wait for active MCP calls before deleting checkpoints".into())
    })?;
    purge_kind(store, false)
}

// Deletions and edits share a directory. A directory-wide delete loses both.
// Authenticate each matching record and preserve unknown files and other kinds.
pub(crate) fn purge_kind(store: &Store, deleted: bool) -> Result<u64> {
    let mut removed = 0;
    for workspace in store.list_workspaces()? {
        let path = workspace_checkpoints(store, &workspace.id);
        match dunce::canonicalize(&path) {
            Ok(p) if p == path => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            _ => return Err(invalid_checkpoint()),
        }
        let _mutation = store.enter_mutation(&workspace.id)?;
        let directory = cap_std::fs::Dir::open_ambient_dir(&path, cap_std::ambient_authority())?;
        for item in directory.entries()? {
            let name = item?.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|n| n.strip_suffix(".bin"))
                .and_then(|s| Uuid::parse_str(s).ok())
            else {
                continue;
            };
            if name != std::ffi::OsStr::new(&format!("{id}.bin")) {
                continue;
            }
            if let Ok((header, _)) = recover(store, &workspace.id, &id.to_string())
                && (header.replacement_sha256 == REMOVED) == deleted
            {
                directory.remove_file(&name)?;
                removed += 1;
            }
        }
    }
    Ok(removed)
}

pub(crate) fn recovery_items(
    store: &Store,
    workspace: &str,
    limit: Option<usize>,
) -> Result<serde_json::Value> {
    let listing = listing(store, workspace, limit, true)?;
    let items: Vec<_> = listing.checkpoints.into_iter().map(|item| serde_json::json!({
        "recoveryId":item.checkpoint_id, "path":item.path, "sha256":item.previous_sha256, "createdAt":item.created_at
    })).collect();
    Ok(serde_json::json!({"items":items, "truncated":listing.truncated}))
}

fn listing(store: &Store, workspace: &str, limit: Option<usize>, deleted: bool) -> Result<Listing> {
    let limit = limit.unwrap_or(40);
    if !(1..=100).contains(&limit) {
        return Err(RuntimeError::Input(
            "Choose a checkpoint limit from 1 to 100".to_owned(),
        ));
    }
    let directory = workspace_checkpoints(store, workspace);
    let items = match fs::read_dir(&directory) {
        Ok(items) if dunce::canonicalize(&directory)? == directory => items,
        Ok(_) => return Err(invalid_checkpoint()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(Listing {
                checkpoints: Vec::new(),
                truncated: false,
            });
        }
        Err(error) => return Err(error.into()),
    };
    let mut candidates = Vec::new();
    let mut truncated = false;
    for (index, entry) in items.enumerate() {
        if index == MAX_DIRECTORY_ENTRIES {
            truncated = true;
            break;
        }
        let path = entry?.path();
        let Some(id) = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| Uuid::parse_str(stem).ok())
        else {
            continue;
        };
        if path.extension().and_then(|extension| extension.to_str()) == Some("bin")
            && let Ok((header, _, _)) = read_header(&path, workspace, id)
            && (header.replacement_sha256 == REMOVED) == deleted
        {
            candidates.push(header);
        }
    }
    candidates.sort_unstable_by(|first, second| {
        second
            .created_at
            .cmp(&first.created_at)
            .then_with(|| first.checkpoint_id.cmp(&second.checkpoint_id))
    });
    truncated |= candidates.len() > limit;
    candidates.truncate(limit);
    Ok(Listing {
        checkpoints: candidates,
        truncated,
    })
}

pub(crate) fn desktop_list(store: &Store, workspace: &str) -> Result<Vec<serde_json::Value>> {
    let listing = list(store, workspace, Some(100))?;
    Ok(listing
        .checkpoints
        .into_iter()
        .map(|checkpoint| {
            serde_json::json!({
                "id": checkpoint.checkpoint_id,
                "workspaceId": checkpoint.workspace_id,
                "createdAt": checkpoint.created_at,
                "files": [{
                    "path": checkpoint.path.to_string_lossy(),
                    "contentSha256": checkpoint.previous_sha256,
                    "size": checkpoint.previous_bytes,
                }],
            })
        })
        .collect())
}

pub(crate) fn recover(store: &Store, workspace: &str, id: &str) -> Result<(Checkpoint, String)> {
    let id =
        Uuid::parse_str(id).map_err(|_| RuntimeError::Input("Invalid checkpoint ID".to_owned()))?;
    let directory = workspace_checkpoints(store, workspace);
    if dunce::canonicalize(&directory)? != directory {
        return Err(invalid_checkpoint());
    }
    let (header, associated, mut file) =
        read_header(&directory.join(format!("{id}.bin")), workspace, id)?;
    let mut nonce = [0; NONCE_LEN];
    file.read_exact(&mut nonce)?;
    let mut encrypted = Zeroizing::new(Vec::new());
    file.take((MAX_CONTENT + 17) as u64)
        .read_to_end(&mut encrypted)?;
    if !(16..=MAX_CONTENT + 16).contains(&encrypted.len()) {
        return Err(invalid_checkpoint());
    }
    let plaintext = open_key(store.profile_dir())?
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(&associated),
            &mut encrypted,
        )
        .map_err(|_| invalid_checkpoint())?;
    if hex::encode(Sha256::digest(&*plaintext)) != header.previous_sha256 {
        return Err(invalid_checkpoint());
    }
    let text = std::str::from_utf8(plaintext).map_err(|_| invalid_checkpoint())?;
    Ok((header, text.to_owned()))
}

fn workspace_checkpoints(store: &Store, workspace: &str) -> PathBuf {
    store
        .profile_dir()
        .join(ROOT)
        .join(hex::encode(Sha256::digest(workspace.as_bytes())))
}

fn read_header(path: &Path, workspace: &str, id: Uuid) -> Result<(Checkpoint, Vec<u8>, File)> {
    let metadata = fs::symlink_metadata(path)?;
    if !is_regular(&metadata)
        || metadata.len() > (4 + MAX_HEADER + NONCE_LEN + MAX_CONTENT + 16) as u64
    {
        return Err(invalid_checkpoint());
    }
    let mut file = File::open(path)?;
    let mut length = [0; 4];
    file.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if !(1..=MAX_HEADER).contains(&length) {
        return Err(invalid_checkpoint());
    }
    let mut associated = vec![0; length];
    file.read_exact(&mut associated)?;
    let mut header: Checkpoint =
        serde_json::from_slice(&associated).map_err(|_| invalid_checkpoint())?;
    if header.checkpoint_id != id || header.workspace_id != workspace {
        return Err(invalid_checkpoint());
    }
    // AES-GCM appends a 16-byte tag and does not pad the plaintext.
    header.previous_bytes = metadata
        .len()
        .checked_sub((4 + length + NONCE_LEN + 16) as u64)
        .filter(|size| *size <= MAX_CONTENT as u64)
        .ok_or_else(invalid_checkpoint)?;
    Ok((header, associated, file))
}

fn open_key(profile: &Path) -> Result<LessSafeKey> {
    open_profile_key(profile, KEY_NAME)
}

pub(crate) fn open_profile_key(profile: &Path, key_name: &str) -> Result<LessSafeKey> {
    if Path::new(key_name).file_name() != Some(std::ffi::OsStr::new(key_name))
        || !key_name.ends_with(".key")
    {
        return Err(invalid_checkpoint());
    }
    let path = profile.join(key_name);
    let mut existing = match fs::symlink_metadata(&path) {
        Ok(metadata) if is_regular(&metadata) && metadata.len() <= 2048 => File::open(&path)?,
        Ok(_) => return Err(invalid_checkpoint()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut raw = Zeroizing::new([0; 32]);
            rand::fill(raw.as_mut()).map_err(|_| RuntimeError::Unavailable)?;
            let hex_key = Zeroizing::new(hex::encode(raw.as_slice()));
            #[cfg(windows)]
            let stored = crate::windows_secrets::seal(
                crate::windows_secrets::Purpose::FileCheckpointKey,
                &hex_key,
            )?;
            #[cfg(not(windows))]
            let stored = hex_key;
            let mut staged = tempfile::NamedTempFile::new_in(profile)?;
            staged.write_all(stored.as_bytes())?;
            staged.as_file().sync_all()?;
            match staged.persist_noclobber(&path) {
                Ok(_) => (),
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                    return open_profile_key(profile, key_name);
                }
                Err(error) => return Err(error.error.into()),
            }
            return create_key(raw.as_slice());
        }
        Err(error) => return Err(error.into()),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if existing.metadata()?.permissions().mode() & 0o077 != 0 {
            return Err(invalid_checkpoint());
        }
    }
    let mut stored = Zeroizing::new(String::new());
    (&mut existing).take(2049).read_to_string(&mut stored)?;
    if stored.len() > 2048 {
        return Err(invalid_checkpoint());
    }
    #[cfg(windows)]
    let stored = crate::windows_secrets::unseal(
        crate::windows_secrets::Purpose::FileCheckpointKey,
        &stored,
    )?;
    let mut raw = Zeroizing::new([0; 32]);
    hex::decode_to_slice(stored.trim(), raw.as_mut()).map_err(|_| invalid_checkpoint())?;
    create_key(raw.as_slice())
}

fn create_key(bytes: &[u8]) -> Result<LessSafeKey> {
    Ok(LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, bytes).map_err(|_| invalid_checkpoint())?,
    ))
}

fn invalid_checkpoint() -> RuntimeError {
    RuntimeError::Conflict("The native file checkpoint could not be verified".to_owned())
}
