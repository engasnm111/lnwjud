use super::*;
use std::{
    sync::{
        Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use uuid::Uuid;

const ACTIVE_LIMIT: usize = 4;
const GROUP_LIMIT: usize = 24;
const RETENTION: Duration = Duration::from_secs(15 * 60);
// Sessions own the lifetime. No prompts, CLI arguments or model replies go
// to the persistent task database or become visible to another connection.
static GROUPS: Mutex<Vec<Arc<Group>>> = Mutex::new(Vec::new());

#[derive(Clone)]
pub(super) struct Owner {
    store: Weak<Store>,
    pub(super) session: Weak<str>,
    pub(super) actor: String,
    pub(super) workspace: String,
    pub(super) root: PathBuf,
}

impl Owner {
    pub(super) fn new(
        store: &Arc<Store>,
        files: &WorkspaceFiles,
        actor: &str,
        session: &Arc<str>,
    ) -> Self {
        Self {
            store: Arc::downgrade(store),
            session: Arc::downgrade(session),
            actor: actor.into(),
            workspace: files.workspace().id.clone(),
            root: files.workspace().real_root_path.clone(),
        }
    }

    fn matches(&self, other: &Self) -> bool {
        self.store.ptr_eq(&other.store)
            && self.session.ptr_eq(&other.session)
            && self.actor == other.actor
            && self.workspace == other.workspace
            && self.root == other.root
    }

    pub(super) fn alive(&self) -> bool {
        self.session.strong_count() > 0
            && self
                .store
                .upgrade()
                .is_some_and(|store| !*store.update_shutdown.borrow())
    }

    pub(super) fn check(&self, kind: &str) -> Result<()> {
        if !self.alive() {
            return Err(RuntimeError::Unavailable);
        }
        let store = self.store.upgrade().ok_or(RuntimeError::Unavailable)?;
        tool_allowed(&store, kind)?;
        tool_allowed(&store, "codex_run")?;
        if kind != SINGLE {
            tool_allowed(&store, SINGLE)?;
        }
        if dunce::canonicalize(&self.root)? != self.root {
            return Err(RuntimeError::Denied("The selected project changed".into()));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Phase {
    Queued,
    Running,
    Stopping,
    Completed,
    Cancelled,
    Skipped,
    TimedOut,
    Failed,
}

impl Phase {
    pub(super) fn terminal(self) -> bool {
        !matches!(self, Self::Queued | Self::Running | Self::Stopping)
    }
}

struct Status {
    phase: Phase,
    events: Vec<String>,
    output: Option<String>,
}

pub(super) struct Job {
    id: String,
    pub(super) key: String,
    group: String,
    instruction_digest: [u8; 32],
    cancelled: AtomicBool,
    status: Mutex<Status>,
}

impl Job {
    fn new(group: &str, work: &Work) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            key: work.id.clone(),
            group: group.into(),
            instruction_digest: Sha256::digest(work.instruction.as_bytes()).into(),
            cancelled: AtomicBool::new(false),
            status: Mutex::new(Status {
                phase: Phase::Queued,
                events: vec!["queued".into()],
                output: None,
            }),
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, Status>> {
        self.status.lock().map_err(|_| RuntimeError::Unavailable)
    }

    pub(super) fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
    pub(super) fn phase(&self) -> Result<Phase> {
        Ok(self.lock()?.phase)
    }

    pub(super) fn cancel(&self) -> Result<()> {
        let mut state = self.lock()?;
        if !state.phase.terminal() && !self.cancelled.swap(true, Ordering::AcqRel) {
            state.phase = Phase::Stopping;
            state.events.push("cancellation_requested".into());
        }
        Ok(())
    }

    pub(super) fn begin(&self) -> Result<()> {
        let mut state = self.lock()?;
        if state.phase != Phase::Queued || self.cancelled() {
            return Err(RuntimeError::Unavailable);
        }
        state.phase = Phase::Running;
        state.events.push("running".into());
        Ok(())
    }

    pub(super) fn finish(&self, phase: Phase, output: Option<String>) {
        if let Ok(mut state) = self.lock()
            && !state.phase.terminal()
        {
            let phase = if self.cancelled() {
                Phase::Cancelled
            } else {
                phase
            };
            state.phase = phase;
            if phase == Phase::Completed {
                state.output = output;
            }
            state
                .events
                .push(json!(phase).as_str().unwrap_or("failed").to_owned());
        }
    }

    pub(super) fn snapshot(&self, include_output: bool) -> Result<Value> {
        let state = self.lock()?;
        let mut result = json!({"codexTaskId":self.id,"delegateId":self.group,"id":self.key,
            "state":state.phase,"terminal":state.phase.terminal(),"outputBytes":state.output.as_ref().map_or(0,String::len),
            "cancelRequested":self.cancelled(),"sandboxMode":"read-only"});
        if include_output && let Some(text) = &state.output {
            result["output"] = json!(text);
        }
        Ok(result)
    }

    pub(super) fn logs(&self, tail: usize, since: usize) -> Result<Value> {
        if !(1..=100).contains(&tail) {
            return Err(invalid("Choose 1 to 100 log lines"));
        }
        let state = self.lock()?;
        let lines = state
            .events
            .iter()
            .map(|line| ("lifecycle", line.as_str()))
            .chain(
                state
                    .output
                    .as_deref()
                    .into_iter()
                    .flat_map(str::lines)
                    .map(|line| ("stdout", line)),
            );
        let mut rows = std::collections::VecDeque::new();
        let mut count = 0;
        for (source, text) in lines {
            count += 1;
            if count <= since {
                continue;
            }
            if rows.len() == tail {
                rows.pop_front();
            }
            rows.push_back(json!({"sequence":count,"stream":source,"text":text}));
        }
        Ok(
            json!({"codexTaskId":self.id,"state":state.phase,"lines":rows,"lastSequence":count,
            "truncated":count.saturating_sub(since)>tail}),
        )
    }
}

pub(super) struct Group {
    id: String,
    owner: Owner,
    kind: &'static str,
    digest: String,
    approval: String,
    created: Instant,
    pub(super) tasks: Vec<Arc<Job>>,
}

impl Group {
    pub(super) fn owner(&self) -> &Owner {
        &self.owner
    }

    fn terminal(&self) -> bool {
        self.tasks
            .iter()
            .all(|task| task.phase().is_ok_and(Phase::terminal))
    }

    pub(super) fn snapshot(&self, include_output: bool) -> Result<Value> {
        let tasks = self
            .tasks
            .iter()
            .map(|task| task.snapshot(include_output))
            .collect::<Result<Vec<_>>>()?;
        let terminal = tasks.iter().all(|item| item["terminal"] == true);
        let state = if !terminal {
            "active"
        } else if tasks.iter().all(|item| item["state"] == "completed") {
            "completed"
        } else if tasks.iter().any(|item| item["state"] == "cancelled") {
            "cancelled"
        } else {
            "failed"
        };
        let mut result = json!({"delegateId":self.id,"workspaceId":self.owner.workspace,"kind":self.kind,
            "state":state,"terminal":terminal,"tasks":tasks,"sandboxMode":"read-only","scope":"connection",
            "retentionSeconds":RETENTION.as_secs()});
        if tasks.len() == 1 {
            result["codexTaskId"] = tasks[0]["codexTaskId"].clone();
        }
        Ok(result)
    }
}

fn retained() -> Result<MutexGuard<'static, Vec<Arc<Group>>>> {
    let mut groups = GROUPS.lock().map_err(|_| RuntimeError::Unavailable)?;
    groups.retain(|group| {
        !group.terminal() || (group.owner.alive() && group.created.elapsed() < RETENTION)
    });
    Ok(groups)
}

pub(super) fn cleanup() {
    drop(retained());
}

fn unavailable() -> RuntimeError {
    RuntimeError::NotFound("Delegation is unavailable in this session".into())
}

pub(super) fn group(owner: &Owner, id: &str) -> Result<Arc<Group>> {
    retained()?
        .iter()
        .find(|g| g.owner.matches(owner) && g.id == id)
        .cloned()
        .ok_or_else(unavailable)
}

pub(super) fn task(owner: &Owner, id: &str) -> Result<Arc<Job>> {
    retained()?
        .iter()
        .filter(|g| g.owner.matches(owner))
        .flat_map(|g| &g.tasks)
        .find(|t| t.id == id)
        .cloned()
        .ok_or_else(unavailable)
}

pub(super) fn list(owner: &Owner, groups: bool) -> Result<Value> {
    let items = retained()?;
    let owned = items.iter().rev().filter(|g| g.owner.matches(owner));
    if groups {
        let records = owned
            .map(|g| g.snapshot(false))
            .collect::<Result<Vec<_>>>()?;
        Ok(json!({"workspaceId":owner.workspace,"groups":records,"scope":"connection"}))
    } else {
        let records = owned
            .flat_map(|g| &g.tasks)
            .map(|t| t.snapshot(false))
            .collect::<Result<Vec<_>>>()?;
        Ok(json!({"workspaceId":owner.workspace,"tasks":records,"scope":"connection"}))
    }
}

// Serialize the one-use approval consumption with inserting its idempotent
// receipt. Concurrent retries can observe a handle but cannot start twice.
pub(super) fn reserve(owner: &Owner, request: &Launch) -> Result<(Arc<Group>, bool)> {
    let (target, digest) = request.approval_binding(owner)?;
    let mut groups = retained()?;
    let approved = request.approval.as_deref();
    if let Some(existing) = groups.iter().find(|g| {
        g.owner.matches(owner) && g.digest == digest && approved == Some(g.approval.as_str())
    }) {
        return Ok((existing.clone(), false));
    }
    let prompts = request
        .tasks
        .iter()
        .map(|task| <[u8; 32]>::from(Sha256::digest(task.instruction.as_bytes())))
        .collect::<Vec<_>>();
    let mut active = 0;
    for group in &*groups {
        for task in &group.tasks {
            if !task.phase()?.terminal() {
                active += 1;
                if group.owner.matches(owner) && prompts.contains(&task.instruction_digest) {
                    return Err(RuntimeError::Conflict(
                        "An identical instruction is already active in this session".into(),
                    ));
                }
            }
        }
    }
    if active + request.tasks.len() > ACTIVE_LIMIT {
        return Err(RuntimeError::Limit(
            "The bounded Codex worker pool is busy".into(),
        ));
    }
    let store = owner.store.upgrade().ok_or(RuntimeError::Unavailable)?;
    crate::file_edit::authorize_action(
        &store,
        &owner.workspace,
        &owner.actor,
        request.kind,
        &target,
        &digest,
        approved,
    )?;
    let approval =
        approved.ok_or_else(|| RuntimeError::Denied("Desktop approval is required".into()))?;
    let id = Uuid::new_v4().to_string();
    let tasks = request
        .tasks
        .iter()
        .map(|work| Arc::new(Job::new(&id, work)))
        .collect();
    let group = Arc::new(Group {
        id,
        owner: owner.clone(),
        kind: request.kind,
        digest,
        approval: approval.into(),
        created: Instant::now(),
        tasks,
    });
    if groups.len() >= GROUP_LIMIT
        && let Some(index) = groups.iter().position(|g| g.terminal())
    {
        groups.remove(index);
    }
    groups.push(group.clone());
    Ok((group, true))
}
