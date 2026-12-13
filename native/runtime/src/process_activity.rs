//! Bounded, profile-local lifecycle events. No commands, paths or output content.
use crate::{Result, RuntimeError};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use time::OffsetDateTime;
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Default, Clone)]
pub(crate) struct Events(Arc<Mutex<VecDeque<Event>>>);

pub(crate) struct Event {
    pub timestamp: OffsetDateTime,
    pub workspace: String,
    pub session: Option<String>,
    pub text: String,
    pub failed: bool,
}

pub(crate) struct Activity {
    goal: std::sync::OnceLock<String>,
    events: Events,
    id: String,
    workspace: String,
    session: Option<String>,
    pub(crate) label: String,
    seen_streams: [AtomicBool; 2],
}

impl Events {
    pub fn start(
        &self,
        id: &str,
        workspace: &str,
        session: Option<&str>,
        label: &str,
    ) -> Arc<Activity> {
        let activity = Arc::new(Activity {
            goal: Default::default(),
            events: self.clone(),
            id: id.to_owned(),
            workspace: workspace.to_owned(),
            session: session.map(str::to_owned),
            label: label.to_owned(),
            seen_streams: Default::default(),
        });
        activity.record("running", None);
        activity
    }

    pub fn drain(&self) -> VecDeque<Event> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

impl Activity {
    // A task can be claimed only by the connection that actually launched it.
    // Keep that binding immutable for the lifetime of the provider object.
    pub(crate) fn bind(&self, workspace: &str, session: &str, goal: &str) {
        if self.workspace == workspace && self.session.as_deref() == Some(session) {
            let _ = self.goal.set(goal.to_owned());
        }
    }
    pub(crate) fn belongs_to(&self, workspace: &str, goal: &str) -> bool {
        self.workspace == workspace && self.goal.get().is_some_and(|g| g == goal)
    }
    pub(crate) fn output(&self, stderr: bool) {
        if !self.seen_streams[usize::from(stderr)].swap(true, Ordering::Relaxed) {
            self.record(
                if stderr {
                    "stderr output received"
                } else {
                    "stdout output received"
                },
                None,
            );
        }
    }

    pub fn record(&self, state: &str, exit: Option<i32>) {
        let mut queue = self.events.0.lock().unwrap_or_else(|e| e.into_inner());
        if queue.len() >= 1100 {
            queue.pop_front();
        }
        let suffix = exit
            .map(|code| format!(" exitCode={code}"))
            .unwrap_or_default();
        queue.push_back(Event {
            timestamp: OffsetDateTime::now_utc(),
            workspace: self.workspace.clone(),
            session: self.session.clone(),
            text: format!("{} [{}] {state}{suffix}", self.label, self.id),
            failed: matches!(state, "failed" | "termination_unverified" | "timed_out"),
        });
    }
}

// The synchronous shell loop retains sole ownership of the child and its tree.
// A request is acknowledged only after that loop has verified termination.
#[derive(Default)]
pub(crate) struct ShellJobs {
    pub events: Events,
    active: Mutex<BTreeMap<String, Arc<Job>>>,
}

struct Job {
    activity: Arc<Activity>,
    cancel: AtomicBool,
    completed: watch::Sender<Option<bool>>,
}

pub(crate) struct ShellJob<'a> {
    jobs: &'a ShellJobs,
    job: Arc<Job>,
}

impl ShellJobs {
    pub(crate) fn bind(&self, workspace: &str, session: &str, goal: &str, task: &str) {
        if let Ok(jobs) = self.active.lock()
            && let Some(job) = jobs.get(task)
        {
            job.activity.bind(workspace, session, goal);
        }
    }

    pub(crate) fn owned(
        &self,
        workspace: &str,
        goal: &str,
        task: &str,
        request_stop: bool,
    ) -> bool {
        let Ok(jobs) = self.active.lock() else {
            return false;
        };
        let Some(job) = jobs.get(task) else {
            return false;
        };
        if !job.activity.belongs_to(workspace, goal)
            || job.completed.borrow().is_some()
            || job.cancel.load(Ordering::Acquire)
        {
            return false;
        }
        if request_stop {
            job.cancel.store(true, Ordering::Release)
        }
        true
    }

    pub fn start(&self, workspace: &str, session: &str, label: &str) -> ShellJob<'_> {
        let id = Uuid::new_v4().to_string();
        let job = Arc::new(Job {
            activity: self.events.start(&id, workspace, Some(session), label),
            cancel: AtomicBool::new(false),
            completed: watch::channel(None).0,
        });
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, job.clone());
        ShellJob { jobs: self, job }
    }

    pub fn list(&self) -> Vec<Value> {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|job| {
                let a = &job.activity;
                json!({"id":a.id,"processId":a.id,"workspaceId":a.workspace,"sessionId":a.session,
                "executable":a.label,"args":[],"logSummary":"","state":"running","exitCode":null})
            })
            .collect()
    }

    pub async fn stop(&self, id: &str) -> Result<Value> {
        let job = self
            .active
            .lock()
            .map_err(|_| RuntimeError::Unavailable)?
            .get(id)
            .cloned();
        let Some(job) = job else {
            return Ok(json!({"stopped":false}));
        };
        let mut result = job.completed.subscribe();
        job.cancel.store(true, Ordering::Release);
        let stopped =
            *tokio::time::timeout(Duration::from_secs(5), result.wait_for(Option::is_some))
                .await
                .map_err(|_| RuntimeError::Conflict("Shell termination unverified".into()))?
                .map_err(|_| RuntimeError::Unavailable)?;
        Ok(json!({"stopped":stopped == Some(true)}))
    }
}

impl ShellJob<'_> {
    pub fn cancelled(&self) -> bool {
        self.job.cancel.load(Ordering::Acquire)
    }

    pub fn activity(&self) -> Arc<Activity> {
        self.job.activity.clone()
    }

    pub fn finish(&self, state: &str, exit: Option<i32>) {
        self.job.activity.record(state, exit);
        self.job.completed.send_replace(Some(state == "stopped"));
    }
}

impl Drop for ShellJob<'_> {
    fn drop(&mut self) {
        self.jobs
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.job.activity.id);
        if self.job.completed.borrow().is_none() {
            self.finish("failed", None);
        }
    }
}
