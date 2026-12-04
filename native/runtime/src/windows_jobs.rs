//! Local jobs bound to an Engineering Goal and observed by the Windows service.

use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    Result, RuntimeError,
    engineering::{self, InspectDiff},
    files::WorkspaceFiles,
    git::{self, SourceState},
    goals,
    profile_ipc::{self, STDIO_ACTOR},
    store::Store,
    windows_process_authority::{
        Authority, Binding, Observation, Operation, OperationKind, verified_application,
    },
};

const PROVIDER: &str = "windows-containment-v3";
const MAX_OUTPUT: u32 = 64 * 1024;
const MAX_INPUT: u64 = 32 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    client: Client,
    access: InspectDiff,
    job_id: Uuid,
    action: Action,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Client {
    Stdio,
    Desktop,
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Action {
    Run {
        gate_id: Gate,
        executable: PathBuf,
        #[serde(default)]
        arguments: Vec<String>,
        timeout_ms: u32,
    },
    Inspect,
    Cancel,
    Record,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Gate {
    FocusedValidation,
    Integration,
    RestartPersistence,
}

impl Gate {
    fn id(&self) -> &'static str {
        match self {
            Self::FocusedValidation => "focused_validation",
            Self::Integration => "integration",
            Self::RestartPersistence => "restart_persistence",
        }
    }
}

struct Job {
    binding: Binding,
    operation: Operation,
    gate_id: String,
    policy_digest: String,
    source: SourceState,
    intent_revision: i64,
    state: String,
    exit_code: Option<i32>,
    output_digest: Option<String>,
}

impl Job {
    fn terminal(&self) -> bool {
        matches!(self.state.as_str(), "not_started" | "completed" | "failed")
    }

    fn summary(&self) -> Value {
        json!({
            "jobId": self.binding.task_id, "provider": PROVIDER, "gateId": self.gate_id,
            "state": self.state, "sourceDigest": self.source.digest, "exitCode": self.exit_code,
            "outputDigest": self.output_digest,
        })
    }
}

pub async fn handle(data: &Path, workspace: &Path, input: impl Read) -> Result<Value> {
    let mut body = Zeroizing::new(Vec::new());
    input.take(MAX_INPUT + 1).read_to_end(&mut body)?;
    if body.len() as u64 > MAX_INPUT {
        return Err(RuntimeError::Limit(
            "The Engineering job request is too large".to_owned(),
        ));
    }
    let request: Request = serde_json::from_slice(&body)
        .map_err(|_| RuntimeError::Input("Invalid Engineering job request".to_owned()))?;
    drop(body);
    let store = Store::open(data)?;
    let workspace = dunce::canonicalize(workspace)?;
    let files = WorkspaceFiles::open(profile_ipc::active_workspace(&store, Some(&workspace))?)?;
    let actor = match request.client {
        Client::Stdio => STDIO_ACTOR,
        Client::Desktop => "desktop-mcp-http",
    };
    execute(&store, &files, actor, request).await
}

async fn execute(
    store: &Store,
    files: &WorkspaceFiles,
    actor: &str,
    request: Request,
) -> Result<Value> {
    let workspace = &files.workspace().id;
    let id = request.job_id.to_string();
    let access = request.access;
    let context = store.engineering_observation_context(workspace, actor, &access)?;
    let prior = load_job(store, workspace, actor, &access.goal_id, &id)?;
    if let Action::Run {
        gate_id,
        executable,
        arguments,
        timeout_ms,
    } = request.action
    {
        let mut operation = operation(
            &files.workspace().real_root_path,
            &executable,
            arguments,
            timeout_ms,
        )?;
        if let Some(job) = prior {
            // Keep the environment captured when the attempt was first registered.
            operation.environment = job.operation.environment.clone();
            if job.gate_id != gate_id.id()
                || serde_json::to_vec(&job.operation).ok() != serde_json::to_vec(&operation).ok()
            {
                return Err(conflict("This job ID already belongs to a different check"));
            }
            return observe_existing(store, job, false).await;
        }
        let mutation = store.enter_unleased_mutation(workspace)?;
        let prepared = engineering::prepare_scoped(
            store,
            files,
            &context.objective,
            context.scoped_path.as_deref(),
        )?;
        if !prepared.enabled || prepared.policy_digest != context.policy_digest {
            return Err(conflict("The Engineering policy changed before the check"));
        }
        let source = git::source_state(files)?;
        let authority = Authority::open()?;
        let job = reserve(
            store,
            workspace,
            actor,
            &access,
            id,
            gate_id.id(),
            operation,
            source,
            context.policy_digest,
        )?;
        // The persisted active-job row now replaces the live admission lock.
        drop(mutation);
        let ready = authority.prepare(&job.binding, &job.operation).await;
        let result = match ready {
            Ok(Observation::Prepared) => {
                if store
                    .engineering_observation_context(workspace, actor, &access)
                    .is_ok()
                {
                    authority.launch(&job.binding, &job.operation).await
                } else {
                    authority
                        .abort_before_launch(&job.binding, &job.operation)
                        .await
                }
            }
            observed => observed,
        };
        return save_observation(store, &authority, job, result).await;
    }
    let job =
        prior.ok_or_else(|| RuntimeError::NotFound("Engineering job was not found".to_owned()))?;
    match request.action {
        Action::Inspect => observe_existing(store, job, false).await,
        Action::Cancel => observe_existing(store, job, true).await,
        Action::Record => {
            let _mutation = store.enter_unleased_mutation(workspace)?;
            if crate::jobs::active_in_workspace(&*store.connection()?, workspace)?
                || store.legacy_writer_is_active(workspace)?
            {
                return Err(conflict(
                    "Workspace work is still active; record the gate after it settles",
                ));
            }
            if job.state != "completed" || job.exit_code != Some(0) || job.output_digest.is_none() {
                return Err(conflict("This check has no verified successful result"));
            }
            let prepared = engineering::prepare_scoped(
                store,
                files,
                &context.objective,
                context.scoped_path.as_deref(),
            )?;
            let source = git::source_state(files)?;
            if !prepared.enabled
                || prepared.policy_digest != job.policy_digest
                || source.digest != job.source.digest
            {
                return Err(conflict("The policy or source changed after the check"));
            }
            store.record_engineering_gate(
                workspace,
                actor,
                access,
                goals::GateReceipt {
                    gate_id: &job.gate_id,
                    policy_digest: &job.policy_digest,
                    intent_revision: job.intent_revision,
                    result: job.summary(),
                    source: goals::GateSource::Process,
                },
            )
        }
        Action::Run { .. } => unreachable!(),
    }
}

fn operation(
    cwd: &Path,
    executable: &Path,
    args: Vec<String>,
    timeout_ms: u32,
) -> Result<Operation> {
    if !executable.is_absolute()
        || !(100..=3_600_000).contains(&timeout_ms)
        || args.len() > 96
        || args.iter().any(|argument| argument.contains('\0'))
        || args.iter().map(String::len).sum::<usize>() > 16 * 1024
    {
        return Err(RuntimeError::Input(
            "Choose an absolute executable path and a bounded command".to_owned(),
        ));
    }
    let executable = verified_application(executable)?;
    let environment: BTreeMap<_, _> = std::env::vars_os()
        .filter_map(|(name, value)| {
            let name = name.into_string().ok()?;
            let allowed = matches!(
                name.to_ascii_lowercase().as_str(),
                "systemroot"
                    | "windir"
                    | "systemdrive"
                    | "comspec"
                    | "path"
                    | "pathext"
                    | "temp"
                    | "tmp"
                    | "userprofile"
                    | "appdata"
                    | "localappdata"
                    | "programfiles"
                    | "programw6432"
                    | "programdata"
                    | "cargo_home"
                    | "rustup_home"
            );
            if !allowed {
                return None;
            }
            Some((name, value.into_string().ok()?))
        })
        .collect();
    Ok(Operation {
        kind: OperationKind::RunProcess,
        executable,
        args,
        cwd: cwd.to_owned(),
        timeout_ms,
        windows_verbatim_arguments: false,
        environment,
        maximum_output_bytes: MAX_OUTPUT,
    })
}

#[allow(clippy::too_many_arguments)]
fn reserve(
    store: &Store,
    workspace: &str,
    actor: &str,
    access: &InspectDiff,
    id: String,
    gate_id: &str,
    operation: Operation,
    source: SourceState,
    policy_digest: String,
) -> Result<Job> {
    let mut database = store.connection()?;
    let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let intent_revision = goals::check_job_admission(
        &transaction,
        workspace,
        actor,
        access,
        gate_id,
        &policy_digest,
    )?;
    if store.desktop_processes.blocks_workspace_mutation(workspace) {
        return Err(conflict(
            "A Desktop managed process is still active in this workspace",
        ));
    }
    if store.legacy_writer_is_active(workspace)? {
        return Err(conflict(
            "A writer from the previous profile still owns this workspace",
        ));
    }
    if crate::jobs::active_in_workspace(&transaction, workspace)? {
        return Err(conflict(
            "An Engineering check is already in progress in this workspace",
        ));
    }
    let operation_json = encode(&operation)?;
    let digest = Sha256::digest(encode(&json!({
        "operation": operation, "goal": access.goal_id, "source": source.digest, "gate": gate_id,
    }))?.as_bytes());
    let binding = Binding {
        task_id: id,
        reservation_id: Uuid::new_v4().to_string(),
        attempt_id: Uuid::new_v4().to_string(),
        generation: 1,
        request_digest: hex::encode(digest),
        owner_client_id: actor.to_owned(),
        owner_session_id: Uuid::new_v4().to_string(),
        workspace_id: workspace.to_owned(),
    };
    transaction.execute(
        "INSERT INTO native_engineering_jobs (id, goal_id, workspace_id, owner_client, gate_id, provider,
           binding_json, operation_json, policy_digest, source_commit, source_digest, user_intent_revision, state, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'submitting',
           strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
        params![binding.task_id, access.goal_id, workspace, actor, gate_id, PROVIDER, encode(&binding)?, operation_json,
            policy_digest, source.commit, source.digest, intent_revision],
    )?;
    transaction.commit()?;
    Ok(Job {
        binding,
        operation,
        gate_id: gate_id.to_owned(),
        policy_digest,
        source,
        intent_revision,
        state: "submitting".to_owned(),
        exit_code: None,
        output_digest: None,
    })
}

fn load_job(
    store: &Store,
    workspace: &str,
    actor: &str,
    goal: &str,
    id: &str,
) -> Result<Option<Job>> {
    let database = store.connection()?;
    get_job(&database, workspace, actor, goal, id)
}

fn get_job(
    database: &Connection,
    workspace: &str,
    actor: &str,
    goal: &str,
    id: &str,
) -> Result<Option<Job>> {
    let row = database.query_row(
        "SELECT binding_json, operation_json, gate_id, policy_digest, source_commit, source_digest,
            user_intent_revision, state, exit_code, output_digest
         FROM native_engineering_jobs WHERE id = ?1 AND workspace_id = ?2 AND owner_client = ?3 AND goal_id = ?4 AND provider = ?5",
        params![id, workspace, actor, goal, PROVIDER],
        |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get(2)?, row.get(3)?,
                row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?, row.get(9)?))
        },
    ).optional()?;
    let Some((
        binding_json,
        operation_json,
        gate_id,
        policy_digest,
        commit,
        digest,
        intent_revision,
        state,
        exit_code,
        output_digest,
    )) = row
    else {
        return Ok(None);
    };
    let binding: Binding =
        serde_json::from_str(&binding_json).map_err(|_| RuntimeError::Unavailable)?;
    if binding.task_id != id
        || binding.workspace_id != workspace
        || binding.owner_client_id != actor
    {
        return Err(RuntimeError::Unavailable);
    }
    Ok(Some(Job {
        binding,
        operation: serde_json::from_str(&operation_json).map_err(|_| RuntimeError::Unavailable)?,
        gate_id,
        policy_digest,
        source: SourceState { commit, digest },
        intent_revision,
        state,
        exit_code,
        output_digest,
    }))
}

/// Select a bounded batch independently of the service. A damaged row
/// stays fenced but must not starve other jobs behind it in the scan.
fn maintenance_batch(store: &Store, after: &str) -> Result<(Vec<Job>, String)> {
    let ids = {
        let database = store.connection()?;
        let mut statement = database.prepare(
            "SELECT id, workspace_id, owner_client, goal_id FROM native_engineering_jobs
             WHERE provider = ?1 AND state IN ('submitting', 'running', 'unknown')
             AND id > ?2 ORDER BY id LIMIT 4",
        )?;
        statement
            .query_map(params![PROVIDER, after], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let next = if ids.len() == 4 {
        ids.last().unwrap().0.clone()
    } else {
        String::new()
    };
    let mut jobs = Vec::with_capacity(ids.len());
    for (id, workspace, actor, goal) in &ids {
        // Never mutate a job whose exact persisted identity cannot be decoded.
        // The scan wraps around, so a later pass can retry that row.
        if let Ok(Some(job)) = load_job(store, workspace, actor, goal, id)
            && !job.terminal()
        {
            jobs.push(job);
        }
    }
    Ok((jobs, next))
}

/// Bounded read-only observation of durable native jobs. This runs in the
/// profile owner, not an MCP request. Missing or uncertain service proof never
/// clears a workspace's active-job fence, and no work is replayed or cancelled.
pub(crate) async fn reconcile_terminal_jobs(store: &Store, after: &str) -> Result<String> {
    let (jobs, next) = maintenance_batch(store, after)?;
    if jobs.is_empty() {
        return Ok(next);
    }
    let authority = Authority::open()?;
    for job in jobs {
        let Ok(observation) = authority.inspect(&job.binding).await else {
            continue;
        };
        let output_digest = if matches!(
            observation,
            Observation::Terminal {
                completed: true,
                exit_code: 0
            }
        ) {
            // The service may still be finalizing output or temporarily fail.
            // Do not downgrade a successful job or clear its fence yet.
            match authority.output(&job.binding, MAX_OUTPUT as usize).await {
                Ok(output) => {
                    let mut digest = Sha256::new();
                    digest.update((output.stdout.len() as u64).to_le_bytes());
                    digest.update(&output.stdout);
                    digest.update(&output.stderr);
                    Some(hex::encode(digest.finalize()))
                }
                Err(_) => continue,
            }
        } else {
            None
        };
        if let Some((state, exit_code)) =
            maintenance_terminal(&observation, output_digest.is_some())
        {
            let database = store.connection()?;
            database.execute(
                "UPDATE native_engineering_jobs SET state = ?2, exit_code = ?3, output_digest = ?4,
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                 WHERE id = ?1 AND binding_json = ?5 AND state IN ('submitting', 'running', 'unknown')",
                params![job.binding.task_id, state, exit_code, output_digest, encode(&job.binding)?],
            )?;
        }
    }
    Ok(next)
}

fn maintenance_terminal(
    observation: &Observation,
    output_verified: bool,
) -> Option<(&'static str, Option<i32>)> {
    match observation {
        Observation::NotStarted => Some(("not_started", None)),
        Observation::Terminal {
            completed: true,
            exit_code: 0,
        } if output_verified => Some(("completed", Some(0))),
        Observation::Terminal {
            completed: true,
            exit_code: 0,
        } => None,
        Observation::Terminal { exit_code, .. } => Some(("failed", Some(*exit_code))),
        _ => None,
    }
}

#[cfg(test)]
mod maintenance_tests {
    use super::*;

    #[test]
    fn unreadable_job_does_not_starve_other_durable_jobs() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let root = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        for index in 0..5 {
            let path = root.path().join(index.to_string());
            std::fs::create_dir(&path)?;
            let workspace = store.register_workspace(&path)?.id;
            let goal = store.run_goal(
                &workspace,
                "fixture-client",
                serde_json::from_value(json!({
                    "goalKey": "fixture", "objective": "Verify reconciliation"
                }))
                .unwrap(),
            )?;
            let id = format!("job-{index}");
            let binding = Binding {
                task_id: id.clone(),
                reservation_id: Uuid::new_v4().to_string(),
                attempt_id: Uuid::new_v4().to_string(),
                generation: 1,
                request_digest: "a".repeat(64),
                owner_client_id: "fixture-client".to_owned(),
                owner_session_id: "fixture-session".to_owned(),
                workspace_id: workspace.clone(),
            };
            let operation = Operation {
                kind: OperationKind::RunProcess,
                executable: path.join("fixture.exe"),
                args: vec![],
                cwd: path,
                timeout_ms: 1000,
                windows_verbatim_arguments: false,
                environment: BTreeMap::new(),
                maximum_output_bytes: MAX_OUTPUT,
            };
            let binding_json = if index == 0 {
                "unreadable".to_owned()
            } else {
                encode(&binding)?
            };
            store.connection()?.execute(
                "INSERT INTO native_engineering_jobs (id, goal_id, workspace_id, owner_client,
                    gate_id, provider, binding_json, operation_json, policy_digest, source_digest,
                    user_intent_revision, state, created_at, updated_at)
                 VALUES (?1, ?2, ?3, 'fixture-client', 'focused_validation', ?4, ?5, ?6,
                    'fixture', 'fixture', 1, 'unknown', 'fixture', 'fixture')",
                params![
                    id,
                    goal["goalId"].as_str().unwrap(),
                    workspace,
                    PROVIDER,
                    binding_json,
                    encode(&operation)?
                ],
            )?;
        }
        let (first, cursor) = maintenance_batch(&store, "")?;
        assert_eq!(
            first
                .iter()
                .map(|job| job.binding.task_id.as_str())
                .collect::<Vec<_>>(),
            vec!["job-1", "job-2", "job-3"]
        );
        assert_eq!(cursor, "job-3");
        let (second, cursor) = maintenance_batch(&store, &cursor)?;
        assert_eq!(second[0].binding.task_id, "job-4");
        assert!(cursor.is_empty());
        let state: String = store.connection()?.query_row(
            "SELECT state FROM native_engineering_jobs WHERE id='job-0'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(state, "unknown");
        Ok(())
    }

    #[test]
    fn disconnected_job_requires_authenticated_terminal_and_success_output() {
        assert_eq!(maintenance_terminal(&Observation::Prepared, false), None);
        assert_eq!(
            maintenance_terminal(&Observation::Running { pid: 42 }, false),
            None
        );
        assert_eq!(maintenance_terminal(&Observation::Unknown, false), None);
        assert_eq!(
            maintenance_terminal(
                &Observation::Terminal {
                    completed: false,
                    exit_code: 1
                },
                false
            ),
            Some(("failed", Some(1)))
        );
        assert_eq!(
            maintenance_terminal(
                &Observation::Terminal {
                    completed: true,
                    exit_code: 0
                },
                false
            ),
            None
        );
        assert_eq!(
            maintenance_terminal(
                &Observation::Terminal {
                    completed: true,
                    exit_code: 0
                },
                true
            ),
            Some(("completed", Some(0)))
        );
        assert_eq!(
            maintenance_terminal(&Observation::NotStarted, false),
            Some(("not_started", None))
        );
    }
}

async fn observe_existing(store: &Store, job: Job, cancel: bool) -> Result<Value> {
    if job.terminal() {
        return Ok(job.summary());
    }
    let authority = Authority::open()?;
    let observed = if cancel {
        match authority.cancel(&job.binding).await {
            Ok(value @ (Observation::NotStarted | Observation::Terminal { .. })) => Ok(value),
            Ok(Observation::Prepared) | Err(_) => {
                authority
                    .abort_before_launch(&job.binding, &job.operation)
                    .await
            }
            result => result,
        }
    } else {
        authority.inspect(&job.binding).await
    };
    save_observation(store, &authority, job, observed).await
}

async fn save_observation(
    store: &Store,
    authority: &Authority,
    mut job: Job,
    observed: Result<Observation>,
) -> Result<Value> {
    let diagnostic = match &observed {
        Err(RuntimeError::WindowsService { code, message }) => {
            Some(json!({ "code": code, "message": message }))
        }
        _ => None,
    };
    let (state, exit_code, output_digest) = match observed {
        Ok(Observation::Running { .. }) => ("running", None, None),
        Ok(Observation::NotStarted) => ("not_started", None, None),
        Ok(Observation::Terminal {
            completed,
            exit_code,
        }) => {
            let output_digest = if completed && exit_code == 0 {
                authority
                    .output(&job.binding, MAX_OUTPUT as usize)
                    .await
                    .ok()
                    .map(|output| {
                        let mut digest = Sha256::new();
                        digest.update((output.stdout.len() as u64).to_le_bytes());
                        digest.update(&output.stdout);
                        digest.update(&output.stderr);
                        hex::encode(digest.finalize())
                    })
            } else {
                None
            };
            // Use the same terminal rule as background reconciliation. A
            // successful process is not a failed check simply because its
            // output is still being finalized or the output RPC failed.
            let observation = Observation::Terminal {
                completed,
                exit_code,
            };
            match maintenance_terminal(&observation, output_digest.is_some()) {
                Some((state, exit_code)) => (state, exit_code, output_digest),
                None => ("unknown", None, None),
            }
        }
        _ => ("unknown", None, None),
    };
    let database = store.connection()?;
    database.execute(
        "UPDATE native_engineering_jobs SET state = ?2, exit_code = ?3, output_digest = ?4,
            updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
         WHERE id = ?1 AND state IN ('submitting', 'running', 'unknown')",
        params![job.binding.task_id, state, exit_code, output_digest],
    )?;
    (job.state, job.exit_code, job.output_digest) = database.query_row(
        "SELECT state, exit_code, output_digest FROM native_engineering_jobs WHERE id = ?1",
        [&job.binding.task_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let mut summary = job.summary();
    if let Some(diagnostic) = diagnostic {
        summary["diagnostic"] = diagnostic;
    }
    Ok(summary)
}

fn encode(value: &impl serde::Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(|_| RuntimeError::Unavailable)
}

fn conflict(message: &str) -> RuntimeError {
    RuntimeError::Conflict(message.to_owned())
}
