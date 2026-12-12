use std::{
    collections::BTreeMap,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::broadcast::{Receiver, error::TryRecvError};

use super::{McpHost, processes};
use crate::{Result, RuntimeError, activity::Activity};

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Query {
    workspace_id: Option<String>,
    #[serde(alias = "log_name")]
    log_name: Option<String>,
    provider: Option<String>,
    tool_name: Option<String>,
    /// RFC 3339 timestamp, exclusive.
    since: Option<String>,
    #[schemars(range(min = 1, max = 168))]
    hours: Option<u16>,
    #[schemars(range(min = 1, max = 200))]
    #[serde(alias = "max_events", alias = "limit")]
    max_events: Option<usize>,
    #[serde(default, alias = "dry_run")]
    dry_run: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Watch {
    workspace_id: Option<String>,
    #[serde(alias = "log_name")]
    log_name: Option<String>,
    provider: Option<String>,
    tool_name: Option<String>,
    /// RFC 3339 timestamp. If omitted only new completions are observed.
    since: Option<String>,
    #[schemars(range(min = 1, max = 200))]
    #[serde(alias = "max_events", alias = "limit")]
    max_events: Option<usize>,
    #[schemars(range(min = 0, max = 2000))]
    wait_ms: Option<u64>,
    #[serde(default, alias = "dry_run")]
    dry_run: bool,
}

fn parse_time(value: &str) -> Result<OffsetDateTime> {
    OffsetDateTime::parse(value, &Rfc3339)
        .map_err(|_| RuntimeError::Input("Use an RFC 3339 timestamp for since".into()))
}

struct Filter {
    start: Option<OffsetDateTime>,
    limit: usize,
    tool: Option<String>,
}

impl Query {
    fn validate(self, host: &McpHost) -> Result<Filter> {
        host.check_workspace(self.workspace_id.as_deref())?;
        let limit = self.max_events.unwrap_or(50);
        if !(1..=200).contains(&limit)
            || self.hours.is_some_and(|hours| !(1..=168).contains(&hours))
            || self
                .tool_name
                .as_deref()
                .is_some_and(|s| s.is_empty() || s.len() > 128)
            || (self.hours.is_some() && self.since.is_some())
        {
            return Err(RuntimeError::Input(
                "Invalid event bounds or overlapping time filters".into(),
            ));
        }
        for source in [self.log_name, self.provider].into_iter().flatten() {
            if !matches!(source.as_str(), "lnwjud" | "native-activity" | "lnwjud-mcp") {
                return Err(RuntimeError::Input(
                    "Only lnwjud native activity is supported".into(),
                ));
            }
        }
        let start = if let Some(hours) = self.hours {
            Some(OffsetDateTime::now_utc() - time::Duration::hours(i64::from(hours)))
        } else {
            self.since.as_deref().map(parse_time).transpose()?
        };
        Ok(Filter {
            start,
            limit,
            tool: self.tool_name,
        })
    }
}

struct Observed {
    events: Vec<Value>,
    limited: bool,
}

impl Filter {
    fn read(&self, host: &McpHost) -> Result<Observed> {
        let activity = host.read_child(
            "live_logs_query",
            json!({
                "workspaceId": host.files.workspace().id,
                "toolName": self.tool, "phase": "completed", "limit": 500
            }),
        )?;
        let rows = activity["events"]
            .as_array()
            .ok_or(RuntimeError::Unavailable)?;
        let mut events = Vec::new();
        for row in rows {
            if let Some(start) = self.start {
                let time = parse_time(row["timestamp"].as_str().ok_or(RuntimeError::Unavailable)?)?;
                if time <= start {
                    continue;
                }
            }
            events.push(json!({
                "callId":row["callId"],"timestamp":row["timestamp"],"toolName":row["toolName"],
                "resultCode":row["resultCode"],"durationMs":row["durationMs"]
            }));
        }
        Ok(Observed {
            events,
            limited: activity["truncatedByTailWindow"] == true,
        })
    }

    fn preview(&self) -> Value {
        json!({"dryRun":true, "executed":false, "provider":"native-activity",
            "maxEvents":self.limit,"toolName":self.tool,"persistentSubscription":false})
    }
}

pub(super) fn query(host: &McpHost, input: Query, failures: bool) -> Result<Value> {
    let dry_run = input.dry_run;
    let filter = input.validate(host)?;
    if dry_run {
        return Ok(filter.preview());
    }
    let mut observed = filter.read(host)?;
    if failures {
        observed.events.retain(|e| e["resultCode"] != "SUCCESS");
    }
    observed.events.reverse();
    let cut = observed.events.len() > filter.limit;
    observed.events.truncate(filter.limit);
    let mut counts = BTreeMap::<&str, usize>::new();
    let mut longest = 0;
    for event in &observed.events {
        *counts
            .entry(event["resultCode"].as_str().unwrap_or("unknown"))
            .or_default() += 1;
        longest = longest.max(event["durationMs"].as_u64().unwrap_or(0));
    }
    let mut result = json!({
        "provider":"native-activity","events":observed.events,"returned":observed.events.len(),
        "resultCounts":counts,"longestDurationMs":longest,"order":"newest_first",
        "truncated":cut,"historyTruncated":observed.limited
    });
    if failures {
        let managed = processes(host, 100)?;
        let failed: Vec<_> = managed["processes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| {
                matches!(
                    p["state"].as_str(),
                    Some("failed" | "termination_unverified")
                )
            })
            .collect();
        result["managedProcessFailuresNow"] = json!(failed);
        result["processesTruncated"] = managed["truncated"].clone();
        result["systemCrashDataAvailable"] = json!(false);
        result["status"] = json!(if failed.is_empty() && observed.events.is_empty() {
            "no_evidence"
        } else {
            "failure_evidence"
        });
        result["scope"] = json!(
            "MCP request failures and current managed process outcomes only. Crash cause is unconfirmed."
        );
    }
    Ok(result)
}

pub(super) fn watch(host: &McpHost, input: Watch) -> Result<Value> {
    let wait_ms = input.wait_ms.unwrap_or(300);
    if wait_ms > 2000 {
        return Err(RuntimeError::Input(
            "waitMs must be between 0 and 2000".into(),
        ));
    }
    let mut filter = Query {
        workspace_id: input.workspace_id,
        log_name: input.log_name,
        provider: input.provider,
        tool_name: input.tool_name,
        since: input.since,
        hours: None,
        max_events: input.max_events,
        dry_run: input.dry_run,
    }
    .validate(host)?;
    if input.dry_run {
        let mut preview = filter.preview();
        preview["waitMs"] = json!(wait_ms);
        return Ok(preview);
    }

    // Subscribe before taking the first snapshot. The broadcast is only a
    // wakeup signal. Every returned row passes through live_logs_query.
    let started = Instant::now();
    let wait = Duration::from_millis(wait_ms);
    let mut updates = host.store.activity.subscribe();
    filter.start.get_or_insert_with(OffsetDateTime::now_utc);
    let snapshot = filter.read(host)?;
    let mut observed = wait_for_events(host, &filter, &mut updates, snapshot, started, wait)?;
    let has_more = observed.events.len() > filter.limit;
    observed.events.truncate(filter.limit);
    let next = observed.events.last().map(|e| &e["timestamp"]);
    Ok(json!({
        "provider":"native-activity","events":observed.events,"returned":observed.events.len(),
        "timedOut":observed.events.is_empty(),"nextSince":next,"order":"oldest_first",
        "hasMore":has_more,"elapsedMs":started.elapsed().as_millis() as u64,
        "historyTruncated":observed.limited,"persistentSubscription":false
    }))
}

fn wait_for_events(
    host: &McpHost,
    filter: &Filter,
    updates: &mut Receiver<Activity>,
    mut observed: Observed,
    started: Instant,
    wait: Duration,
) -> Result<Observed> {
    while observed.events.is_empty() && started.elapsed() < wait {
        if host.cancelled.load(Ordering::Acquire) {
            return Err(RuntimeError::Unavailable);
        }
        match updates.try_recv() {
            Ok(event)
                if event.workspace == host.files.workspace().id
                    && event.result_code.is_some()
                    && filter
                        .tool
                        .as_ref()
                        .is_none_or(|name| name == &event.action) =>
            {
                observed = filter.read(host)?;
            }
            Ok(_) => continue,
            Err(TryRecvError::Lagged(_)) => observed = filter.read(host)?,
            Err(TryRecvError::Closed) => return Err(RuntimeError::Unavailable),
            Err(TryRecvError::Empty) => std::thread::sleep(
                wait.saturating_sub(started.elapsed())
                    .min(Duration::from_millis(25)),
            ),
        }
    }
    if observed.events.is_empty() && !wait.is_zero() {
        observed = filter.read(host)?;
    }
    Ok(observed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{files::WorkspaceFiles, store::Store};

    #[test]
    fn completions_between_snapshot_and_wait_are_visible_without_polling_other_projects()
    -> Result<()> {
        let profile = tempfile::tempdir()?;
        let root = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let workspace = store.register_workspace(root.path())?;
        let host = McpHost::new(WorkspaceFiles::open(workspace)?, store, "desktop-mcp-http");
        let filter = Filter {
            start: None,
            tool: Some("read_file".into()),
            limit: 10,
        };
        let mut updates = host.store.activity.subscribe();
        let snapshot = filter.read(&host)?;
        assert!(snapshot.events.is_empty());
        for project in ["another", host.files.workspace().id.as_str()] {
            let id = uuid::Uuid::new_v4().to_string();
            host.store
                .activity
                .begin(project, "read_file", &id, host.session_id())
                .finish("SUCCESS");
        }
        let observed = wait_for_events(
            &host,
            &filter,
            &mut updates,
            snapshot,
            Instant::now(),
            Duration::from_secs(1),
        )?;
        assert_eq!(observed.events.len(), 1);
        assert_eq!(observed.events[0]["toolName"], "read_file");
        Ok(())
    }
}
