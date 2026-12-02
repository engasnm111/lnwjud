//! Workspace writes with an approval tied to the exact request and payload.

use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use cap_std::fs::{Dir, OpenOptions, Permissions};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    Result, RuntimeError,
    file_checkpoints::{self, RestoreCheckpoint},
    files::WorkspaceFiles,
    goals::{GoalLeaseProof, require_no_rolling_mutation_owner, verify_file_mutation_lease},
    store::Store,
};

const MAX_BYTES: usize = 2 * 1024 * 1024;
const ACTION: &str = "write_file";

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WriteFile {
    pub workspace_id: Option<String>,
    path: PathBuf,
    content: String,
    #[serde(default, rename = "userConfirmed")]
    _user_confirmed: bool,
    #[schemars(length(min = 64, max = 64))]
    expected_sha256: Option<String>,
    #[schemars(length(min = 36, max = 36))]
    approval_id: Option<String>,
    goal_lease: Option<GoalLeaseProof>,
    #[serde(skip)]
    #[schemars(skip)]
    require_approval: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct EditFile {
    pub workspace_id: Option<String>,
    path: PathBuf,
    old_text: String,
    new_text: String,
    #[schemars(range(min = 1, max = 100))]
    expected_occurrences: Option<usize>,
    #[serde(default, rename = "userConfirmed")]
    _user_confirmed: bool,
    #[schemars(length(min = 36, max = 36))]
    approval_id: Option<String>,
    goal_lease: Option<GoalLeaseProof>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditedFile {
    path: PathBuf,
    replacements: usize,
    bytes_written: usize,
    sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    checkpoint_id: Option<Uuid>,
}

pub(crate) fn edit(
    store: &Store,
    files: &WorkspaceFiles,
    actor: &str,
    request: EditFile,
) -> Result<EditedFile> {
    let expected = request.expected_occurrences.unwrap_or(1);
    if request.old_text.is_empty()
        || !(1..=100).contains(&expected)
        || request.old_text.len() > MAX_BYTES
        || request.new_text.len() > MAX_BYTES
    {
        return Err(RuntimeError::Input("Invalid exact text edit".to_owned()));
    }
    let target = files.scoped_path(&request.path)?;
    let mut bytes = Vec::new();
    files
        .open_regular_file(target)?
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err(RuntimeError::Limit(
            "The existing file exceeds the text edit limit".to_owned(),
        ));
    }
    let before = String::from_utf8(bytes)
        .map_err(|_| RuntimeError::Input("Expected a UTF-8 text file".to_owned()))?;
    let occurrences = before
        .match_indices(&request.old_text)
        .take(expected + 1)
        .count();
    if occurrences != expected {
        return Err(RuntimeError::Conflict(
            "The exact text occurrence count changed. Read the file before retrying the edit."
                .to_owned(),
        ));
    }
    let new_length =
        before.len() - occurrences * request.old_text.len() + occurrences * request.new_text.len();
    if new_length > MAX_BYTES {
        return Err(RuntimeError::Limit(
            "The edited file exceeds the text write limit".to_owned(),
        ));
    }
    let updated = write(
        store,
        files,
        actor,
        WriteFile {
            workspace_id: request.workspace_id,
            path: request.path,
            content: before.replace(&request.old_text, &request.new_text),
            _user_confirmed: request._user_confirmed,
            expected_sha256: Some(hex::encode(Sha256::digest(before.as_bytes()))),
            approval_id: request.approval_id,
            goal_lease: request.goal_lease,
            require_approval: false,
        },
    )?;
    Ok(EditedFile {
        path: updated.path,
        replacements: occurrences,
        bytes_written: updated.bytes_written,
        sha256: updated.sha256,
        checkpoint_id: updated.checkpoint_id,
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WrittenFile {
    pub(crate) path: PathBuf,
    bytes_written: usize,
    sha256: String,
    created: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) checkpoint_id: Option<Uuid>,
}

pub(crate) fn restore(
    store: &Store,
    files: &WorkspaceFiles,
    actor: &str,
    request: RestoreCheckpoint,
) -> Result<WrittenFile> {
    let (checkpoint, content) =
        file_checkpoints::recover(store, &files.workspace().id, &request.checkpoint_id)?;
    write(
        store,
        files,
        actor,
        WriteFile {
            workspace_id: request.workspace_id,
            path: checkpoint.path,
            content,
            _user_confirmed: false,
            expected_sha256: Some(checkpoint.replacement_sha256),
            approval_id: request.approval_id,
            goal_lease: request.goal_lease,
            require_approval: true,
        },
    )
}

/// Restores a checkpoint selected in the desktop UI after its explicit confirmation.
pub(crate) fn restore_confirmed(
    store: &Store,
    files: &WorkspaceFiles,
    actor: &str,
    workspace_id: String,
    checkpoint_id: String,
    user_confirmed: bool,
) -> Result<WrittenFile> {
    if !user_confirmed {
        return Err(RuntimeError::Input(
            "Restoring a checkpoint requires explicit confirmation".to_owned(),
        ));
    }
    let (checkpoint, content) =
        file_checkpoints::recover(store, &files.workspace().id, &checkpoint_id)?;
    write(
        store,
        files,
        actor,
        WriteFile {
            workspace_id: Some(workspace_id),
            path: checkpoint.path,
            content,
            _user_confirmed: true,
            expected_sha256: Some(checkpoint.replacement_sha256),
            approval_id: None,
            goal_lease: None,
            require_approval: false,
        },
    )
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PendingApproval {
    pub approval_id: String,
    workspace_id: String,
    actor: String,
    action: String,
    target: String,
}

pub(crate) fn prepare_schema(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS native_approvals (
            id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, actor TEXT NOT NULL,
            action TEXT NOT NULL, target TEXT NOT NULL, digest TEXT NOT NULL,
            decision TEXT NOT NULL CHECK(decision IN ('pending', 'approved', 'denied')),
            expires INTEGER NOT NULL,
            UNIQUE(workspace_id, actor, action, target, digest)
        );",
    )?;
    Ok(())
}

pub(crate) fn pending(store: &Store) -> Result<Vec<PendingApproval>> {
    let database = store.connection()?;
    let mut query = database.prepare_cached(
        "SELECT id, workspace_id, actor, action, target FROM native_approvals
         WHERE decision = 'pending' AND expires > unixepoch() ORDER BY expires, id LIMIT 50",
    )?;
    let rows = query.query_map([], |row| {
        Ok(PendingApproval {
            approval_id: row.get(0)?,
            workspace_id: row.get(1)?,
            actor: row.get(2)?,
            action: row.get(3)?,
            target: row.get(4)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub(crate) fn decide(store: &Store, approval: Uuid, allow: bool) -> Result<()> {
    let database = store.connection()?;
    let changed = database.execute(
        "UPDATE native_approvals SET decision = ?2
         WHERE id = ?1 AND decision = 'pending' AND expires > unixepoch()",
        (
            approval.to_string(),
            if allow { "approved" } else { "denied" },
        ),
    )?;
    if changed == 1 {
        Ok(())
    } else {
        Err(RuntimeError::Conflict(
            "The file approval has expired or already been decided".to_owned(),
        ))
    }
}

pub(crate) fn write(
    store: &Store,
    files: &WorkspaceFiles,
    actor: &str,
    request: WriteFile,
) -> Result<WrittenFile> {
    if request.content.len() > MAX_BYTES {
        return Err(RuntimeError::Limit(
            "The file exceeds the text write limit".to_owned(),
        ));
    }
    if request.content.contains('\0') {
        return Err(RuntimeError::Input(
            "Write UTF-8 text without NUL bytes".to_owned(),
        ));
    }
    let relative = files.scoped_path(&request.path)?;
    let label = relative
        .to_str()
        .ok_or_else(|| RuntimeError::Input("Use a UTF-8 file path".to_owned()))?;
    let digest = hex::encode(Sha256::digest(request.content.as_bytes()));
    let expected = request.expected_sha256.as_deref();
    if expected.is_some_and(|sha| sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err(RuntimeError::Input("Invalid expected SHA-256".to_owned()));
    }
    let id = &files.workspace().id;
    let mut database = store.connection()?;
    let tx = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
    verify_file_mutation_lease(&tx, id, actor, request.goal_lease.as_ref())?;
    if store.desktop_processes.blocks_workspace_mutation(id) {
        return Err(RuntimeError::Conflict(
            "A Desktop managed process is still active in this workspace".to_owned(),
        ));
    }
    if store.legacy_writer_is_active(id)? {
        return Err(RuntimeError::Conflict(
            "A writer from the previous profile still owns this workspace".to_owned(),
        ));
    }
    if crate::jobs::active_in_workspace(&tx, id)? {
        return Err(RuntimeError::Conflict(
            "A contained Engineering process is still active in this workspace".to_owned(),
        ));
    }
    let parent = relative
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let leaf = relative
        .file_name()
        .ok_or_else(|| RuntimeError::Input("Choose a file path".to_owned()))?;
    let directory = files.directory().open_dir(parent)?;
    let observed = current(&directory, Path::new(leaf))?;
    if let Some(expected) = expected
        && observed
            .as_ref()
            .is_none_or(|file| !file.sha256.eq_ignore_ascii_case(expected))
    {
        return Err(RuntimeError::Conflict(
            "The file changed since its SHA-256 was observed".to_owned(),
        ));
    }
    let profile_key = if actor == crate::profile_ipc::STDIO_ACTOR {
        "stdio_permission_profile"
    } else {
        "permission_profile"
    };
    let profile: Option<String> = tx
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [profile_key],
            |row| row.get(0),
        )
        .optional()?;
    let bypass = crate::store::full_bypass_enabled(&tx, actor)?;
    if !bypass
        && (request.require_approval
            || protected_path(label)
            || !matches!(profile.as_deref(), Some("balanced" | "full")))
    {
        let before = observed
            .as_ref()
            .map(|file| file.sha256.as_str())
            .unwrap_or("missing");
        let mut binding = Sha256::new();
        binding.update(format!("{digest}:{before}"));
        if let Some(lease) = &request.goal_lease {
            binding.update(format!("\0{}\0{}", lease.goal_id, lease.lease_generation));
        }
        let binding = hex::encode(binding.finalize());
        let approval = request
            .approval_id
            .as_deref()
            .map(Uuid::parse_str)
            .transpose()
            .map_err(|_| RuntimeError::Input("Invalid file approval ID".to_owned()))?;
        if let Some(pending) = check_approval(&tx, id, actor, ACTION, label, &binding, approval)? {
            tx.commit()?;
            return Err(RuntimeError::ApprovalRequired(pending));
        }
    }
    if observed.as_ref().is_some_and(|file| file.sha256 == digest) {
        tx.commit()?;
        return Ok(WrittenFile {
            path: relative.to_path_buf(),
            bytes_written: request.content.len(),
            sha256: digest,
            created: false,
            checkpoint_id: None,
        });
    }
    let temporary_name = PathBuf::from(format!(".lnwjud-edit-{}.tmp", Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    let mut staged = directory.open_with(&temporary_name, &options)?;
    let temporary = Temporary {
        directory: &directory,
        path: temporary_name,
    };
    if let Some(file) = &observed {
        staged.set_permissions(file.permissions.clone())?;
    }
    staged.write_all(request.content.as_bytes())?;
    staged.sync_all()?;
    drop(staged);
    let checkpoint = observed
        .as_ref()
        .map(|file| file_checkpoints::stage(store, id, relative, &file.data, &file.sha256, &digest))
        .transpose()?;
    let leaf = Path::new(leaf);
    let renewed = current(&directory, leaf)?;
    if renewed.as_ref().map(|file| &file.sha256) != observed.as_ref().map(|file| &file.sha256) {
        return Err(RuntimeError::Conflict(
            "The file changed while the replacement was staged".to_owned(),
        ));
    }
    if observed.is_none() {
        directory.hard_link(&temporary.path, &directory, leaf)?;
    } else {
        directory.rename(&temporary.path, &directory, leaf)?;
    }
    let checkpoint_id = checkpoint.map(file_checkpoints::PendingCheckpoint::retain);
    tx.commit()?;
    Ok(WrittenFile {
        path: relative.to_path_buf(),
        bytes_written: request.content.len(),
        sha256: digest,
        created: observed.is_none(),
        checkpoint_id,
    })
}

pub(crate) fn protected_path(path: &str) -> bool {
    let path = path.replace('\\', "/").to_ascii_lowercase();
    let basename = path.rsplit('/').next().unwrap_or_default();
    path.split('/')
        .any(|name| matches!(name, ".git" | ".lnwjud-recovery" | ".lnwjud-trash"))
        || basename == ".env"
        || basename.starts_with(".env.")
            && !matches!(basename, ".env.example" | ".env.sample" | ".env.template")
        || matches!(
            basename,
            "package.json"
                | "package-lock.json"
                | "pnpm-lock.yaml"
                | "yarn.lock"
                | "bun.lock"
                | "bun.lockb"
                | "pyproject.toml"
                | "poetry.lock"
                | "requirements.txt"
                | "cargo.toml"
                | "cargo.lock"
                | "go.mod"
                | "go.sum"
                | "composer.json"
                | "composer.lock"
                | "id_rsa"
                | "id_ed25519"
                | "credentials"
                | "credentials.json"
                | "secrets.json"
                | "service-account.json"
        )
        || basename.rsplit_once('.').is_some_and(|(_, extension)| {
            matches!(
                extension,
                "pem" | "key" | "p12" | "pfx" | "db" | "sqlite" | "sqlite3"
            )
        })
        || ["credentials", "secret", "secrets", "service-account"]
            .iter()
            .any(|prefix| {
                basename
                    .strip_prefix(prefix)
                    .is_some_and(|suffix| suffix.starts_with(['.', '-', '_']))
            })
}

pub(crate) fn authorize_action(
    store: &Store,
    workspace: &str,
    actor: &str,
    action: &str,
    target: &str,
    digest: &str,
    approval: Option<&str>,
) -> Result<()> {
    let approval = approval
        .map(Uuid::parse_str)
        .transpose()
        .map_err(|_| RuntimeError::Input("Invalid approval ID".to_owned()))?;
    let mut connection = store.connection()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_no_rolling_mutation_owner(&transaction, workspace)?;
    if store.legacy_writer_is_active(workspace)? {
        return Err(RuntimeError::Conflict(
            "A writer from the previous profile still owns this workspace".to_owned(),
        ));
    }
    if crate::jobs::active_in_workspace(&transaction, workspace)? {
        return Err(RuntimeError::Conflict(
            "A contained Engineering process is active in this workspace".to_owned(),
        ));
    }
    let pending = check_approval(
        &transaction,
        workspace,
        actor,
        action,
        target,
        digest,
        approval,
    )?;
    transaction.commit()?;
    match pending {
        Some(id) => Err(RuntimeError::ApprovalRequired(id)),
        None => Ok(()),
    }
}

fn check_approval(
    database: &Connection,
    id: &str,
    actor: &str,
    action: &str,
    target: &str,
    digest: &str,
    approval: Option<Uuid>,
) -> Result<Option<String>> {
    database.execute(
        "DELETE FROM native_approvals WHERE expires <= unixepoch()",
        [],
    )?;
    let existing: Option<(String, String)> = database.query_row(
        "SELECT id, decision FROM native_approvals WHERE workspace_id=?1 AND actor=?2 AND action=?3 AND target=?4 AND digest=?5",
        (id, actor, action, target, digest), |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    if let Some((nonce, decision)) = existing {
        return match decision.as_str() {
            "approved" if approval.is_some_and(|value| value.to_string() == nonce) => {
                database.execute("DELETE FROM native_approvals WHERE id = ?1", [&nonce])?;
                Ok(None)
            }
            "denied" => Err(RuntimeError::Denied(
                "The requested action was declined".to_owned(),
            )),
            _ => Ok(Some(nonce)),
        };
    }
    if approval.is_some() {
        return Err(RuntimeError::Denied(
            "The approval does not match this request".to_owned(),
        ));
    }
    let total: i64 = database.query_row("SELECT count(*) FROM native_approvals", [], |row| {
        row.get(0)
    })?;
    if total >= 50 {
        return Err(RuntimeError::Limit(
            "Too many approvals are waiting".to_owned(),
        ));
    }
    let nonce = Uuid::new_v4().to_string();
    database.execute(
        "INSERT INTO native_approvals (id, workspace_id, actor, action, target, digest, decision, expires)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', unixepoch() + 300)",
        params![nonce, id, actor, action, target, digest],
    )?;
    Ok(Some(nonce))
}

struct ObservedFile {
    sha256: String,
    permissions: Permissions,
    data: Vec<u8>,
}

pub(crate) fn observed_sha256(files: &WorkspaceFiles, path: &Path) -> Result<String> {
    let relative = files.scoped_path(path)?;
    let parent = relative
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let leaf = relative
        .file_name()
        .ok_or_else(|| RuntimeError::Input("Choose a file path".to_owned()))?;
    let directory = files.directory().open_dir(parent)?;
    current(&directory, Path::new(leaf))?
        .map(|file| file.sha256)
        .ok_or_else(|| RuntimeError::Conflict("Checkpoint target is missing".to_owned()))
}

fn current(directory: &Dir, leaf: &Path) -> Result<Option<ObservedFile>> {
    let metadata = match directory.symlink_metadata(leaf) {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => {
            return Err(RuntimeError::Denied(
                "Choose a regular file inside the authorized workspace".to_owned(),
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if metadata.len() > MAX_BYTES as u64 {
        return Err(RuntimeError::Limit(
            "The existing file exceeds the text write limit".to_owned(),
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = directory.open_with(leaf, &options)?;
    if !file.metadata()?.is_file() {
        return Err(RuntimeError::Denied("Expected a regular file".to_owned()));
    }
    let mut data = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut data)?;
    if data.len() > MAX_BYTES || std::str::from_utf8(&data).is_err() || data.contains(&0) {
        return Err(RuntimeError::Input(
            "Only bounded UTF-8 text can be replaced".to_owned(),
        ));
    }
    Ok(Some(ObservedFile {
        sha256: hex::encode(Sha256::digest(&data)),
        permissions: metadata.permissions(),
        data,
    }))
}

struct Temporary<'a> {
    directory: &'a Dir,
    path: PathBuf,
}

impl Drop for Temporary<'_> {
    fn drop(&mut self) {
        let _ = self.directory.remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_approval_only_applies_to_the_authorized_input_and_prior_file_state() -> Result<()> {
        let project = tempfile::tempdir()?;
        let profile = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let workspace = store.register_workspace(project.path())?;
        let files = WorkspaceFiles::open(workspace)?;
        let request = |content: &str, approval_id: Option<Uuid>| WriteFile {
            workspace_id: None,
            path: PathBuf::from("notes.md"),
            content: content.to_owned(),
            _user_confirmed: true,
            expected_sha256: None,
            require_approval: false,
            approval_id: approval_id.map(|id| id.to_string()),
            goal_lease: None,
        };
        let Err(RuntimeError::ApprovalRequired(id)) =
            write(&store, &files, "owner", request("สวัสดี", None))
        else {
            panic!("expected a local approval");
        };
        assert!(!project.path().join("notes.md").exists());
        let approval = Uuid::parse_str(&id).unwrap();
        assert_eq!(pending(&store)?[0].approval_id, id);
        decide(&store, approval, true)?;
        assert!(pending(&store)?.is_empty());
        assert!(matches!(
            write(
                &store,
                &files,
                "owner",
                request("different", Some(approval))
            ),
            Err(RuntimeError::Denied(_))
        ));
        assert!(matches!(
            write(&store, &files, "other", request("สวัสดี", Some(approval))),
            Err(RuntimeError::Denied(_))
        ));
        let target = project.path().join("notes.md");
        std::fs::write(&target, "concurrent file")?;
        assert!(matches!(
            write(&store, &files, "owner", request("สวัสดี", Some(approval))),
            Err(RuntimeError::Denied(_))
        ));
        std::fs::remove_file(&target)?;
        let result = write(&store, &files, "owner", request("สวัสดี", Some(approval)))?;
        assert!(result.created);
        assert_eq!(std::fs::read_to_string(target)?, "สวัสดี");
        assert!(matches!(
            write(&store, &files, "owner", request("สวัสดี", Some(approval))),
            Err(RuntimeError::Denied(_))
        ));
        Ok(())
    }

    #[test]
    fn rolling_write_requires_the_exact_goal_generation_even_with_full_permissions() -> Result<()> {
        use crate::profile_ipc::STDIO_ACTOR;
        use serde_json::{Value, json};

        let project = tempfile::tempdir()?;
        let profile = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let workspace = store.register_workspace(project.path())?;
        let files = WorkspaceFiles::open(workspace.clone())?;
        let new_goal = |key: &str| {
            let input =
                serde_json::from_value(json!({ "goalKey": key, "objective": "Edit fixture" }))
                    .unwrap();
            store.run_goal(&workspace.id, STDIO_ACTOR, input)
        };
        let goal = new_goal("mutation-owner")?;
        let other = new_goal("different-goal")?;
        let id = goal["goalId"].as_str().expect("goal ID");
        let proof = |goal: &Value| {
            json!({
                "goalId": goal["goalId"], "leaseToken": goal["leaseToken"],
                "leaseGeneration": goal["leaseGeneration"]
            })
        };
        let database = store.connection()?;
        database.execute_batch(
            "CREATE TABLE goal_scheduled_continuations (goal_id TEXT NOT NULL, status TEXT NOT NULL);
             CREATE TABLE goal_fenced_mutation_calls (goal_id TEXT NOT NULL, completed_at TEXT);
             INSERT INTO settings VALUES ('stdio_permission_profile', 'full');"
        )?;
        database.execute(
            "INSERT INTO goal_scheduled_continuations VALUES (?1, 'scheduled')",
            [id],
        )?;
        drop(database);

        let call = |file: &str, lease: Option<Value>, approval: Option<String>| {
            let request = serde_json::from_value(json!({
                "path": file, "content": "verified write", "userConfirmed": true,
                "goalLease": lease, "approvalId": approval,
            }))
            .unwrap();
            write(&store, &files, STDIO_ACTOR, request)
        };
        assert!(matches!(
            call("new.md", None, None),
            Err(RuntimeError::Conflict(_))
        ));
        assert!(matches!(
            call("new.md", Some(proof(&other)), None),
            Err(RuntimeError::Conflict(_))
        ));
        let mut wrong = proof(&goal);
        wrong["leaseToken"] = "a-different-token".into();
        assert!(matches!(
            call("new.md", Some(wrong), None),
            Err(RuntimeError::Conflict(_))
        ));
        assert!(call("new.md", Some(proof(&goal)), None)?.created);
        assert_eq!(
            std::fs::read_to_string(project.path().join("new.md"))?,
            "verified write"
        );

        let database = store.connection()?;
        database.execute(
            "INSERT INTO goal_fenced_mutation_calls VALUES (?1, NULL)",
            [id],
        )?;
        drop(database);
        assert!(matches!(
            call("blocked.md", Some(proof(&goal)), None),
            Err(RuntimeError::Conflict(_))
        ));
        assert!(!project.path().join("blocked.md").exists());
        let database = store.connection()?;
        database.execute_batch(
            "UPDATE goal_fenced_mutation_calls SET completed_at = '2026-11-30T00:00:00Z';
             DELETE FROM settings WHERE key = 'stdio_permission_profile';",
        )?;
        drop(database);
        let Err(RuntimeError::ApprovalRequired(approval)) =
            call("queued.md", Some(proof(&goal)), None)
        else {
            panic!("expected a generation-bound local approval");
        };
        decide(&store, Uuid::parse_str(&approval).unwrap(), true)?;
        let replacement = "the replacement fixture goal lease token";
        let replacement_hash = hex::encode(Sha256::digest(replacement));
        store.connection()?.execute(
            "UPDATE goals SET lease_generation = lease_generation + 1, lease_token_hash = ?2 WHERE id = ?1",
            (id, replacement_hash),
        )?;
        assert!(matches!(
            call("queued.md", Some(proof(&goal)), Some(approval.clone())),
            Err(RuntimeError::Conflict(_))
        ));
        let mut current = proof(&goal);
        current["leaseGeneration"] = (goal["leaseGeneration"].as_i64().unwrap() + 1).into();
        current["leaseToken"] = replacement.into();
        assert!(matches!(
            call("queued.md", Some(current.clone()), Some(approval)),
            Err(RuntimeError::Denied(_))
        ));
        assert!(!project.path().join("queued.md").exists());

        let checkpoint = serde_json::from_value(json!({
            "goalId": id, "leaseToken": replacement, "expectedRevision": goal["revision"],
            "currentPhase": "Validated", "nextAction": "Resume this Goal", "summary": "Hand off verified work",
            "blockers": [], "evidence": [], "stepUpdates": [], "releaseLease": true,
        })).unwrap();
        let state = store.checkpoint_goal(&workspace.id, STDIO_ACTOR, checkpoint)?;
        assert_eq!(state["currentPhase"], "Validated");
        assert!(matches!(
            call("queued.md", Some(current), None),
            Err(RuntimeError::Conflict(_))
        ));
        Ok(())
    }

    #[test]
    fn full_bypass_skips_write_and_protected_file_approvals() -> Result<()> {
        use crate::profile_ipc::STDIO_ACTOR;

        let project = tempfile::tempdir()?;
        let profile = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let workspace = store.register_workspace(project.path())?;
        let files = WorkspaceFiles::open(workspace)?;
        let request = |path: &str| WriteFile {
            workspace_id: None,
            path: PathBuf::from(path),
            content: "bypass\n".to_owned(),
            _user_confirmed: false,
            expected_sha256: None,
            require_approval: false,
            approval_id: None,
            goal_lease: None,
        };
        {
            let connection = store.connection()?;
            crate::store::write_setting(&connection, "stdio_permission_profile", "safe")?;
        }
        assert!(matches!(
            write(&store, &files, STDIO_ACTOR, request("notes.md")),
            Err(RuntimeError::ApprovalRequired(_))
        ));
        {
            let connection = store.connection()?;
            crate::store::write_setting(&connection, "unrestricted_mode", "true")?;
        }
        assert!(matches!(
            write(&store, &files, STDIO_ACTOR, request("notes.md")),
            Err(RuntimeError::ApprovalRequired(_))
        ));
        {
            let connection = store.connection()?;
            crate::store::write_setting(&connection, "stdio_full_bypass_all", "true")?;
        }
        assert!(matches!(
            write(&store, &files, STDIO_ACTOR, request("notes.md")),
            Err(RuntimeError::ApprovalRequired(_))
        ));
        {
            let connection = store.connection()?;
            crate::store::write_setting(&connection, "stdio_permission_profile", "full")?;
        }
        let written = write(&store, &files, STDIO_ACTOR, request("notes.md"))?;
        assert!(written.created);
        assert_eq!(
            std::fs::read_to_string(project.path().join("notes.md"))?,
            "bypass\n"
        );
        let protected = write(&store, &files, STDIO_ACTOR, request("package.json"))?;
        assert!(protected.created);
        assert_eq!(
            std::fs::read_to_string(project.path().join("package.json"))?,
            "bypass\n"
        );
        Ok(())
    }
}
