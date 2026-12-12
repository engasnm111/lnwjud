//! An authenticated note set per project and actor. Persist only ciphertext.
//! Bind the vault key name as associated data to reject swapped database rows.
use std::collections::HashSet;

use aws_lc_rs::{
    aead::{Aad, NONCE_LEN, Nonce},
    rand,
};
use rusqlite::{Connection, TransactionBehavior};
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use super::*;
use crate::{
    desktop_ext::sensitive_diagnostic,
    file_checkpoints::open_profile_key,
    store::{setting_from, write_setting},
};

const KEY: &str = "ecc-memory-v1.key";
const MAX_NOTES: usize = 128;
const MAX_BYTES: usize = 256 * 1024;
const TAG: usize = 16;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Note {
    id: Uuid,
    title: String,
    body: String,
    kind: String,
    source_harness: Option<String>,
    created_at: String,
}

impl Drop for Note {
    fn drop(&mut self) {
        self.title.zeroize();
        self.body.zeroize();
        self.kind.zeroize();
        self.source_harness.zeroize();
    }
}

fn valid_text(text: &str, max: usize) -> bool {
    !text.trim().is_empty()
        && text.len() <= max
        && !text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
        && !sensitive_diagnostic(text)
}

fn label(text: &str) -> bool {
    valid_text(text, 64)
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

impl Note {
    fn valid(&self) -> bool {
        valid_text(&self.title, 160)
            && valid_text(&self.body, 4096)
            && label(&self.kind)
            && self.source_harness.as_deref().is_none_or(label)
            && time::OffsetDateTime::parse(
                &self.created_at,
                &time::format_description::well_known::Rfc3339,
            )
            .is_ok()
    }

    fn metadata(&self) -> Value {
        json!({"id":self.id,"title":self.title,"kind":self.kind,"sourceHarness":self.source_harness,
            "createdAt":self.created_at})
    }
}

fn integrity() -> RuntimeError {
    RuntimeError::Conflict("The encrypted ECC vault could not be verified".into())
}

fn notes(scope: &Scope<'_>, db: &Connection) -> Result<Vec<Note>> {
    let aad = scope.key("memory");
    let Some(encoded) = setting_from(db, &aad)? else {
        return Ok(Vec::new());
    };
    if !(2 * (NONCE_LEN + TAG)..=2 * (NONCE_LEN + TAG + MAX_BYTES)).contains(&encoded.len()) {
        return Err(integrity());
    }
    let profile = scope.0.store.profile_dir();
    // A read must never replace a lost key, even on an empty project.
    if !profile.join(KEY).try_exists()? {
        return Err(integrity());
    }
    let key = open_profile_key(profile, KEY)?;
    let mut bytes = Zeroizing::new(hex::decode(encoded).map_err(|_| integrity())?);
    let (nonce, data) = bytes.split_at_mut(NONCE_LEN);
    let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| integrity())?;
    let plain = key
        .open_in_place(nonce, Aad::from(aad.as_bytes()), data)
        .map_err(|_| integrity())?;
    let notes: Vec<Note> = serde_json::from_slice(plain).map_err(|_| integrity())?;
    let mut ids = HashSet::new();
    if notes.len() > MAX_NOTES || notes.iter().any(|n| !n.valid() || !ids.insert(n.id)) {
        return Err(integrity());
    }
    Ok(notes)
}

fn read_notes(scope: &Scope<'_>) -> Result<Vec<Note>> {
    package::verify(scope)?;
    notes(scope, &*scope.0.store.connection()?)
}

pub(super) fn save(scope: &Scope<'_>, input: Save) -> Result<Value> {
    package::verify(scope)?;
    let note = Note {
        id: Uuid::new_v4(),
        title: input.title,
        body: input.body,
        kind: input.kind.unwrap_or_else(|| "note".into()),
        source_harness: input.source_harness,
        created_at: time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|_| RuntimeError::Unavailable)?,
    };
    if !note.valid() {
        return Err(invalid(
            "Use short non-sensitive ECC note text and simple labels",
        ));
    }
    let id = note.id;
    let mut db = scope.0.store.connection()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut entries = notes(scope, &tx)?;
    entries.push(note);
    let mut encoded =
        Zeroizing::new(serde_json::to_vec(&entries).map_err(|_| RuntimeError::Unavailable)?);
    if entries.len() > MAX_NOTES || encoded.len() > MAX_BYTES {
        return Err(RuntimeError::Limit(
            "The project ECC vault is at capacity".into(),
        ));
    }
    let aad = scope.key("memory");
    let key = open_profile_key(scope.0.store.profile_dir(), KEY)?;
    let mut nonce = [0; NONCE_LEN];
    rand::fill(&mut nonce).map_err(|_| RuntimeError::Unavailable)?;
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::from(aad.as_bytes()),
        &mut *encoded,
    )
    .map_err(|_| integrity())?;
    let mut envelope = hex::encode(nonce);
    envelope.push_str(&hex::encode(encoded.as_slice()));
    write_setting(&tx, &aad, &envelope)?;
    tx.commit()?;
    Ok(json!({"saved":true,"id":id,"scope":"actor_project","encrypted":true}))
}

pub(super) fn search(scope: &Scope<'_>, input: Search) -> Result<Value> {
    let limit = input.limit.unwrap_or(20);
    if !valid_text(&input.query, 160) || !(1..=50).contains(&limit) {
        return Err(invalid(
            "Use a non-sensitive search query and a limit from 1 to 50",
        ));
    }
    let query = input.query.to_lowercase();
    let entries = read_notes(scope)?;
    let found: Vec<_> = entries
        .iter()
        .rev()
        .filter(|note| {
            let text = Zeroizing::new(format!("{} {}", note.title, note.body).to_lowercase());
            query.split_whitespace().all(|word| text.contains(word))
        })
        .collect();
    let matches: Vec<_> = found.iter().take(limit).map(|n| n.metadata()).collect();
    Ok(
        json!({"matches":matches,"returned":matches.len(),"total":found.len(),"truncated":matches.len()<found.len()}),
    )
}

pub(super) fn read(scope: &Scope<'_>, input: Read) -> Result<Value> {
    let id = Uuid::parse_str(&input.id).map_err(|_| invalid("Use a valid ECC note ID"))?;
    let note = read_notes(scope)?
        .into_iter()
        .find(|n| n.id == id)
        .ok_or_else(|| RuntimeError::NotFound("ECC note not found in this vault".into()))?;
    serde_json::to_value(&note).map_err(|_| RuntimeError::Unavailable)
}

pub(super) fn doctor(scope: &Scope<'_>) -> Result<Value> {
    package::verify(scope)?;
    match notes(scope, &*scope.0.store.connection()?) {
        Ok(entries) => Ok(
            json!({"healthy":true,"scope":"actor_project","encryption":"AES-256-GCM",
            "notes":entries.len(),"maxNotes":MAX_NOTES,"maxBytes":MAX_BYTES}),
        ),
        Err(RuntimeError::Conflict(_)) => {
            Ok(json!({"healthy":false,"issue":"integrity_check_failed"}))
        }
        Err(error) => Err(error),
    }
}
