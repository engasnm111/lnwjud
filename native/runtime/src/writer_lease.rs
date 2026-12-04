//! Durable native workspace writer ownership.
//! An invocation reservation is never cleared merely because its lease expires.
//! The transport must settle the exact reservation after verified termination.
//! Synchronous MCP file changes hold the live workspace lock for the entire
//! operation. Protected process reservations remain independent of that lock.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use crate::{Result, RuntimeError, store::Store};

const GRACE_MS: i64 = 60_000;

/// Live admission across native profile owners and separate Engineering CLI
/// processes. Lock files are stable and never unlinked by admission. This is
/// not durable termination evidence after a process or host crash.
pub(crate) struct MutationGate {
    directory: std::path::PathBuf,
}

pub(crate) struct MutationPermit {
    _lock: std::fs::File,
    _profile: std::fs::File,
}

#[cfg(unix)]
impl Drop for MutationPermit {
    fn drop(&mut self) {
        // A child created concurrently with this operation can briefly keep
        // the lock's open file description alive between fork and exec.
        // Release ownership now so that descriptor cannot prolong admission.
        let _ = self._lock.unlock();
        let _ = self._profile.unlock();
    }
}

impl MutationGate {
    pub(crate) fn new(profile: &std::path::Path) -> Self {
        Self {
            directory: profile.join("workspace-mutation-locks"),
        }
    }

    fn open_lock(&self, name: &str) -> Result<std::fs::File> {
        use std::fs::{self, OpenOptions};
        fs::create_dir_all(&self.directory)?;
        if dunce::canonicalize(&self.directory)? != self.directory {
            return Err(conflict("Workspace mutation lock directory is linked"));
        }
        #[cfg(windows)]
        let _directories = crate::windows_process_authority::pin_directories(&self.directory)?;
        let path = self.directory.join(name);
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW).mode(0o600);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
            };
            options
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
        }
        let lock = options.open(&path)?;
        if !crate::profiles::is_regular(&lock.metadata()?) {
            return Err(conflict("Workspace mutation lock is not a regular file"));
        }
        Ok(lock)
    }

    pub(crate) fn block_for_update(&self) -> Result<std::fs::File> {
        let lock = self.open_lock("profile-update.lock")?;
        match lock.try_lock() {
            Ok(()) => Ok(lock),
            Err(std::fs::TryLockError::WouldBlock) => Err(conflict(
                "Another native workspace mutation prevents safe updating",
            )),
            Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
        }
    }

    fn try_profile_shared(&self) -> Result<Option<std::fs::File>> {
        use std::fs::TryLockError;
        let profile = self.open_lock("profile-update.lock")?;
        match profile.try_lock_shared() {
            Ok(()) => Ok(Some(profile)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    fn profile_shared(&self) -> Result<std::fs::File> {
        self.try_profile_shared()?
            .ok_or_else(|| conflict("A profile update or restore is in progress"))
    }

    pub(crate) fn try_enter(&self, workspace: &str) -> Result<Option<MutationPermit>> {
        use std::fs::TryLockError;
        let Some(profile) = self.try_profile_shared()? else {
            return Ok(None);
        };
        let lock = self.open_lock(&format!("{}.lock", hash(workspace)))?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(MutationPermit {
                _lock: lock,
                _profile: profile,
            })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    pub(crate) fn enter(&self, workspace: &str) -> Result<MutationPermit> {
        self.try_enter(workspace)?
            .ok_or_else(|| conflict("Another workspace mutation is in progress"))
    }
}

#[derive(Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Proof {
    #[schemars(with = "String")]
    pub lease_id: Uuid,
    #[schemars(length(min = 1, max = 256))]
    pub lease_token: String,
    #[schemars(range(min = 1))]
    pub generation: i64,
}

struct Lease {
    generation: i64,
    id: Option<String>,
    hash: Option<String>,
    client: Option<String>,
    session: Option<String>,
    expires: i64,
    activity: i64,
}

fn conflict(message: &str) -> RuntimeError {
    RuntimeError::Conflict(message.to_owned())
}

pub(crate) fn prepare_schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS native_writer_leases (
            workspace_id TEXT PRIMARY KEY REFERENCES workspaces(id) ON DELETE RESTRICT,
            generation INTEGER NOT NULL,
            lease_id TEXT, token_hash TEXT, owner_client TEXT, owner_session TEXT,
            expires_ms INTEGER NOT NULL, activity_ms INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS native_writer_calls (
            call_id TEXT PRIMARY KEY,
            workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE RESTRICT,
            generation INTEGER NOT NULL,
            owner_client TEXT NOT NULL, owner_session TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS native_writer_calls_workspace
            ON native_writer_calls(workspace_id);",
    )?;
    Ok(())
}

fn now_ms() -> i64 {
    (OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}

fn timestamp(ms: i64) -> Result<String> {
    OffsetDateTime::UNIX_EPOCH
        .checked_add(Duration::milliseconds(ms))
        .ok_or(RuntimeError::Unavailable)?
        .format(&Rfc3339)
        .map_err(|_| RuntimeError::Unavailable)
}

fn expiry(now: i64, ttl: u64) -> Result<i64> {
    if !(30..=3600).contains(&ttl) {
        return Err(RuntimeError::Input(
            "Writer lease TTL must be between 30 and 3600 seconds".to_owned(),
        ));
    }
    Ok(now + ttl as i64 * 1000)
}

fn hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn read(db: &Connection, workspace: &str) -> Result<Option<Lease>> {
    Ok(db.query_row(
        "SELECT generation, lease_id, token_hash, owner_client, owner_session, expires_ms, activity_ms
         FROM native_writer_leases WHERE workspace_id=?1",
        [workspace],
        |row| Ok(Lease {
            generation: row.get(0)?, id: row.get(1)?, hash: row.get(2)?,
            client: row.get(3)?, session: row.get(4)?,
            expires: row.get(5)?, activity: row.get(6)?,
        }),
    ).optional()?)
}

fn active_calls(db: &Connection, workspace: &str) -> Result<i64> {
    Ok(db.query_row(
        "SELECT count(*) FROM native_writer_calls WHERE workspace_id=?1",
        [workspace],
        |row| row.get(0),
    )?)
}

/// An update must not cross a live lease or an invocation whose termination
/// has not been verified, even if the process-local lock has been lost.
pub(crate) fn blocks_profile_update(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_writer_calls)
         OR EXISTS(SELECT 1 FROM native_writer_leases
            WHERE lease_id IS NOT NULL AND expires_ms > ?1)",
        [now_ms()],
        |row| row.get(0),
    )?)
}

/// A prior lease (even expired) still requires explicit release or a
/// new fenced generation. An unresolved call blocks every new writer.
pub(crate) fn blocks_unleased_mutation(db: &Connection, workspace: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_writer_calls WHERE workspace_id=?1)
         OR EXISTS(SELECT 1 FROM native_writer_leases WHERE workspace_id=?1
                   AND lease_id IS NOT NULL)",
        [workspace],
        |row| row.get(0),
    )?)
}

fn owned(row: &Lease, client: &str, session: &str, proof: &Proof) -> bool {
    !proof.lease_token.is_empty()
        && proof.lease_token.len() <= 256
        && row.generation == proof.generation
        && row.id.as_deref() == Some(proof.lease_id.to_string().as_str())
        && row.client.as_deref() == Some(client)
        && row.session.as_deref() == Some(session)
        && row.hash.as_deref() == Some(hash(&proof.lease_token).as_str())
}

fn require_workspace(db: &Connection, workspace: &str) -> Result<()> {
    let registered: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM workspaces WHERE id=?1 AND archived_at IS NULL)",
        [workspace],
        |row| row.get(0),
    )?;
    if !registered {
        return Err(RuntimeError::NotFound(
            "Active workspace was not found".to_owned(),
        ));
    }
    Ok(())
}

fn require_idle(db: &Connection, workspace: &str) -> Result<()> {
    require_workspace(db, workspace)?;
    if active_calls(db, workspace)? > 0 || crate::jobs::active_in_workspace(db, workspace)? {
        return Err(conflict(
            "A prior writer invocation still requires verified termination",
        ));
    }
    Ok(())
}

/// Authenticate a synchronous file operation under the same lock used by
/// acquisition, release and Desktop mutations. File recovery is handled by
/// the file operation itself. Async writers still need their own reservation.
pub(crate) fn enter_file_mutation(
    store: &Store,
    workspace: &str,
    client: &str,
    session: &str,
    proof: &Proof,
) -> Result<MutationPermit> {
    let permit = store.mutation_gate.enter(workspace)?;
    let mut db = store.connection()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_idle(&tx, workspace)?;
    let now = now_ms();
    if !read(&tx, workspace)?
        .is_some_and(|row| row.expires > now && owned(&row, client, session, proof))
    {
        return Err(conflict("Stale or foreign workspace writer lease"));
    }
    tx.execute(
        "UPDATE native_writer_leases SET activity_ms=?2 WHERE workspace_id=?1",
        params![workspace, now],
    )?;
    tx.commit()?;
    Ok(permit)
}

/// Read-only status without returning credentials or session secrets.
pub fn status(store: &Store, workspace: &str) -> Result<Value> {
    let db = store.connection()?;
    require_workspace(&db, workspace)?;
    let row = read(&db, workspace)?;
    let count = active_calls(&db, workspace)?;
    let legacy_blocked = store.legacy_writer_is_active(workspace)?;
    let job_blocked = crate::jobs::active_in_workspace(&db, workspace)?;
    let blocked = count > 0 || job_blocked || legacy_blocked;
    let now = now_ms();
    let mut value = json!({
        "workspaceId":workspace, "generation":row.as_ref().map_or(0, |r| r.generation),
        "activeCalls":count, "state":if blocked {"blocked"} else {"unleased"},
        "legacyWriterBlocked":legacy_blocked, "engineeringJobBlocked":job_blocked,
    });
    if let Some(row) = row.filter(|r| r.id.is_some()) {
        value["state"] = json!(if legacy_blocked || job_blocked {
            "blocked"
        } else if row.expires > now {
            "active"
        } else if blocked {
            "blocked"
        } else {
            "expired"
        });
        value["ownerClientId"] = json!(row.client);
        value["expiresAt"] = json!(timestamp(row.expires)?);
        value["lastActivityAt"] = json!(timestamp(row.activity)?);
        value["staleRecoveryEligibleAt"] = json!(timestamp(row.activity + GRACE_MS)?);
    }
    Ok(value)
}

/// Fence acquisition against existing workspace mutations and profile replacement.
/// Callers must not already hold the exclusive workspace mutation lock.
pub fn acquire(
    store: &Store,
    workspace: &str,
    client: &str,
    session: &str,
    ttl: u64,
    recover: bool,
) -> Result<Value> {
    // A live locally managed process may still hold the workspace lock even
    // after exiting. Refresh before admission, never after taking the DB lock.
    store.desktop_processes.refresh_all();
    store.mcp_processes.refresh_all();
    let _mutation = store.mutation_gate.enter(workspace)?;
    let now = now_ms();
    let expires = expiry(now, ttl)?;
    let mut db = store.connection()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_idle(&tx, workspace)?;
    if store.legacy_writer_is_active(workspace)? {
        return Err(conflict(
            "A writer from the previous profile still owns this workspace",
        ));
    }
    let previous = read(&tx, workspace)?;
    if let Some(row) = &previous
        && row.id.is_some()
        && row.expires > now
        && !(recover
            && row.client.as_deref() == Some(client)
            && row.session.as_deref() != Some(session)
            && row.activity > 0
            && now.saturating_sub(row.activity) >= GRACE_MS)
    {
        return Err(conflict(
            "Workspace writer lease is active; recovery is not eligible",
        ));
    }
    let generation = previous
        .map_or(0, |r| r.generation)
        .checked_add(1)
        .ok_or(RuntimeError::Unavailable)?;
    let id = Uuid::new_v4();
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    tx.execute("INSERT INTO native_writer_leases VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
        ON CONFLICT(workspace_id) DO UPDATE SET generation=excluded.generation,
        lease_id=excluded.lease_id,token_hash=excluded.token_hash,owner_client=excluded.owner_client,
        owner_session=excluded.owner_session,expires_ms=excluded.expires_ms,activity_ms=excluded.activity_ms",
        params![workspace,generation,id.to_string(),hash(&token),client,session,expires,now])?;
    tx.commit()?;
    Ok(
        json!({"leaseId":id,"leaseToken":token,"generation":generation,"expiresAt":timestamp(expires)?}),
    )
}

pub fn renew(
    store: &Store,
    workspace: &str,
    client: &str,
    session: &str,
    proof: &Proof,
    ttl: u64,
) -> Result<Value> {
    let _profile = store.mutation_gate.profile_shared()?;
    let now = now_ms();
    let expires = expiry(now, ttl)?;
    let mut db = store.connection()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_workspace(&tx, workspace)?;
    if !read(&tx, workspace)?.is_some_and(|row| owned(&row, client, session, proof)) {
        return Err(conflict("Stale or foreign workspace writer lease"));
    }
    tx.execute(
        "UPDATE native_writer_leases SET expires_ms=?2,activity_ms=?3 WHERE workspace_id=?1",
        params![workspace, expires, now],
    )?;
    tx.commit()?;
    Ok(json!({"expiresAt":timestamp(expires)?}))
}

pub fn release(
    store: &Store,
    workspace: &str,
    client: &str,
    session: &str,
    proof: &Proof,
) -> Result<Value> {
    store.desktop_processes.refresh_all();
    store.mcp_processes.refresh_all();
    let _mutation = store.mutation_gate.enter(workspace)?;
    let mut db = store.connection()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_workspace(&tx, workspace)?;
    if !read(&tx, workspace)?.is_some_and(|row| owned(&row, client, session, proof)) {
        return Err(conflict("Stale or foreign workspace writer lease"));
    }
    require_idle(&tx, workspace)?;
    tx.execute(
        "UPDATE native_writer_leases SET lease_id=NULL,token_hash=NULL,owner_client=NULL,
        owner_session=NULL,expires_ms=0,activity_ms=?2 WHERE workspace_id=?1",
        params![workspace, now_ms()],
    )?;
    tx.commit()?;
    Ok(json!({"workspaceId":workspace,"released":true,"generation":proof.generation}))
}

/// Pin a call atomically with its proof check. Dropping or losing the client
/// response does not remove the persisted reservation.
pub fn begin(
    store: &Store,
    workspace: &str,
    client: &str,
    session: &str,
    call: Uuid,
    proof: Option<&Proof>,
) -> Result<i64> {
    let _mutation = store.mutation_gate.enter(workspace)?;
    let mut db = store.connection()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_idle(&tx, workspace)?;
    if store.legacy_writer_is_active(workspace)? {
        return Err(conflict(
            "A writer from the previous profile still owns this workspace",
        ));
    }
    let row = read(&tx, workspace)?;
    let generation = row.as_ref().map_or(0, |r| r.generation);
    match row.filter(|r| r.id.is_some()) {
        Some(row)
            if row.expires > now_ms() && proof.is_some_and(|p| owned(&row, client, session, p)) => {
        }
        None if proof.is_none() => {}
        _ => {
            return Err(conflict(
                "Writer proof is missing, expired, stale or belongs to another session",
            ));
        }
    }
    tx.execute(
        "INSERT INTO native_writer_calls VALUES (?1,?2,?3,?4,?5)",
        params![call.to_string(), workspace, generation, client, session],
    )?;
    tx.execute(
        "UPDATE native_writer_leases SET activity_ms=?2 WHERE workspace_id=?1",
        params![workspace, now_ms()],
    )?;
    tx.commit()?;
    Ok(generation)
}

/// Only the host that owns the invocation may call this after verified settlement.
pub fn settle(
    store: &Store,
    workspace: &str,
    client: &str,
    session: &str,
    call: Uuid,
    generation: i64,
) -> Result<()> {
    let _profile = store.mutation_gate.profile_shared()?;
    let mut db = store.connection()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let changed = tx.execute(
        "DELETE FROM native_writer_calls WHERE call_id=?1 AND workspace_id=?2
        AND generation=?3 AND owner_client=?4 AND owner_session=?5",
        params![call.to_string(), workspace, generation, client, session],
    )?;
    if changed != 1 {
        return Err(conflict(
            "The writer reservation does not match the verified invocation",
        ));
    }
    tx.execute(
        "UPDATE native_writer_leases SET activity_ms=?2 WHERE workspace_id=?1 AND generation=?3",
        params![workspace, now_ms(), generation],
    )?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn ending_a_mutation_releases_locks_even_during_a_concurrent_fork() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let gate = &store.mutation_gate;
        let owner = gate.enter("workspace")?;
        assert!(gate.try_enter("workspace")?.is_none());
        assert!(gate.block_for_update().is_err());

        // Duplicates model the open file descriptions copied by a Unix fork.
        let inherited_workspace = owner._lock.try_clone()?;
        let inherited_profile = owner._profile.try_clone()?;
        drop(owner);
        assert!(gate.try_enter("workspace")?.is_some());
        assert!(gate.block_for_update().is_ok());
        drop((inherited_workspace, inherited_profile));
        Ok(())
    }

    #[test]
    fn lease_admission_cannot_cross_workspace_mutation_or_profile_replacement() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let other = Store::open(profile.path())?;
        let workspace = store.register_workspace(project.path())?.id;
        let mutation = other.mutation_gate.enter(&workspace)?;
        assert!(acquire(&store, &workspace, "client", "session", 60, false).is_err());
        drop(mutation);
        let proof: Proof =
            serde_json::from_value(acquire(&store, &workspace, "client", "session", 60, false)?)
                .unwrap();
        // A lease may expire while an update is getting ready. Do not permit
        // renewal or a new invocation after the profile fence is acquired.
        store
            .connection()?
            .execute("UPDATE native_writer_leases SET expires_ms=0", [])?;
        let replacement = other.mutation_gate.block_for_update()?;
        assert!(renew(&store, &workspace, "client", "session", &proof, 60).is_err());
        assert!(release(&store, &workspace, "client", "session", &proof).is_err());
        assert!(
            begin(
                &store,
                &workspace,
                "client",
                "session",
                Uuid::new_v4(),
                Some(&proof)
            )
            .is_err()
        );
        assert!(acquire(&store, &workspace, "client", "session", 60, false).is_err());
        drop(replacement);
        renew(&store, &workspace, "client", "session", &proof, 60)?;
        release(&store, &workspace, "client", "session", &proof)?;
        Ok(())
    }

    #[test]
    fn persisted_writer_lease_fences_exact_session_and_retains_inflight_calls() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let workspace = store.register_workspace(project.path())?.id;
        assert!(status(&store, "unknown-workspace").is_err());
        let unleased = Uuid::new_v4();
        let unleased_generation = begin(&store, &workspace, "client", "session", unleased, None)?;
        assert_eq!(unleased_generation, 0);
        assert_eq!(status(&store, &workspace)?["state"], "blocked");
        assert!(acquire(&store, &workspace, "client", "session", 60, false).is_err());
        settle(
            &store,
            &workspace,
            "client",
            "session",
            unleased,
            unleased_generation,
        )?;
        let acquired = acquire(&store, &workspace, "client", "session", 60, false)?;
        let proof: Proof = serde_json::from_value(acquired.clone()).unwrap();
        let mut forged = proof.clone();
        forged.lease_token = "wrong-token".to_owned();
        assert!(release(&store, &workspace, "client", "session", &forged).is_err());
        assert!(acquire(&store, &workspace, "client", "new", 60, true).is_err());
        let call = Uuid::new_v4();
        assert!(begin(&store, &workspace, "client", "foreign", call, Some(&proof)).is_err());
        assert!(begin(&store, &workspace, "client", "session", call, None).is_err());
        let generation = begin(&store, &workspace, "client", "session", call, Some(&proof))?;
        assert!(release(&store, &workspace, "client", "session", &proof).is_err());
        let reopened = Store::open(profile.path())?;
        assert_eq!(status(&reopened, &workspace)?["activeCalls"], 1);
        reopened
            .connection()?
            .execute("UPDATE native_writer_leases SET expires_ms=0", [])?;
        assert!(acquire(&reopened, &workspace, "other", "new", 60, false).is_err());
        assert!(settle(&reopened, &workspace, "client", "foreign", call, generation).is_err());
        settle(&reopened, &workspace, "client", "session", call, generation)?;
        renew(&reopened, &workspace, "client", "session", &proof, 60)?;
        let receipt = release(&reopened, &workspace, "client", "session", &proof)?;
        assert_eq!(
            receipt,
            json!({"workspaceId":workspace,"released":true,"generation":generation})
        );
        assert_eq!(status(&reopened, &workspace)?["state"], "unleased");
        assert!(
            !status(&reopened, &workspace)?
                .to_string()
                .contains(&proof.lease_token)
        );
        assert!(release(&reopened, &workspace, "client", "session", &proof).is_err());
        let next = acquire(&reopened, &workspace, "client", "new", 60, false)?;
        assert_eq!(next["generation"], generation + 1);
        assert!(renew(&reopened, &workspace, "client", "new", &proof, 60).is_err());
        Ok(())
    }
}
