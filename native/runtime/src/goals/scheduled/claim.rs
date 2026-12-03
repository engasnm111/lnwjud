use rusqlite::{Connection, TransactionBehavior, params};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use crate::{Result, RuntimeError, jobs, store::Store};

use super::super::{
    Goal, goal_fields, require_current_goal_mutation_ready, require_goal, token_hash,
};
use super::{
    Continuation, Selector, bounded_text, cancellation_instruction, conflict, instant, invalid,
    select, update,
};

const INTERVAL_SECONDS: i64 = 3600;
const EARLY_SECONDS: i64 = 120;
const STALE_SECONDS: i64 = 60;
const NATIVE_SESSION: &str = "native-scheduled:";

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ClaimContinuation {
    continuation_id: String,
    goal_id: Option<String>,
    workspace_id: Option<String>,
    lease_seconds: Option<i64>,
    #[serde(rename = "userConfirmed")]
    _user_confirmed: Option<bool>,
}

impl Store {
    pub(crate) fn claim_scheduled_continuation(
        &self,
        workspace: &str,
        actor: &str,
        request: ClaimContinuation,
    ) -> Result<Value> {
        let id = bounded_text(&request.continuation_id, 128)?;
        let duration = request.lease_seconds.unwrap_or(600);
        if !(30..=600).contains(&duration) {
            return Err(invalid("leaseSeconds must be between 30 and 600"));
        }
        if request
            .workspace_id
            .as_deref()
            .is_some_and(|expected| expected != workspace)
        {
            return Err(conflict(
                "Scheduled continuation belongs to another workspace",
            ));
        }
        self.mcp_processes.refresh_all();
        self.desktop_processes.refresh_all();
        let mutation = self.mutation_gate.try_enter(workspace)?;
        let mut connection = self.connection()?;
        let db = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let continuation = select(&db, workspace, actor, Selector::Id(id))?;
        let goal_id = continuation.record["goalId"]
            .as_str()
            .ok_or(RuntimeError::Unavailable)?;
        if request
            .goal_id
            .as_deref()
            .is_some_and(|expected| expected != goal_id)
        {
            return Err(conflict("Scheduled continuation belongs to another goal"));
        }
        let goal = require_goal(&db, workspace, actor, goal_id)?;
        let response = claim_recurring(
            &db,
            self,
            goal,
            continuation,
            actor,
            duration,
            OffsetDateTime::now_utc(),
            mutation.is_none(),
        )?;
        db.commit()?;
        Ok(response)
    }
}

fn claim_recurring(
    db: &Connection,
    store: &Store,
    goal: Goal,
    mut continuation: Continuation,
    actor: &str,
    duration: i64,
    now: OffsetDateTime,
    mutation_busy: bool,
) -> Result<Value> {
    let status = continuation.status()?;
    if matches!(
        status,
        "cancelled" | "terminal_noop" | "claimed" | "superseded"
    ) {
        return no_work(&goal, &continuation, "terminal_noop", None);
    }
    if continuation.record["occurrence"] != "interval"
        || continuation.record["intervalMinutes"] != 60
    {
        return Err(conflict(
            "This historical one-time schedule requires the 5.x continuation path",
        ));
    }
    if continuation.task_id().is_none()
        || !matches!(
            continuation.record["confirmedRunsOn"].as_str(),
            Some("cloud" | "unverified")
        )
    {
        let mut response = no_work(&goal, &continuation, "receipt_required", None)?;
        response["reason"] = "native_task_unconfirmed".into();
        return Ok(response);
    }
    let due = continuation.record["dueAt"]
        .as_str()
        .ok_or(RuntimeError::Unavailable)?;
    let anchor = instant(due)?;
    let since_anchor = (now - anchor).whole_seconds();
    let tick = format!("interval-{}", since_anchor.max(0) / INTERVAL_SECONDS);

    if goal.status != "active" && matches!(status, "scheduled" | "create_uncertain") {
        let id = continuation.id()?.to_owned();
        let version = continuation.record["version"]
            .as_u64()
            .ok_or(RuntimeError::Unavailable)?;
        update(
            db,
            &id,
            version,
            "cancel_required",
            "Terminal goal requires cleanup of its native task",
        )?;
        continuation = select(db, &goal.workspace_id, actor, Selector::Id(&id))?;
    }
    let status = continuation.status()?;
    if matches!(
        status,
        "cancel_required" | "cancel_failed" | "cancel_uncertain"
    ) {
        record_run(
            db,
            &continuation,
            &tick,
            now,
            "terminal_cleanup_required",
            None,
        )?;
        let mut response = no_work(
            &goal,
            &continuation,
            "terminal_cleanup_required",
            Some(&tick),
        )?;
        response["nextRequiredAction"] =
            "make_same_recurring_native_task_non_runnable_and_record_receipt".into();
        response["cancellation"] = cancellation_instruction(&continuation)?;
        return Ok(response);
    }
    if goal.status != "active" {
        return no_work(&goal, &continuation, "terminal_noop", None);
    }
    if !matches!(status, "scheduled" | "create_uncertain") {
        return Err(conflict(
            "This recurring continuation does not have a confirmed active state",
        ));
    }
    if now + Duration::seconds(EARLY_SECONDS) < anchor {
        let mut response = no_work(&goal, &continuation, "not_due", None)?;
        let remaining = anchor - now;
        response["retryAfterSeconds"] =
            (remaining.whole_seconds() + i64::from(remaining.subsec_nanoseconds() > 0)).into();
        return Ok(response);
    }

    let tick_wait = if since_anchor < 0 {
        (-since_anchor).max(1)
    } else {
        INTERVAL_SECONDS - since_anchor % INTERVAL_SECONDS
    };
    let providers_ready = match require_current_goal_mutation_ready(db, &goal) {
        Ok(()) => true,
        Err(RuntimeError::Conflict(_)) => false,
        Err(error) => return Err(error),
    };
    if mutation_busy
        || !providers_ready
        || crate::writer_lease::blocks_unleased_mutation(db, &goal.workspace_id)?
        || jobs::active_in_workspace(db, &goal.workspace_id)?
        || store
            .desktop_processes
            .blocks_workspace_mutation(&goal.workspace_id)
        || store
            .mcp_processes
            .has_active_in_workspace(&goal.workspace_id)?
        || store.legacy_writer_is_active(&goal.workspace_id)?
    {
        return busy(db, &goal, &continuation, &tick, now, tick_wait);
    }

    let (session, heartbeat, activity): (Option<String>, Option<String>, i64) = db.query_row(
        "SELECT lease_owner_session_id, lease_heartbeat_at, lease_activity_seq FROM goals WHERE id = ?1",
        [&goal.goal_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let expires = goal.lease_expires_at.as_deref().map(instant).transpose()?;
    let acquisition = match expires {
        None => "normal",
        Some(expires) if expires <= now => "expired_lease",
        Some(_) => {
            // The old runtime's session cannot be observed by the native host.
            let native = session
                .as_deref()
                .is_none_or(|id| id.starts_with(NATIVE_SESSION));
            let age = heartbeat
                .as_deref()
                .map(instant)
                .transpose()?
                .map(|time| (now - time).whole_seconds());
            if !native || age.is_none() {
                return busy(db, &goal, &continuation, &tick, now, tick_wait);
            }
            let age = age.unwrap_or_default();
            if age < STALE_SECONDS {
                return busy(
                    db,
                    &goal,
                    &continuation,
                    &tick,
                    now,
                    (STALE_SECONDS - age).min(tick_wait),
                );
            }
            "orphan_recovered"
        }
    };

    let lease = Uuid::new_v4().simple().to_string();
    let new_session = format!("{NATIVE_SESSION}{}", Uuid::new_v4().simple());
    let now_text = timestamp(now)?;
    let expiry_text = timestamp(now + Duration::seconds(duration))?;
    let updated = db.execute(
        "UPDATE goals SET lease_owner_client_id = ?2, lease_owner_session_id = ?3,
            lease_token_hash = ?4, lease_duration_seconds = ?5, lease_generation = lease_generation + 1,
            lease_activity_seq = 0, lease_heartbeat_at = ?6, lease_expires_at = ?7, updated_at = ?6
          WHERE id = ?1 AND status = 'active' AND revision = ?8 AND lease_generation = ?9 AND lease_activity_seq = ?10",
        params![goal.goal_id, actor, new_session, token_hash(&lease), duration, now_text, expiry_text,
                goal.revision, goal.lease_generation, activity],
    )?;
    if updated != 1 {
        return Err(conflict(
            "The scheduled goal changed before the lease could be acquired",
        ));
    }
    let active = require_goal(db, &goal.workspace_id, actor, &goal.goal_id)?;
    let history = if acquisition == "orphan_recovered" {
        acquisition
    } else {
        "acquired"
    };
    record_run(
        db,
        &continuation,
        &tick,
        now,
        history,
        Some(active.lease_generation),
    )?;
    let mut state = goal_fields(&active)?;
    state["acquired"] = true.into();
    Ok(json!({
        "outcome": "recurring_acquired", "continuation": continuation.record, "goal": state,
        "leaseToken": lease, "leaseGeneration": active.lease_generation, "acquisition": acquisition,
        "runKey": tick, "currentWakeMayReturn": false,
        "nextRequiredAction": "continue_work_with_existing_recurring_watchdog",
    }))
}

fn no_work(
    goal: &Goal,
    continuation: &Continuation,
    outcome: &str,
    tick: Option<&str>,
) -> Result<Value> {
    let mut response = json!({
        "outcome": outcome, "continuation": continuation.record, "goal": goal_fields(goal)?,
        "currentWakeMayReturn": true,
    });
    if let Some(tick) = tick {
        response["runKey"] = tick.into();
    }
    Ok(response)
}

fn busy(
    db: &Connection,
    goal: &Goal,
    continuation: &Continuation,
    tick: &str,
    now: OffsetDateTime,
    retry: i64,
) -> Result<Value> {
    record_run(db, continuation, tick, now, "worker_busy_noop", None)?;
    let mut response = no_work(goal, continuation, "worker_busy_noop", Some(tick))?;
    response["retryAfterSeconds"] = retry.max(1).into();
    response["nextRequiredAction"] = "return_without_mutation_and_wait_for_next_interval".into();
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn due_claim_preserves_current_lease_while_workspace_mutation_is_active() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let workspace = store.register_workspace(project.path())?.id;
        let actor = "fixture-owner";
        let goal = store.run_goal(
            &workspace,
            actor,
            serde_json::from_value(json!({
                "goalKey":"scheduled-mutation-fence", "objective":"Validate scheduling",
                "scheduledContinuation":"auto"
            }))
            .unwrap(),
        )?;
        let prepared = store.prepare_scheduled_continuation(&workspace, actor, serde_json::from_value(json!({
            "goalId":goal["goalId"], "leaseToken":goal["leaseToken"], "expectedRevision":goal["revision"],
            "currentPhase":"validation", "summary":"Fixture ready", "nextAction":"Continue validation"
        })).unwrap())?;
        let id = prepared["continuation"]["continuationId"].as_str().unwrap();
        let due = prepared["continuation"]["dueAt"].as_str().unwrap();
        store.record_schedule_receipt(
            &workspace,
            actor,
            serde_json::from_value(json!({
                "continuationId":id, "expectedVersion":0, "outcome":"created",
                "nativeTaskId":"fixture-hourly-task", "dueAt":due, "runsOn":"unverified"
            }))
            .unwrap(),
        )?;
        {
            let db = store.connection()?;
            let now = OffsetDateTime::now_utc();
            db.execute(
                "UPDATE goal_scheduled_continuations SET due_at=?2 WHERE id=?1",
                params![id, timestamp(now - Duration::minutes(1))?],
            )?;
            db.execute(
                "UPDATE goals SET lease_expires_at=?2 WHERE id=?1",
                params![
                    goal["goalId"].as_str().unwrap(),
                    timestamp(now - Duration::seconds(1))?
                ],
            )?;
        }
        let guard = store.mutation_gate.enter(&workspace)?;
        let claim = || {
            store.claim_scheduled_continuation(
                &workspace,
                actor,
                serde_json::from_value(
                    json!({"continuationId":id,"goalId":goal["goalId"],"workspaceId":workspace}),
                )
                .unwrap(),
            )
        };
        let busy = claim()?;
        assert_eq!(busy["outcome"], "worker_busy_noop");
        assert!(busy.get("leaseToken").is_none());
        assert_eq!(busy["goal"]["leaseGeneration"], goal["leaseGeneration"]);
        assert_eq!(busy["continuation"]["nativeTaskId"], "fixture-hourly-task");
        drop(guard);
        let acquired = claim()?;
        assert_eq!(acquired["outcome"], "recurring_acquired");
        assert_eq!(
            acquired["leaseGeneration"],
            goal["leaseGeneration"].as_i64().unwrap() + 1
        );
        assert_eq!(
            acquired["continuation"]["nativeTaskId"],
            "fixture-hourly-task"
        );
        Ok(())
    }
}

fn timestamp(time: OffsetDateTime) -> Result<String> {
    time.format(&Rfc3339).map_err(|_| RuntimeError::Unavailable)
}

fn record_run(
    db: &Connection,
    continuation: &Continuation,
    tick: &str,
    now: OffsetDateTime,
    outcome: &str,
    generation: Option<i64>,
) -> Result<()> {
    let native_task = continuation.task_id().ok_or(RuntimeError::Unavailable)?;
    let id = continuation.id()?;
    let hash = token_hash(&format!("{id}\0{tick}"));
    let run_id = format!("run-{}", &hash[..48]);
    let now = timestamp(now)?;
    db.execute(
        "INSERT INTO goal_scheduled_continuation_runs
            (id, continuation_id, run_key, native_task_id, observed_at, outcome,
             lease_generation, created_at, updated_at)
          VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?5, ?5)
          ON CONFLICT(continuation_id, run_key) DO UPDATE SET
            observed_at = excluded.observed_at, outcome = excluded.outcome,
            lease_generation = excluded.lease_generation, updated_at = excluded.updated_at
          WHERE excluded.outcome <> 'worker_busy_noop'
             OR goal_scheduled_continuation_runs.outcome NOT IN ('acquired', 'orphan_recovered')",
        params![run_id, id, tick, native_task, now, outcome, generation],
    )?;
    Ok(())
}
