use std::{collections::HashSet, sync::LazyLock};

use regex::Regex;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use crate::{Result, RuntimeError, store::Store};

use super::super::{
    CheckpointGoal, Evidence, StepUpdate, TrackedTask, json_string, require_goal, token_hash,
};
use super::{
    Continuation, Selector, bounded_text, conflict, has_scheduled_continuations, invalid, select,
};

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PrepareContinuation {
    goal_id: String,
    expected_revision: i64,
    expected_user_intent_revision: Option<i64>,
    current_phase: String,
    summary: String,
    next_action: String,
    #[serde(default)]
    step_updates: Vec<StepUpdate>,
    #[serde(default)]
    blockers: Vec<String>,
    #[serde(default)]
    evidence: Vec<Evidence>,
    active_task_ids: Option<Vec<String>>,
    tracked_tasks: Option<Vec<TrackedTask>>,
    resume_context: Option<Value>,
    connector_mention: Option<String>,
    successor_delay_minutes: Option<i64>,
    execution_preference: Option<ExecutionPreference>,
    #[serde(rename = "userConfirmed")]
    _user_confirmed: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ExecutionPreference {
    Cloud,
}

impl Store {
    pub(crate) fn prepare_scheduled_continuation(
        &self,
        workspace: &str,
        actor: &str,
        request: PrepareContinuation,
    ) -> Result<Value> {
        let mut connection = self.connection()?;
        let db = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let response = prepare(&db, workspace, actor, request)?;
        db.commit()?;
        Ok(response)
    }
}

fn prepare(
    db: &Connection,
    workspace: &str,
    actor: &str,
    request: PrepareContinuation,
) -> Result<Value> {
    let requested_goal = bounded_text(&request.goal_id, 128)?;
    let goal = require_goal(db, workspace, actor, requested_goal)?;
    if goal.status != "active" {
        return Err(conflict(
            "Preparing a scheduled task requires an active Goal",
        ));
    }
    let policy: Option<String> = db.query_row(
        "SELECT native_schedule_policy FROM goals WHERE id=?1",
        [requested_goal],
        |row| row.get(0),
    )?;
    if policy.as_deref() == Some("off") {
        return Err(conflict("Scheduled continuation is disabled for this goal"));
    }
    let wait = request.successor_delay_minutes.unwrap_or(60);
    if request.successor_delay_minutes.is_some() && !(2..=25).contains(&wait) {
        return Err(invalid(
            "A legacy first-firing delay must be 2 through 25 minutes",
        ));
    }
    let mention = checked_mention(request.connector_mention.as_deref())?;
    let _cloud = request.execution_preference;
    let tasks = super::super::normalize_tracking(
        request.active_task_ids.clone(),
        request.tracked_tasks.clone(),
    )?
    .unwrap_or_default();
    let fingerprint = token_hash(&json_string(&json!({
        "goalId": &request.goal_id, "revision": request.expected_revision,
        "intent": request.expected_user_intent_revision, "phase": &request.current_phase,
        "summary": &request.summary, "steps": &request.step_updates, "nextAction": &request.next_action,
        "blockers": &request.blockers, "evidence": &request.evidence, "tasks": &tasks,
        "resumeContext": &request.resume_context, "firstFire": wait, "connectorMention": mention,
    }))?);
    let existing = live_schedule(db, requested_goal)?;
    if let Some((id, source_revision, previous_fingerprint)) = &existing
        && *source_revision == request.expected_revision
        && *previous_fingerprint == fingerprint
    {
        let record = select(db, workspace, actor, Selector::Id(id))?;
        return prepared_response(record, super::super::snapshot(&goal, db)?, None);
    }
    if existing.is_none() && policy.as_deref() != Some("auto") {
        return Err(conflict(
            "Enable scheduled continuation for this goal before preparing a native task",
        ));
    }
    if request.blockers.len() > 20
        || request.evidence.len() > 20
        || request.step_updates.len() > 100
    {
        return Err(invalid(
            "The scheduled checkpoint exceeds its bounded plan or evidence limits",
        ));
    }

    let checkpoint = CheckpointGoal {
        workspace_id: Some(workspace.to_owned()),
        goal_id: goal.goal_id.clone(),
        expected_revision: request.expected_revision,
        expected_user_intent_revision: request.expected_user_intent_revision,
        current_phase: request.current_phase,
        summary: request.summary,
        next_action: request.next_action,
        step_updates: request.step_updates,
        blockers: request.blockers,
        evidence: request.evidence,
        resume_context: request.resume_context,
        active_task_ids: request.active_task_ids,
        tracked_tasks: request.tracked_tasks,
    };
    let updated = Store::checkpoint_in_transaction(db, workspace, actor, checkpoint)?;
    let (id, create) = if let Some((id, _, _)) = existing {
        (id, None)
    } else {
        ensure_recurring_schema(db)?;
        let id = Uuid::new_v4().to_string();
        let first_fire = OffsetDateTime::now_utc()
            .replace_nanosecond(0)
            .map_err(|_| RuntimeError::Unavailable)?
            + Duration::minutes(wait);
        let due = first_fire
            .format(&Rfc3339)
            .map_err(|_| RuntimeError::Unavailable)?;
        let session = format!("native-schedule:{}", goal.goal_id);
        db.execute(
            "INSERT INTO goal_scheduled_continuations
              (id, goal_id, source_session_id, generation, source_goal_revision, status, occurrence, interval_minutes,
               destination, execution_preference, due_at, request_fingerprint, version, created_at, updated_at)
             VALUES (?1, ?2, ?3, (SELECT coalesce(max(generation),0) + 1 FROM goal_scheduled_continuations
                                   WHERE goal_id = ?2),
                     ?4, 'prepared', 'interval', 60, 'current_chat', 'cloud', ?5, ?6, 0,
                     strftime('%Y-%m-%dT%H:%M:%fZ','now'), strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            params![id, goal.goal_id, session, request.expected_revision, due, fingerprint],
        )?;
        let schedule = schedule_request(&id, &goal.goal_id, workspace, &due, first_fire, mention);
        (id, Some(schedule))
    };
    let record = select(db, workspace, actor, Selector::Id(&id))?;
    prepared_response(record, updated, create)
}

fn ensure_recurring_schema(db: &Connection) -> Result<()> {
    const SCHEMA: &str = include_str!("schema.sql");
    if has_scheduled_continuations(db)? {
        let mut statement =
            db.prepare("SELECT name FROM pragma_table_info('goal_scheduled_continuations')")?;
        let columns = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<HashSet<_>>>()?;
        if !columns.contains("source_session_id") || !columns.contains("interval_minutes") {
            migrate_one_time_schema(db, &columns, SCHEMA)?;
            return Ok(());
        }
    }
    db.execute_batch(SCHEMA)?;
    Ok(())
}

fn migrate_one_time_schema(db: &Connection, columns: &HashSet<String>, schema: &str) -> Result<()> {
    const REQUIRED: &[&str] = &[
        "id",
        "goal_id",
        "generation",
        "source_goal_revision",
        "status",
        "occurrence",
        "destination",
        "execution_preference",
        "due_at",
        "request_fingerprint",
        "version",
        "created_at",
        "updated_at",
    ];
    const OPTIONAL: &[&str] = &[
        "source_session_id",
        "interval_minutes",
        "confirmed_runs_on",
        "pending_due_at",
        "native_task_id",
        "reschedule_reason",
        "reschedule_count",
        "last_collision_at",
        "last_rescheduled_at",
        "orphan_recovery_count",
        "last_detail",
        "claimed_at",
        "terminal_at",
    ];
    const RETIRED: &[&str] = &[
        "orphan_probe_started_at",
        "orphan_probe_lease_generation",
        "orphan_probe_activity_seq",
    ];
    let existing_ledger: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'goal_scheduled_continuation_runs')",
        [],
        |row| row.get(0),
    )?;
    if existing_ledger
        || !REQUIRED.iter().all(|name| columns.contains(*name))
        || !columns.iter().all(|name| {
            let name = name.as_str();
            REQUIRED.contains(&name) || OPTIONAL.contains(&name) || RETIRED.contains(&name)
        })
    {
        return Err(conflict(
            "The legacy scheduled-task records could not be migrated safely",
        ));
    }
    let selected = REQUIRED
        .iter()
        .chain(OPTIONAL)
        .copied()
        .filter(|name| columns.contains(*name))
        .collect::<Vec<_>>();
    let mut target = selected.join(",");
    let mut sources = target.clone();
    if !columns.contains("source_session_id") {
        target.push_str(",source_session_id");
        sources.push_str(",'legacy:unverified'");
    }
    db.execute_batch(
        "DROP INDEX IF EXISTS idx_goal_scheduled_continuations_one_live;
         ALTER TABLE goal_scheduled_continuations RENAME TO lnwjud_one_time_schedule_import;",
    )?;
    db.execute_batch(schema)?;
    let copied = db.execute(
        &format!(
            "INSERT INTO goal_scheduled_continuations({target})
                    SELECT {sources} FROM lnwjud_one_time_schedule_import"
        ),
        [],
    )?;
    let rows: i64 = db.query_row(
        "SELECT count(*) FROM lnwjud_one_time_schedule_import",
        [],
        |row| row.get(0),
    )?;
    if usize::try_from(rows).ok() != Some(copied) {
        return Err(conflict(
            "The legacy scheduled-task copy did not preserve every row",
        ));
    }
    db.execute_batch("DROP TABLE lnwjud_one_time_schedule_import;")?;
    Ok(())
}

fn live_schedule(db: &Connection, goal_id: &str) -> Result<Option<(String, i64, String)>> {
    if !has_scheduled_continuations(db)? {
        return Ok(None);
    }
    Ok(db.query_row(
        "SELECT id, source_goal_revision, request_fingerprint FROM goal_scheduled_continuations
          WHERE goal_id = ?1 AND status IN ('prepared','scheduled','create_uncertain',
              'reschedule_required','reschedule_failed','reschedule_uncertain',
              'cancel_required','cancel_failed','cancel_uncertain') ORDER BY generation DESC LIMIT 1",
        [goal_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).optional()?)
}

fn checked_mention(mention: Option<&str>) -> Result<Option<&str>> {
    static CONNECTOR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^(?:@[\p{L}\p{N}][\p{L}\p{N}\p{M}._-]*|\[\$[\p{L}\p{N}][\p{L}\p{N}\p{M}._-]*\]\(app://asdk_app_[0-9a-f]{32}\))$",
    ).expect("valid connector mention pattern")
    });
    if let Some(mention) = mention
        && (!CONNECTOR.is_match(bounded_text(mention, 128)?) || mention != mention.trim())
    {
        return Err(invalid(
            "Use the exact connector mention supplied by the host",
        ));
    }
    Ok(mention)
}

fn schedule_request(
    id: &str,
    goal: &str,
    workspace: &str,
    due: &str,
    start: OffsetDateTime,
    mention: Option<&str>,
) -> Value {
    let schedule = format!(
        "BEGIN:VEVENT\nDTSTART;TZID=UTC:{:04}{:02}{:02}T{:02}{:02}{:02}\nRRULE:FREQ=HOURLY;INTERVAL=1\nEND:VEVENT",
        start.year(),
        u8::from(start.month()),
        start.day(),
        start.hour(),
        start.minute(),
        start.second(),
    );
    let connector = mention.unwrap_or("Resolve the same lnwjud connector attached to this chat.");
    let prompt = format!(
        "{connector}\nUse the same authorized lnwjud connector and call claim_scheduled_continuation first for \
        continuationId={id}, goalId={goal}, workspaceId={workspace}. On recurring_acquired, \
        read the latest Goal, checkpoint and exact managed process/CI state; continue authorized work \
        and checkpoint evidence with resumeContext. Preserve the same hourly Native ChatGPT task. \
        On workspace_busy_noop, already_claimed or not_due, do not mutate or create another task. \
        On receipt_required, reconcile the actual native task receipt. On engineering_adoption_required, \
        inspect the existing Goal and adopt its policy only when supported and authorized; retry the same claim. \
        On terminal_cleanup_required, make the exact native task non-runnable and record its verified receipt. \
        On terminal_noop, do not execute work. Never fabricate receipts, switch hosts or bypass validation."
    );
    json!({
        "provider": "chatgpt_scheduled_task", "occurrence": "interval", "intervalMinutes": 60,
        "dueAt": due, "schedule": schedule, "scheduleTimeZone": "UTC", "destination": "current_chat",
        "executionPreference": "cloud", "continuationId": id, "name": format!("Continue lnwjud goal {goal}"),
        "prompt": prompt,
    })
}

fn prepared_response(
    continuation: Continuation,
    goal: Value,
    create: Option<Value>,
) -> Result<Value> {
    let creating = create.is_some();
    let reuse = continuation.status()? == "scheduled"
        && continuation.task_id().is_some()
        && matches!(
            continuation.record["confirmedRunsOn"].as_str(),
            Some("cloud" | "unverified")
        );
    let (action, next) = if creating {
        (
            "create",
            "create_native_recurring_task_and_record_receipt_before_yield",
        )
    } else if reuse {
        ("reuse", "continue_with_existing_recurring_watchdog")
    } else {
        (
            "reconcile",
            "reconcile_existing_native_watchdog_before_create_update_or_yield",
        )
    };
    let mut response = json!({
        "outcome": if creating { "prepared" } else { "already_prepared" },
        "watchdogAction": action, "goal": goal, "continuation": continuation.record,
        "currentRunMayContinue": true, "handoffReady": reuse, "nativeTaskConfirmationRequired": !reuse,
        "nextRequiredAction": next, "handoffDeadlineAt": null,
    });
    if let Some(request) = create {
        response["scheduleRequest"] = request;
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preparing_a_recurring_task_preserves_earlier_one_time_history() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let workspace = store.register_workspace(project.path())?;
        let actor = "schedule-fixture";
        let start = |key: &str| {
            let request = serde_json::from_value(json!({
                "goalKey": key, "objective": "Preserve existing schedule history", "scheduledContinuation": "auto",
            })).unwrap();
            store.run_goal(&workspace.id, actor, request)
        };
        let older = start("earlier-goal")?;
        let current = start("new-goal")?;
        let source = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../packages/storage/src/migrations/scheduled-continuation-migration.ts"
        ));
        let migration = source
            .split('`')
            .nth(1)
            .expect("legacy one-time schema SQL");
        let database = store.connection()?;
        database.execute_batch(migration)?;
        database.execute(
            "INSERT INTO goal_scheduled_continuations
              (id, goal_id, generation, source_goal_revision, status, occurrence, destination,
               execution_preference, confirmed_runs_on, due_at, native_task_id, request_fingerprint,
               version, last_detail, created_at, updated_at, claimed_at, terminal_at)
             VALUES ('historical', ?1, 3, 5, 'claimed', 'once', 'current_chat', 'cloud', 'cloud',
               '2026-11-29T00:00:00Z', 'original-task', 'original-fingerprint', 7, 'original detail',
               '2026-11-28T23:00:00Z', '2026-11-29T00:00:01Z', '2026-11-29T00:00:00Z', '2026-11-29T00:00:01Z')",
            [older["goalId"].as_str().expect("earlier goal ID")],
        )?;
        drop(database);

        let request = serde_json::from_value(json!({
            "goalId": current["goalId"], "expectedRevision": current["revision"],
            "currentPhase": "Prepare", "summary": "Retain earlier state", "nextAction": "Verify the fixture",
        })).unwrap();
        let prepared = store.prepare_scheduled_continuation(&workspace.id, actor, request)?;
        assert_eq!(prepared["outcome"], "prepared");
        assert_eq!(prepared["continuation"]["occurrence"], "interval");
        let connection = store.connection()?;
        let preserved: (String, String, String, i64, String) = connection.query_row(
            "SELECT status, occurrence, native_task_id, version, last_detail
               FROM goal_scheduled_continuations WHERE id = 'historical'",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )?;
        assert_eq!(
            preserved,
            (
                "claimed".into(),
                "once".into(),
                "original-task".into(),
                7,
                "original detail".into()
            )
        );
        Ok(())
    }
}
