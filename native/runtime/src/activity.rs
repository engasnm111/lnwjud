//! Bounded, safe-to-display activity for the Desktop and the Watcher feed.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::Mutex,
    time::Instant,
};

use time::OffsetDateTime;
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::{Result, RuntimeError};

const RECENT_LIMIT: usize = 80;
// A polling Desktop can consume several pages in one pass. Retain that
// entire window independently of the short recent-activity summary.
pub(crate) const LIVE_LOG_CAPACITY: usize = 1100;
const HISTORY_LIMIT: usize = 500;

#[derive(Clone)]
pub(crate) struct Activity {
    pub id: Uuid,
    pub workspace: String,
    pub session_id: String,
    pub action: String,
    pub started_at: OffsetDateTime,
    pub timestamp: OffsetDateTime,
    pub elapsed_ms: u128,
    pub outcome: Option<bool>,
    pub result_code: Option<&'static str>,
}

#[derive(Default)]
struct Observations {
    active: BTreeMap<Uuid, Activity>,
    recent: VecDeque<Activity>,
    truncated_history: bool,
}

pub(crate) struct ActivityTracker {
    observations: Mutex<Observations>,
    updates: broadcast::Sender<Activity>,
}

impl Default for ActivityTracker {
    fn default() -> Self {
        let (updates, _) = broadcast::channel(LIVE_LOG_CAPACITY);
        Self {
            observations: Mutex::default(),
            updates,
        }
    }
}

impl ActivityTracker {
    pub(crate) fn begin(
        &self,
        workspace: &str,
        action: &str,
        call_id: &str,
        session_id: &str,
    ) -> ActivityCall<'_> {
        let started = Instant::now();
        let timestamp = OffsetDateTime::now_utc();
        let event = Activity {
            id: Uuid::parse_str(call_id).expect("MCP call id is generated as a UUID"),
            workspace: workspace.to_owned(),
            session_id: session_id.to_owned(),
            action: action.to_owned(),
            started_at: timestamp,
            timestamp,
            elapsed_ms: 0,
            outcome: None,
            result_code: None,
        };
        if let Ok(mut observations) = self.observations.lock() {
            observations.active.insert(event.id, event.clone());
            self.publish(&event);
        }
        ActivityCall {
            tracker: self,
            event: Some(event),
            started,
        }
    }

    pub(crate) fn recent(&self, workspace: Option<&str>) -> Result<Vec<Activity>> {
        let observations = self
            .observations
            .lock()
            .map_err(|_| RuntimeError::Unavailable)?;
        Ok(observations
            .recent
            .iter()
            .take(RECENT_LIMIT)
            .filter(|event| workspace.is_none_or(|id| event.workspace == id))
            .cloned()
            .collect())
    }

    pub(crate) fn view(&self) -> Result<(Vec<Activity>, Vec<Activity>)> {
        let observations = self
            .observations
            .lock()
            .map_err(|_| RuntimeError::Unavailable)?;
        Ok((
            observations.active.values().cloned().collect(),
            observations
                .recent
                .iter()
                .take(RECENT_LIMIT)
                .cloned()
                .collect(),
        ))
    }

    pub(crate) fn history(&self, workspace: &str) -> Result<(Vec<Activity>, Vec<Activity>, bool)> {
        let observations = self
            .observations
            .lock()
            .map_err(|_| RuntimeError::Unavailable)?;
        let active = observations
            .active
            .values()
            .filter(|event| event.workspace == workspace)
            .cloned()
            .collect();
        let recent = observations
            .recent
            .iter()
            .filter(|event| event.workspace == workspace)
            .cloned()
            .collect();
        Ok((active, recent, observations.truncated_history))
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<Activity> {
        self.updates.subscribe()
    }

    fn publish(&self, event: &Activity) {
        if self.updates.receiver_count() != 0 {
            let _ = self.updates.send(event.clone());
        }
    }
}

pub(crate) struct ActivityCall<'a> {
    tracker: &'a ActivityTracker,
    event: Option<Activity>,
    started: Instant,
}

impl ActivityCall<'_> {
    pub(crate) fn finish(mut self, code: &'static str) {
        self.complete(code);
    }

    fn complete(&mut self, code: &'static str) {
        let Some(mut event) = self.event.take() else {
            return;
        };
        event.timestamp = OffsetDateTime::now_utc();
        event.elapsed_ms = self.started.elapsed().as_millis();
        event.outcome = Some(code == "SUCCESS");
        event.result_code = Some(code);
        if let Ok(mut observations) = self.tracker.observations.lock() {
            observations.active.remove(&event.id);
            if observations.recent.len() == HISTORY_LIMIT {
                observations.recent.pop_back();
                observations.truncated_history = true;
            }
            self.tracker.publish(&event);
            observations.recent.push_front(event);
        }
    }
}

impl Drop for ActivityCall<'_> {
    fn drop(&mut self) {
        self.complete("FAILED");
    }
}
