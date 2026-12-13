use std::collections::{HashSet, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::broadcast::{Receiver, error::TryRecvError};
use uuid::Uuid;

use crate::{
    Result, RuntimeError,
    activity::{Activity, LIVE_LOG_CAPACITY as MAX_LINES},
    desktop_views::{legacy_work_log, legacy_work_log_sessions, native_work_log},
    store::Store,
    tunnel_service::TunnelPhase,
};

const MAX_SEEN: usize = 4096;
const MAX_HISTORY: u16 = 500;
const MAX_EXPORT_LINES: usize = 1000;
const MAX_LOG_EVENTS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Source {
    Tunnel,
    Mcp,
    Process,
}

impl Source {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Tunnel => "tunnel",
            Self::Mcp => "mcp",
            Self::Process => "process",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Line {
    id: u64,
    source: Source,
    timestamp: String,
    level: &'static str,
    text: String,
    workspace_id: Option<String>,
    session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    correlation: Option<Value>,
}

#[derive(Debug)]
pub(super) struct LiveLogs {
    lines: VecDeque<Line>,
    seen: HashSet<String>,
    seen_order: VecDeque<String>,
    next_id: u64,
    session_id: String,
    epoch: String,
    tunnel_phase: Option<TunnelPhase>,
    updates: Option<Receiver<Activity>>,
}

impl Default for LiveLogs {
    fn default() -> Self {
        Self {
            lines: VecDeque::new(),
            seen: HashSet::new(),
            seen_order: VecDeque::new(),
            next_id: 1,
            session_id: Uuid::new_v4().to_string(),
            epoch: Uuid::new_v4().to_string(),
            tunnel_phase: None,
            updates: None,
        }
    }
}

impl LiveLogs {
    pub(super) fn observe(&mut self, store: &Store, tunnel: Option<TunnelPhase>) -> Result<()> {
        let mut entries = {
            let database = store.connection()?;
            legacy_work_log(&database, None, None, 80)?
        };
        entries.extend(self.runtime_entries(store)?);
        self.record_work_log(entries);
        self.observe_processes(store);
        self.observe_tunnel(tunnel);
        Ok(())
    }

    pub(super) fn events(
        &mut self,
        store: &Store,
        tunnel: Option<TunnelPhase>,
        after_id: Option<u64>,
        epoch: Option<&str>,
    ) -> Result<Value> {
        let entries = self.runtime_entries(store)?;
        self.record_work_log(entries);
        self.observe_processes(store);
        self.observe_tunnel(tunnel);
        // IDs are handed out from 1 in each runtime process, so a cursor at or
        // past the next ID cannot have come from this process: it was captured
        // from a runtime that has since been replaced (desktop restart, crash
        // recovery, staged-update handover). Answering it as a normal
        // incremental read returned nothing at all and every line the new
        // process went on to emit stayed below the cursor, so the client
        // silently lost the whole stream from a replaced runtime.
        // A restarted or cleared stream can already contain more lines than
        // the prior one. A numeric cursor alone cannot distinguish that case.
        let stale_cursor = epoch.is_some_and(|prior| prior != self.epoch)
            || after_id.is_some_and(|after| {
                after >= self.next_id
                    || (after > 0
                        && self
                            .lines
                            .front()
                            .is_some_and(|first| after.saturating_add(1) < first.id))
            });
        let mut lines: Vec<&Line> = Vec::new();
        match after_id {
            Some(after) if !stale_cursor => lines.extend(
                self.lines
                    .iter()
                    .filter(|line| line.id > after)
                    .take(MAX_LOG_EVENTS),
            ),
            _ if stale_cursor => lines.extend(self.lines.iter().take(MAX_LOG_EVENTS)),
            _ => lines.extend(
                self.lines
                    .iter()
                    .skip(self.lines.len().saturating_sub(MAX_LOG_EVENTS)),
            ),
        }
        let mut payload = json!({ "lines": lines, "epoch":self.epoch });
        if stale_cursor {
            payload["reset"] = Value::Bool(true);
        }
        Ok(payload)
    }

    fn runtime_entries(&mut self, store: &Store) -> Result<Vec<Value>> {
        if let Some(updates) = self.updates.as_mut() {
            let mut entries = Vec::new();
            // Tokio rounds the broadcast ring up to a power of two. Drain
            // one full ring plus a possible lag notification, even if more
            // calls arrive while we are taking this snapshot.
            for _ in 0..=MAX_LINES.next_power_of_two() {
                match updates.try_recv() {
                    Ok(entry) => entries.push(native_work_log(&entry)),
                    Err(TryRecvError::Lagged(_)) => {
                        self.epoch = Uuid::new_v4().to_string();
                    }
                    Err(TryRecvError::Empty | TryRecvError::Closed) => break,
                }
            }
            return Ok(entries);
        }
        self.updates = Some(store.activity.subscribe());
        let (active, completed) = store.activity.view()?;
        Ok(active
            .iter()
            .chain(completed.iter())
            .map(native_work_log)
            .collect())
    }

    pub(super) fn snapshot(&self, store: &Store) -> Result<Value> {
        let mut sessions = legacy_work_log_sessions(store)?;
        let native = self
            .lines
            .iter()
            .filter(|line| line.session_id.as_deref() == Some(self.session_id.as_str()));
        if let Some(first) = native.clone().next() {
            let last = native.clone().next_back().unwrap_or(first);
            sessions.insert(
                0,
                json!({
                    "sessionId": self.session_id,
                    "workspaceId": null,
                    "startedAt": first.timestamp,
                    "lastActivityAt": last.timestamp,
                }),
            );
        }
        let mut known: HashSet<String> = sessions
            .iter()
            .filter_map(|s| s["sessionId"].as_str().map(str::to_owned))
            .collect();
        for line in self
            .lines
            .iter()
            .rev()
            .filter(|line| line.source == Source::Process)
        {
            if let Some(id) = &line.session_id
                && known.insert(id.clone())
            {
                let first = self
                    .lines
                    .iter()
                    .find(|other| other.session_id == line.session_id)
                    .unwrap_or(line);
                sessions.push(json!({"sessionId":id,"workspaceId":line.workspace_id,
                    "startedAt":first.timestamp,"lastActivityAt":line.timestamp}));
            }
        }
        Ok(json!({
            "lines": self.lines,
            "epoch":self.epoch,
            "sessions": sessions,
            "tunnelLogPath": null,
            // The "waiting for the tunnel log" hint is only true until the
            // first tunnel line exists. Snapshot consumers (App and the popped
            // out viewer) hid the tunnel lines they had just received because
            // this always answered `false`.
            "tunnelLogExists": self.lines.iter().any(|line| line.source == Source::Tunnel),
        }))
    }

    pub(super) fn history(
        &mut self,
        store: &Store,
        workspace: Option<&str>,
        session: &str,
        requested_limit: Option<u16>,
    ) -> Result<Value> {
        validate_scope(workspace, Some(session))?;
        let limit = requested_limit.unwrap_or(120);
        if !(1..=MAX_HISTORY).contains(&limit) {
            return Err(RuntimeError::Input(
                "Choose a log history limit from 1 to 500".to_owned(),
            ));
        }
        let mut entries = {
            let database = store.connection()?;
            let mut entries = crate::desktop_ext::native_work_log_rows(
                &database,
                workspace,
                Some(session),
                limit,
            )?;
            entries.extend(legacy_work_log(&database, workspace, Some(session), limit)?);
            entries
        };
        entries.sort_by_cached_key(|entry| std::cmp::Reverse(log_timestamp(entry)));
        entries.truncate(usize::from(limit));
        self.record_work_log(entries.clone());
        Ok(json!({ "workLog": entries, "logSnapshot": self.snapshot(store)? }))
    }

    pub(super) fn clear(
        &mut self,
        source: Source,
        workspace: Option<&str>,
        session: Option<&str>,
    ) -> Result<Value> {
        validate_scope(workspace, session)?;
        let count = self.lines.len();
        self.lines
            .retain(|line| !matches_scope(line, source, workspace, session));
        if count != self.lines.len() {
            self.epoch = Uuid::new_v4().to_string();
        }
        Ok(json!({ "cleared": true }))
    }

    pub(super) fn export(
        &self,
        source: Source,
        workspace: Option<&str>,
        session: Option<&str>,
        lines: Vec<u64>,
    ) -> Result<String> {
        use std::fmt::Write;

        validate_scope(workspace, session)?;
        if lines.is_empty() || lines.len() > MAX_EXPORT_LINES {
            return Err(RuntimeError::Input(
                "Select one to 1000 available log lines".to_owned(),
            ));
        }
        let mut output = String::new();
        let mut seen = HashSet::new();
        let mut exported = 0usize;
        for id in lines {
            if !seen.insert(id) {
                return Err(RuntimeError::Input(
                    "Log line references must be unique".to_owned(),
                ));
            }
            // The desktop keeps up to 30 000 lines while this ring buffer keeps
            // `MAX_LINES`, so a selection that spans more than a few minutes of
            // traffic names IDs that were already dropped. Rejecting the whole
            // request for one of them threw away the lines that still existed.
            let Some(line) = self
                .lines
                .iter()
                .find(|line| line.id == id && matches_scope(line, source, workspace, session))
            else {
                continue;
            };
            writeln!(
                output,
                "{} [{}] {} {}",
                line.timestamp,
                line.level.to_ascii_uppercase(),
                line.source.name(),
                line.text
            )
            .map_err(|_| RuntimeError::Unavailable)?;
            exported += 1;
        }
        if exported == 0 {
            return Err(RuntimeError::NotFound(
                "None of the selected log lines are still in this log scope".to_owned(),
            ));
        }
        Ok(output)
    }

    fn record_work_log(&mut self, mut entries: Vec<Value>) {
        // RFC3339 allows variable fractional precision and UTC offsets. String
        // order can put a completion before its start at a second boundary.
        entries.sort_by_cached_key(|entry| (log_timestamp(entry), entry["kind"] != "task"));
        for entry in entries {
            let (Some(id), Some(timestamp), Some(action), Some(code)) = (
                entry["id"].as_str(),
                entry["timestamp"].as_str(),
                entry["toolName"].as_str(),
                entry["resultCode"].as_str(),
            ) else {
                continue;
            };
            if id.is_empty()
                || id.len() > 128
                || OffsetDateTime::parse(timestamp, &Rfc3339).is_err()
            {
                continue;
            }
            let started = entry["kind"] == "task";
            let key = format!("{}:{id}:{started}", entry["workspaceId"]);
            if !self.seen.insert(key.clone()) {
                continue;
            }
            self.seen_order.push_back(key);
            if self.seen_order.len() > MAX_SEEN
                && let Some(old) = self.seen_order.pop_front()
            {
                self.seen.remove(&old);
            }
            let result = match code {
                "OK" | "SUCCESS" | "COMPLETED" => "SUCCESS",
                "FAILED" => "FAILED",
                "FATAL" => "FATAL",
                _ => "UNKNOWN",
            };
            let call = entry["callId"].as_str();
            let action: String = action
                .chars()
                .filter(|character| !character.is_control())
                .take(128)
                .collect();
            let session_id = entry["sessionId"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| call.map(|_| self.session_id.clone()));
            self.push(Line {
                id: 0,
                source: Source::Mcp,
                timestamp: timestamp.to_owned(),
                level: if started || result == "SUCCESS" {
                    "info"
                } else {
                    "error"
                },
                text: format!("{action} {}", if started { "started" } else { result }),
                workspace_id: entry["workspaceId"].as_str().map(str::to_owned),
                session_id,
                correlation: call.map(|call_id| {
                    json!({
                        "kind": "mcp",
                        "phase": if started { "started" } else { "completed" },
                        "callId": call_id,
                        "toolName": action,
                        "resultCode": if started { None } else { Some(result) },
                    })
                }),
            });
        }
    }

    fn observe_processes(&mut self, store: &Store) {
        store.mcp_processes.refresh_all();
        store.desktop_processes.refresh_all();
        let mut events = store.mcp_processes.events.drain();
        events.append(&mut store.desktop_processes.events.drain());
        events.append(&mut store.shell_jobs.events.drain());
        events
            .make_contiguous()
            .sort_by_key(|event| event.timestamp);
        for event in events {
            self.push(Line {
                id: 0,
                source: Source::Process,
                timestamp: event.timestamp.format(&Rfc3339).unwrap_or_default(),
                level: if event.failed { "error" } else { "info" },
                text: event.text,
                workspace_id: Some(event.workspace),
                session_id: event.session,
                correlation: None,
            });
        }
    }

    fn observe_tunnel(&mut self, phase: Option<TunnelPhase>) {
        if self.tunnel_phase == phase {
            return;
        }
        let (text, level, lifecycle) = match phase.as_ref() {
            Some(TunnelPhase::Preparing) => ("Preparing the tunnel".to_owned(), "info", "other"),
            Some(TunnelPhase::Connecting) => ("Connecting the tunnel".to_owned(), "info", "other"),
            Some(TunnelPhase::Connected) => {
                ("Tunnel connected".to_owned(), "info", "transport_live")
            }
            Some(TunnelPhase::Restarting) => ("Restarting the tunnel".to_owned(), "info", "other"),
            Some(TunnelPhase::WaitingForDownload) => (
                "Waiting for the tunnel executable".to_owned(),
                "info",
                "other",
            ),
            Some(TunnelPhase::Failed { code }) => (
                format!("Tunnel failed ({code})"),
                "error",
                "transport_stopped",
            ),
            Some(TunnelPhase::Stopped) | None => {
                ("Tunnel stopped".to_owned(), "info", "transport_stopped")
            }
        };
        let was_stopped = self.tunnel_phase == Some(TunnelPhase::Stopped);
        self.tunnel_phase = phase;
        if was_stopped && self.tunnel_phase.is_none() {
            return;
        }
        self.push(Line {
            id: 0,
            source: Source::Tunnel,
            timestamp: OffsetDateTime::now_utc()
                .format(&Rfc3339)
                .unwrap_or_default(),
            level,
            text,
            workspace_id: None,
            session_id: Some(self.session_id.clone()),
            correlation: Some(json!({ "kind": "tunnel", "lifecycle": lifecycle })),
        });
    }

    fn push(&mut self, mut line: Line) {
        line.id = self.next_id;
        self.next_id += 1;
        self.lines.push_back(line);
        if self.lines.len() > MAX_LINES {
            self.lines.pop_front();
        }
    }
}

fn validate_scope(workspace: Option<&str>, session: Option<&str>) -> Result<()> {
    if [workspace, session]
        .into_iter()
        .flatten()
        .any(|id| id.is_empty() || id.len() > 128 || id.chars().any(char::is_control))
    {
        return Err(RuntimeError::Input(
            "Choose a valid workspace or log session".to_owned(),
        ));
    }
    Ok(())
}

fn log_timestamp(entry: &Value) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(entry["timestamp"].as_str()?, &Rfc3339).ok()
}

fn matches_scope(
    line: &Line,
    source: Source,
    workspace: Option<&str>,
    session: Option<&str>,
) -> bool {
    line.source == source
        && workspace.is_none_or(|id| line.workspace_id.as_deref() == Some(id))
        && session.is_none_or(|id| line.session_id.as_deref() == Some(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_events_follow_actual_time_and_start_precedes_equal_time_completion() {
        let mut logs = LiveLogs::default();
        let entry = |id: &str, timestamp: &str, kind: &str| {
            json!({
                "id": id, "callId": id, "timestamp": timestamp,
                "kind": kind, "toolName": "read_file", "resultCode": "SUCCESS",
                "workspaceId": "project",
            })
        };
        logs.record_work_log(vec![
            entry("first", "2026-01-01T00:00:00.000001Z", "tool"),
            entry("first", "2026-01-01T07:00:00+07:00", "task"),
            entry("second", "2026-01-01T00:00:01Z", "tool"),
            entry("second", "2026-01-01T00:00:01Z", "task"),
        ]);
        let phases: Vec<_> = logs
            .lines
            .iter()
            .map(|line| {
                let correlation = line.correlation.as_ref().unwrap();
                (
                    correlation["callId"].as_str().unwrap(),
                    correlation["phase"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            phases,
            [
                ("first", "started"),
                ("first", "completed"),
                ("second", "started"),
                ("second", "completed")
            ]
        );
    }

    #[test]
    fn native_and_migrated_log_entries_are_retained_scoped_and_exportable() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path())?;
        store.connection()?.execute_batch(
            "CREATE TABLE audit_events (
                id TEXT PRIMARY KEY, timestamp TEXT NOT NULL, action TEXT NOT NULL,
                result_code TEXT NOT NULL, duration_ms INTEGER NOT NULL,
                workspace_id TEXT, session_id TEXT, target_summary TEXT
            );
            INSERT INTO audit_events VALUES (
                'legacy-call', '2026-01-01T00:00:00Z', 'read_file', 'SUCCESS', 5,
                'legacy-project', 'legacy-session', 'example.txt'
            );",
        )?;
        store
            .activity
            .begin(
                "current-project",
                "git_status",
                &uuid::Uuid::new_v4().to_string(),
                "native-test-session",
            )
            .finish("SUCCESS");
        let mut logs = LiveLogs::default();
        logs.observe(&store, Some(TunnelPhase::Connected))?;
        logs.observe(&store, Some(TunnelPhase::Connected))?;
        let snapshot = logs.snapshot(&store)?;
        let lines = snapshot["lines"].as_array().expect("log snapshot");
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["text"], "read_file SUCCESS");
        assert_eq!(lines[1]["correlation"]["toolName"], "git_status");
        assert_eq!(lines[2]["correlation"]["lifecycle"], "transport_live");
        assert_eq!(snapshot["sessions"][1]["sessionId"], "legacy-session");

        let history = logs.history(&store, Some("legacy-project"), "legacy-session", Some(2))?;
        assert_eq!(history["workLog"][0]["id"], "legacy-call");
        let id = lines[0]["id"].as_u64().expect("export line ID");
        let copy = logs.export(
            Source::Mcp,
            Some("legacy-project"),
            Some("legacy-session"),
            vec![id],
        )?;
        assert!(copy.contains("read_file SUCCESS"));
        assert!(logs.export(Source::Tunnel, None, None, vec![id]).is_err());
        logs.clear(Source::Mcp, Some("legacy-project"), None)?;
        logs.observe(&store, Some(TunnelPhase::Connected))?;
        assert_eq!(
            logs.snapshot(&store)?["lines"]
                .as_array()
                .expect("log snapshot")
                .len(),
            2
        );
        let cursor = lines.last().expect("recent log ID")["id"].as_u64();
        store
            .activity
            .begin(
                "current-project",
                "read_file",
                &uuid::Uuid::new_v4().to_string(),
                "native-test-session",
            )
            .finish("SUCCESS");
        let updates = logs.events(&store, Some(TunnelPhase::Connected), cursor, None)?;
        let updates = updates["lines"].as_array().expect("incremental logs");
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0]["correlation"]["phase"], "started");
        assert_eq!(updates[1]["correlation"]["phase"], "completed");
        Ok(())
    }

    #[test]
    fn export_keeps_the_lines_that_are_still_retained() -> Result<()> {
        let mut logs = LiveLogs::default();
        let entry = |id: &str, timestamp: &str| {
            json!({
                "id": id, "callId": id, "timestamp": timestamp,
                "kind": "tool", "toolName": "read_file", "resultCode": "SUCCESS",
                "workspaceId": "project",
            })
        };
        // Push the first lines out of the ring buffer, exactly like a long
        // desktop session does while the renderer still holds all 30 000.
        let total = MAX_LINES + 5;
        let entries = (0..total)
            .map(|index| entry(&format!("call-{index}"), "2026-01-01T00:00:00Z"))
            .collect();
        logs.record_work_log(entries);
        let newest = logs.next_id - 1;
        assert_eq!(logs.lines.len(), MAX_LINES);

        // The desktop kept the evicted lines too, so its selection names them.
        // Rejecting the whole request discarded the evidence it still had.
        let copy = logs.export(Source::Mcp, Some("project"), None, vec![1, 2, newest])?;
        assert_eq!(copy.lines().count(), 1);
        assert!(copy.contains("read_file SUCCESS"));

        // Nothing in the selection survives, so the user still needs to know
        // that the export produced nothing instead of writing an empty file.
        let error = logs
            .export(Source::Mcp, Some("project"), None, vec![1, 2])
            .expect_err("no retained line");
        assert!(matches!(error, RuntimeError::NotFound(_)));
        Ok(())
    }

    #[test]
    fn log_snapshot_reports_retained_tunnel_lines() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path())?;
        let mut logs = LiveLogs::default();
        // A popped-out viewer reads this snapshot before any live event, and
        // `false` told it to hide the tunnel lines it had just received.
        assert_eq!(logs.snapshot(&store)?["tunnelLogExists"], false);
        logs.observe(&store, Some(TunnelPhase::Connected))?;
        let snapshot = logs.snapshot(&store)?;
        assert_eq!(snapshot["tunnelLogExists"], true);
        assert_eq!(snapshot["lines"][0]["source"], "tunnel");
        Ok(())
    }

    #[test]
    fn live_log_preserves_bursts_and_resets_a_lagging_reader() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path())?;
        let mut logs = LiveLogs::default();
        logs.observe(&store, None)?;
        let epoch = logs.epoch.clone();
        let record = |n: u128| {
            let id = Uuid::from_u128(n).to_string();
            store
                .activity
                .begin("workspace", "git_status", &id, "session")
                .finish("SUCCESS");
        };
        for n in 1..=305 {
            record(n);
        }
        logs.observe(&store, None)?;
        assert_eq!(logs.lines.len(), 610);
        let mut ids = Vec::new();
        for size in [256, 256, 98, 0] {
            let page = logs.events(&store, None, Some(*ids.last().unwrap_or(&0)), Some(&epoch))?;
            assert!(page.get("reset").is_none());
            let lines = page["lines"].as_array().unwrap();
            assert_eq!(lines.len(), size);
            ids.extend(lines.iter().map(|line| line["id"].as_u64().unwrap()));
        }
        assert_eq!(ids, (1..=610).collect::<Vec<_>>());
        for n in 306..=1800 {
            record(n);
        }
        let replay = logs.events(&store, None, Some(610), Some(&epoch))?;
        assert_eq!(replay["reset"], true);
        assert_eq!(logs.lines.len(), MAX_LINES);
        assert_eq!(replay["lines"][0]["id"], logs.lines.front().unwrap().id);
        assert!(
            logs.lines.iter().any(|line| line
                .correlation
                .as_ref()
                .is_some_and(|c| c["callId"] == Uuid::from_u128(1800).to_string()
                    && c["phase"] == "completed"))
        );
        Ok(())
    }

    #[test]
    fn stale_log_cursor_reports_a_reset_and_replays_the_current_epoch() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path())?;
        let mut logs = LiveLogs::default();
        let entry = |id: &str, timestamp: &str, kind: &str| {
            json!({
                "id": id, "callId": id, "timestamp": timestamp,
                "kind": kind, "toolName": "read_file", "resultCode": "SUCCESS",
                "workspaceId": "project",
            })
        };
        logs.record_work_log(vec![
            entry("first", "2026-01-01T00:00:00Z", "tool"),
            entry("second", "2026-01-01T00:00:01Z", "tool"),
        ]);
        let last_id = logs.next_id - 1;

        // The renderer that just polled is still up to date with this process.
        let current = logs.events(&store, None, Some(last_id), None)?;
        assert!(current.get("reset").is_none());
        assert!(current["lines"].as_array().expect("log payload").is_empty());

        let prior = logs.epoch.clone();
        assert_eq!(
            logs.events(&store, None, Some(1), Some("older-runtime"))?["reset"],
            true
        );
        logs.clear(Source::Process, None, None)?;
        assert_eq!(logs.epoch, prior);
        // A cursor at or past the next ID cannot come from this process, whose
        // IDs restart at 1. Treating it as a normal incremental read returned
        // an empty page forever, so the client never saw another line.
        for cursor in [logs.next_id, logs.next_id + 41] {
            let payload = logs.events(&store, None, Some(cursor), None)?;
            assert_eq!(payload["reset"], true, "cursor {cursor}");
            let lines = payload["lines"].as_array().expect("reset payload");
            assert_eq!(lines.len(), 2);
            assert_eq!(lines[1]["id"], last_id);
        }
        logs.clear(Source::Mcp, None, None)?;
        assert_eq!(
            logs.events(&store, None, Some(last_id), Some(&prior))?["reset"],
            true
        );
        Ok(())
    }
}
