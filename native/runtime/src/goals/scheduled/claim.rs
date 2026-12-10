use rusqlite::{Connection, TransactionBehavior, params};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{Result, RuntimeError, jobs, store::Store};

use super::super::{
    Goal, goal_fields, require_goal, require_native_engineering_policy, token_hash,
};
use super::{
    Continuation, Selector, bounded_text, cancellation_instruction, conflict, instant, select,
    update,
};

const INTERVAL_SECONDS: i64 = 3600;
const EARLY_SECONDS: i64 = 120;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ClaimContinuation {
    continuation_id: String,
    goal_id: Option<String>,
    workspace_id: Option<String>,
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

    let schedule_policy: Option<String> = db.query_row(
        "SELECT native_schedule_policy FROM goals WHERE id=?1",
        [&goal.goal_id],
        |row| row.get(0),
    )?;
    if (goal.status != "active" || schedule_policy.as_deref() == Some("off"))
        && matches!(status, "scheduled" | "create_uncertain")
    {
        let id = continuation.id()?.to_owned();
        let version = continuation.record["version"]
            .as_u64()
            .ok_or(RuntimeError::Unavailable)?;
        update(
            db,
            &id,
            version,
            "cancel_required",
            "Terminal or opted-out goal requires cleanup of its native task",
        )?;
        continuation = select(db, &goal.workspace_id, actor, Selector::Id(&id))?;
    }
    let status = continuation.status()?;
    if matches!(
        status,
        "cancel_required" | "cancel_failed" | "cancel_uncertain"
    ) {
        record_run(db, &continuation, &tick, now, "terminal_cleanup_required")?;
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
    if mutation_busy
        || jobs::active_in_workspace(db, &goal.workspace_id)?
        || store
            .desktop_processes
            .blocks_workspace_mutation(&goal.workspace_id)
        || store
            .mcp_processes
            .has_active_in_workspace(&goal.workspace_id)?
    {
        return busy(db, &goal, &continuation, &tick, now, tick_wait);
    }

    // Imported Engineering policy is an actionable recovery condition, not a
    // running worker. Do not consume the interval before explicit adoption.
    match require_native_engineering_policy(&goal) {
        Ok(()) => {}
        Err(RuntimeError::Conflict(_)) => {
            let mut response = no_work(
                &goal,
                &continuation,
                "engineering_adoption_required",
                Some(&tick),
            )?;
            response["nextRequiredAction"] =
                "inspect_and_adopt_existing_engineering_goal_then_retry_claim".into();
            return Ok(response);
        }
        Err(error) => return Err(error),
    }

    // Recording delivery prevents duplicate notifications for this interval.
    // It grants no authority over workspace operations.
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM goal_scheduled_continuation_runs
         WHERE continuation_id=?1 AND run_key=?2 AND outcome IN ('acquired','orphan_recovered'))",
        params![continuation.id()?, tick],
        |row| row.get::<_, bool>(0),
    )? {
        return no_work(&goal, &continuation, "already_claimed", Some(&tick));
    }
    record_run(db, &continuation, &tick, now, "acquired")?;
    let mut state = goal_fields(&goal)?;
    state["acquired"] = true.into();
    Ok(json!({
        "outcome":"recurring_acquired", "continuation":continuation.record, "goal":state,
        "runKey":tick, "currentWakeMayReturn":false,
        "nextRequiredAction":"continue_work_with_existing_recurring_watchdog"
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
    record_run(db, continuation, tick, now, "workspace_busy_noop")?;
    let mut response = no_work(goal, continuation, "workspace_busy_noop", Some(tick))?;
    response["retryAfterSeconds"] = retry.max(1).into();
    response["nextRequiredAction"] = "return_without_mutation_and_wait_for_next_interval".into();
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_goal_completion_requires_finished_plan_and_no_blockers() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let workspace = store.register_workspace(project.path())?.id;
        let actor = "fixture-owner";
        let goal = store.run_goal(
            &workspace,
            actor,
            serde_json::from_value(json!({
                "goalKey":"complete-plan", "objective":"Validate completion",
                "plan":{"steps":[{"id":"verify","title":"Verify behavior"}]}
            }))
            .unwrap(),
        )?;
        let finish = |revision: &Value| {
            store.finish_goal(
                &workspace,
                actor,
                serde_json::from_value(json!({"goalId":goal["goalId"],"expectedRevision":revision,
                "status":"completed","summary":"Verified completion"}))
                .unwrap(),
            )
        };
        assert!(matches!(
            finish(&goal["revision"]),
            Err(RuntimeError::Conflict(_))
        ));
        let blocked = store.checkpoint_goal(&workspace, actor, serde_json::from_value(json!({
            "goalId":goal["goalId"], "expectedRevision":goal["revision"],
            "currentPhase":"verify", "summary":"Observed blocker", "nextAction":"Resolve blocker",
            "stepUpdates":[{"stepId":"verify","status":"completed"}], "blockers":["pending evidence"]
        })).unwrap())?;
        assert!(matches!(
            finish(&blocked["revision"]),
            Err(RuntimeError::Conflict(_))
        ));
        let ready = store.checkpoint_goal(
            &workspace,
            actor,
            serde_json::from_value(json!({
                "goalId":goal["goalId"], "expectedRevision":blocked["revision"],
                "currentPhase":"verify", "summary":"Evidence verified", "nextAction":"Finish",
                "blockers":[]
            }))
            .unwrap(),
        )?;
        assert_eq!(finish(&ready["revision"])?["status"], "completed");
        Ok(())
    }

    #[test]
    fn due_claim_checks_actual_mutation_not_abandoned_worker_state() -> Result<()> {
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
            "goalId":goal["goalId"], "expectedRevision":goal["revision"],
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
        assert_eq!(busy["outcome"], "workspace_busy_noop");
        assert!(busy.get("leaseToken").is_none());
        assert_eq!(busy["continuation"]["nativeTaskId"], "fixture-hourly-task");
        drop(guard);
        store.connection()?.execute(
            "UPDATE goals SET engineering_metadata_json=?2 WHERE id=?1",
            params![
                goal["goalId"].as_str().unwrap(),
                r#"{"nativePolicyVersion":0}"#
            ],
        )?;
        assert_eq!(claim()?["outcome"], "engineering_adoption_required");
        store.connection()?.execute(
            "UPDATE goals SET engineering_metadata_json=NULL WHERE id=?1",
            [goal["goalId"].as_str().unwrap()],
        )?;
        let acquired = claim()?;
        assert_eq!(acquired["outcome"], "recurring_acquired");
        assert!(acquired.get("leaseToken").is_none());
        assert_eq!(
            acquired["continuation"]["nativeTaskId"],
            "fixture-hourly-task"
        );
        assert_eq!(claim()?["outcome"], "already_claimed");
        store.run_goal(
            &workspace,
            actor,
            serde_json::from_value(json!({
                "goalKey":"scheduled-mutation-fence", "objective":"Validate scheduling",
                "scheduledContinuation":"off"
            }))
            .unwrap(),
        )?;
        let cleanup = claim()?;
        assert_eq!(cleanup["outcome"], "terminal_cleanup_required");
        assert_eq!(
            cleanup["continuation"]["nativeTaskId"],
            "fixture-hourly-task"
        );
        assert_eq!(cleanup["goal"]["status"], "active");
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
) -> Result<()> {
    let native_task = continuation.task_id().ok_or(RuntimeError::Unavailable)?;
    let id = continuation.id()?;
    let hash = token_hash(&format!("{id}\0{tick}"));
    let run_id = format!("run-{}", &hash[..48]);
    let now = timestamp(now)?;
    db.execute(
        "INSERT INTO goal_scheduled_continuation_runs
            (id, continuation_id, run_key, native_task_id, observed_at, outcome,
             created_at, updated_at)
          VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?5, ?5)
          ON CONFLICT(continuation_id, run_key) DO UPDATE SET
            observed_at = excluded.observed_at, outcome = excluded.outcome,
            updated_at = excluded.updated_at
          WHERE excluded.outcome <> 'workspace_busy_noop'
             OR goal_scheduled_continuation_runs.outcome NOT IN ('acquired', 'orphan_recovered')",
        params![run_id, id, tick, native_task, now, outcome],
    )?;
    Ok(())
}
