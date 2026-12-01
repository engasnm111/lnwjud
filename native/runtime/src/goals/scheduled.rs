use rusqlite::{Connection, TransactionBehavior, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use super::{
    bounded_text, conflict, has_scheduled_continuations, invalid, read_scheduled_continuation,
};
use crate::{Result, RuntimeError, store::Store};

mod claim;
mod prepare;

pub(crate) use claim::ClaimContinuation;
pub(crate) use prepare::PrepareContinuation;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CancelContinuation {
    continuation_id: Option<String>,
    goal_id: Option<String>,
    latest: Option<bool>,
    expected_version: u64,
    #[serde(rename = "userConfirmed")]
    _user_confirmed: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ScheduleReceipt {
    continuation_id: String,
    expected_version: u64,
    outcome: ReceiptOutcome,
    native_task_id: Option<String>,
    due_at: Option<String>,
    native_cancellation_receipt: Option<NativeReceipt>,
    user_cancellation_receipt: Option<UserReceipt>,
    user_confirmed: Option<bool>,
    runs_on: Option<HostExecution>,
    detail: Option<String>,
}

#[derive(Deserialize, JsonSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ReceiptOutcome {
    Created,
    CreateFailed,
    CreateUncertain,
    Cancelled,
    CancelFailed,
    CancelUncertain,
}

impl ReceiptOutcome {
    fn creation(self) -> bool {
        matches!(
            self,
            Self::Created | Self::CreateFailed | Self::CreateUncertain
        )
    }

    fn status(self) -> &'static str {
        match self {
            Self::Created => "scheduled",
            Self::CreateFailed => "create_failed",
            Self::CreateUncertain => "create_uncertain",
            Self::Cancelled => "cancelled",
            Self::CancelFailed => "cancel_failed",
            Self::CancelUncertain => "cancel_uncertain",
        }
    }
}

#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum HostExecution {
    Cloud,
    Unverified,
}

impl HostExecution {
    fn name(self) -> &'static str {
        match self {
            Self::Cloud => "cloud",
            Self::Unverified => "unverified",
        }
    }
}

#[derive(Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NativeReceipt {
    provider: String,
    native_task_id: String,
    operation: String,
    state: String,
    observed_at: String,
}

#[derive(Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UserReceipt {
    source: String,
    native_task_id: String,
    action: String,
    observed_at: String,
}

enum Selector<'a> {
    Id(&'a str),
    Latest(&'a str),
}

impl<'a> Selector<'a> {
    fn parse(id: Option<&'a str>, goal: Option<&'a str>, latest: Option<bool>) -> Result<Self> {
        match (id, goal, latest) {
            (Some(id), None, None) => Ok(Self::Id(bounded_text(id, 128)?)),
            (None, Some(goal), Some(true)) => Ok(Self::Latest(bounded_text(goal, 128)?)),
            _ => Err(invalid(
                "Provide continuationId or goalId with latest set to true",
            )),
        }
    }
}

struct Continuation {
    record: Value,
    goal_terminal_at: Option<String>,
}

impl Continuation {
    fn id(&self) -> Result<&str> {
        self.record["continuationId"]
            .as_str()
            .ok_or(RuntimeError::Unavailable)
    }

    fn status(&self) -> Result<&str> {
        self.record["status"]
            .as_str()
            .ok_or(RuntimeError::Unavailable)
    }

    fn require_version(&self, expected: u64) -> Result<()> {
        if self.record["version"].as_u64() != Some(expected) {
            return Err(conflict("Scheduled continuation version is stale"));
        }
        Ok(())
    }

    fn task_id(&self) -> Option<&str> {
        self.record["nativeTaskId"].as_str()
    }
}

fn select(
    db: &Connection,
    workspace: &str,
    actor: &str,
    target: Selector<'_>,
) -> Result<Continuation> {
    let missing = || invalid("Scheduled continuation was not found");
    if !has_scheduled_continuations(db)? {
        return Err(missing());
    }
    let (column, key) = match target {
        Selector::Id(value) => ("id", value),
        Selector::Latest(value) => ("goal_id", value),
    };
    let query = format!(
        "SELECT s.*, g.owner_client_id, g.terminal_at AS goal_terminal_at
           FROM goal_scheduled_continuations s JOIN goals g ON g.id = s.goal_id
          WHERE g.workspace_id = ?1 AND s.{column} = ?2
          ORDER BY s.generation DESC LIMIT 1"
    );
    let mut statement = db.prepare_cached(&query)?;
    let mut rows = statement.query([workspace, key])?;
    let row = rows.next()?.ok_or_else(missing)?;
    if row.get::<_, String>("owner_client_id")? != actor {
        return Err(RuntimeError::Denied(
            "The goal belongs to another client".to_owned(),
        ));
    }
    Ok(Continuation {
        record: read_scheduled_continuation(row)?,
        goal_terminal_at: row.get("goal_terminal_at")?,
    })
}

pub(super) fn snapshot(
    db: &Connection,
    workspace: &str,
    actor: &str,
    request: super::GetScheduledContinuation,
) -> Result<Value> {
    let target = Selector::parse(
        request.continuation_id.as_deref(),
        request.goal_id.as_deref(),
        request.latest,
    )?;
    Ok(select(db, workspace, actor, target)?.record)
}

impl Store {
    pub(crate) fn cancel_scheduled_continuation(
        &self,
        workspace: &str,
        actor: &str,
        request: CancelContinuation,
    ) -> Result<Value> {
        // The legacy MCP connector may carry this transport metadata.
        let CancelContinuation {
            continuation_id,
            goal_id,
            latest,
            expected_version,
            _user_confirmed: _,
        } = request;
        let target = Selector::parse(continuation_id.as_deref(), goal_id.as_deref(), latest)?;
        let mut connection = self.connection()?;
        let db = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut current = select(&db, workspace, actor, target)?;
        current.require_version(expected_version)?;
        let id = current.id()?.to_owned();
        let (outcome, next) = match (current.status()?, current.task_id()) {
            ("cancelled" | "superseded", _) => ("already_cancelled", None),
            ("claimed" | "terminal_noop", _) => ("already_fired", None),
            ("cancel_required", Some(_)) => ("cleanup_required", None),
            (
                "scheduled"
                | "create_uncertain"
                | "reschedule_required"
                | "reschedule_failed"
                | "reschedule_uncertain"
                | "cancel_failed"
                | "cancel_uncertain",
                Some(_),
            ) => ("cleanup_required", Some("cancel_required")),
            ("prepared" | "create_failed", None) => ("cancelled", Some("superseded")),
            ("cancel_uncertain", None) => ("native_task_unverified", None),
            _ => ("native_task_unverified", Some("cancel_uncertain")),
        };
        if let Some(next) = next {
            update(
                &db,
                &id,
                expected_version,
                next,
                "Cancellation requested by the goal owner",
            )?;
            current = select(&db, workspace, actor, Selector::Id(&id))?;
        }
        let cancellation = cancellation_instruction(&current)?;
        db.commit()?;
        Ok(
            json!({ "outcome": outcome, "continuation": current.record, "cancellation": cancellation }),
        )
    }

    pub(crate) fn record_schedule_receipt(
        &self,
        workspace: &str,
        actor: &str,
        request: ScheduleReceipt,
    ) -> Result<Value> {
        let id = bounded_text(&request.continuation_id, 128)?;
        let mut connection = self.connection()?;
        let db = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = select(&db, workspace, actor, Selector::Id(id))?;
        current.require_version(request.expected_version)?;
        let note = request
            .detail
            .as_deref()
            .map(|text| bounded_text(text, 1024))
            .transpose()?;
        if request.outcome.creation() {
            record_creation(&db, &current, &request, note)?;
            let result = select(&db, workspace, actor, Selector::Id(id))?.record;
            db.commit()?;
            return Ok(result);
        }
        if request.due_at.is_some() {
            return Err(invalid(
                "Use the due time only with a native creation receipt",
            ));
        }
        if !matches!(
            current.status()?,
            "cancel_required" | "cancel_failed" | "cancel_uncertain"
        ) {
            return Err(conflict("This continuation has no pending cleanup"));
        }
        if let Some(supplied) = &request.native_task_id
            && current.task_id() != Some(bounded_text(supplied, 512)?)
        {
            return Err(conflict(
                "Cancellation receipt must match the stored native task ID",
            ));
        }
        let detail = if request.outcome == ReceiptOutcome::Cancelled {
            confirmed_cleanup(&current, &request, note)?
        } else {
            if request.native_cancellation_receipt.is_some()
                || request.user_cancellation_receipt.is_some()
            {
                return Err(invalid("Cleanup evidence requires a cancelled outcome"));
            }
            note.unwrap_or_default().to_owned()
        };
        update(
            &db,
            id,
            request.expected_version,
            request.outcome.status(),
            &detail,
        )?;
        let result = select(&db, workspace, actor, Selector::Id(id))?.record;
        db.commit()?;
        Ok(result)
    }
}

fn record_creation(
    db: &Connection,
    current: &Continuation,
    request: &ScheduleReceipt,
    note: Option<&str>,
) -> Result<()> {
    if request.native_cancellation_receipt.is_some() || request.user_cancellation_receipt.is_some()
    {
        return Err(invalid(
            "Use cancellation evidence only with a cancelled outcome",
        ));
    }
    let id = request
        .native_task_id
        .as_deref()
        .map(|id| bounded_text(id, 512))
        .transpose()?;
    if let (Some(stored), Some(supplied)) = (current.task_id(), id)
        && stored != supplied
    {
        return Err(conflict(
            "The native task ID for this continuation is already recorded",
        ));
    }
    let runs_on = request.runs_on.map(HostExecution::name);
    let status = current.status()?;
    if request.outcome == ReceiptOutcome::Created {
        let due = request
            .due_at
            .as_deref()
            .ok_or_else(|| invalid("Supply the native task's reported due time"))?;
        let reserved_due = current.record["dueAt"]
            .as_str()
            .ok_or(RuntimeError::Unavailable)?;
        if id.is_none() || runs_on.is_none() || instant(due)? != instant(reserved_due)? {
            return Err(conflict(
                "Confirm the exact native task ID, due time and execution mode",
            ));
        }
        if status == "scheduled" && id == current.task_id() {
            return Ok(());
        }
    } else {
        if request.due_at.is_some() {
            return Err(invalid(
                "Use the due time only with a native creation receipt",
            ));
        }
        if request.outcome == ReceiptOutcome::CreateFailed
            && (current.task_id().is_some() || id.is_some())
        {
            return Err(conflict(
                "Reconcile the recorded native task ID before authorizing a replacement",
            ));
        }
    }
    if !matches!(status, "prepared" | "create_failed" | "create_uncertain") {
        return Err(conflict(
            "This continuation has no pending native task creation",
        ));
    }
    let version = i64::try_from(request.expected_version)
        .map_err(|_| invalid("Continuation version is out of range"))?;
    let changed = db.execute(
        "UPDATE goal_scheduled_continuations SET status = ?3, version = version + 1,
            native_task_id = coalesce(native_task_id, ?4), confirmed_runs_on = coalesce(?5, confirmed_runs_on),
            last_detail = ?6, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
            terminal_at = CASE WHEN ?3 = 'create_failed' THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') END
          WHERE id = ?1 AND version = ?2",
        params![current.id()?, version, request.outcome.status(), id, runs_on, note],
    )?;
    if changed != 1 {
        return Err(conflict(
            "The continuation changed before the native task receipt could be recorded",
        ));
    }
    Ok(())
}

fn update(db: &Connection, id: &str, expected: u64, status: &str, detail: &str) -> Result<()> {
    let expected =
        i64::try_from(expected).map_err(|_| invalid("Continuation version is out of range"))?;
    let changed = db.execute(
        "UPDATE goal_scheduled_continuations
            SET status = ?3, version = version + 1, last_detail = ?4,
                updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                terminal_at = CASE WHEN ?3 IN ('cancelled','superseded')
                    THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') END
          WHERE id = ?1 AND version = ?2",
        params![id, expected, status, detail],
    )?;
    if changed != 1 {
        return Err(conflict(
            "Scheduled continuation changed before cleanup could be recorded",
        ));
    }
    Ok(())
}

fn cancellation_instruction(current: &Continuation) -> Result<Value> {
    let status = current.status()?;
    if matches!(status, "cancel_required" | "cancel_failed")
        && let Some(id) = current.task_id()
    {
        return Ok(json!({
            "action": "make_native_task_non_runnable", "continuationId": current.id()?,
            "nativeTaskId": id, "provider": "chatgpt_scheduled_task",
            "expectedContinuationVersion": current.record["version"], "receiptRequired": true,
            "requiredEffect": "non_runnable", "reason": "live_task_confirmed"
        }));
    }
    let reason = match status {
        "superseded" => return Ok(json!({ "action": "none", "reason": "no_live_task" })),
        "cancelled" => "already_cancelled",
        "claimed" | "terminal_noop" => "already_fired",
        _ => "native_task_unverified",
    };
    let mut result = json!({ "action": "none", "reason": reason, "continuationId": current.id()? });
    if let Some(id) = current.task_id() {
        result["nativeTaskId"] = id.into();
    }
    Ok(result)
}

fn confirmed_cleanup(
    current: &Continuation,
    request: &ScheduleReceipt,
    note: Option<&str>,
) -> Result<String> {
    let (id, observed, proof) = match (
        &request.native_cancellation_receipt,
        &request.user_cancellation_receipt,
    ) {
        (Some(receipt), None)
            if receipt.provider == "chatgpt_scheduled_task"
                && matches!(
                    (receipt.operation.as_str(), receipt.state.as_str()),
                    ("delete", "deleted" | "not_found") | ("disable", "disabled")
                ) =>
        {
            (
                &receipt.native_task_id,
                &receipt.observed_at,
                json!({ "nativeCancellationReceipt": receipt, "detail": note }),
            )
        }
        (None, Some(receipt))
            if request.user_confirmed == Some(true)
                && receipt.source == "user_confirmation"
                && receipt.action == "deleted_in_chatgpt_scheduled_tasks_ui" =>
        {
            (
                &receipt.native_task_id,
                &receipt.observed_at,
                json!({ "userCancellationReceipt": receipt, "detail": note }),
            )
        }
        _ => {
            return Err(invalid(
                "Use one matching native host cleanup receipt or explicit user confirmation of manual deletion",
            ));
        }
    };
    if current.task_id() != Some(bounded_text(id, 512)?) {
        return Err(conflict(
            "Cancellation receipt must match the stored native task ID",
        ));
    }
    let observed = instant(observed)?;
    let created = current.record["createdAt"]
        .as_str()
        .ok_or(RuntimeError::Unavailable)?;
    if observed < instant(created)? {
        return Err(conflict(
            "Cleanup evidence predates the scheduled continuation",
        ));
    }
    if request.native_cancellation_receipt.is_some()
        && let Some(terminal) = &current.goal_terminal_at
        && observed < instant(terminal)?
    {
        return Err(conflict(
            "Native cleanup evidence predates durable goal termination",
        ));
    }
    super::json_string(&proof)
}

fn instant(value: &str) -> Result<OffsetDateTime> {
    OffsetDateTime::parse(bounded_text(value, 64)?, &Rfc3339)
        .map_err(|_| invalid("Use an RFC 3339 observation time"))
}

pub(super) fn require_cleanup_before_completion(db: &Connection, goal_id: &str) -> Result<()> {
    if has_scheduled_continuations(db)?
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM goal_scheduled_continuations WHERE goal_id = ?1
           AND status IN ('cancel_required','cancel_failed','cancel_uncertain'))",
            [goal_id],
            |row| row.get(0),
        )?
    {
        return Err(conflict(
            "Confirm that the native scheduled task is non-runnable before completing the goal",
        ));
    }
    Ok(())
}

pub(super) fn verify_write_owner(db: &Connection, workspace: &str, owner: &str) -> Result<()> {
    let foreign: bool = has_scheduled_continuations(db)? && db.query_row(
        "SELECT EXISTS(SELECT 1 FROM goals g JOIN goal_scheduled_continuations s ON s.goal_id = g.id
          WHERE g.workspace_id = ?1 AND g.id <> ?2 AND g.status = 'active' AND s.status IN (
            'prepared','scheduled','create_uncertain','reschedule_required','reschedule_failed','reschedule_uncertain'))",
        [workspace, owner],
        |row| row.get(0),
    )?;
    if foreign {
        return Err(conflict(
            "A different rolling Goal owns mutation in this workspace",
        ));
    }
    Ok(())
}

pub(super) fn verify_no_legacy_writes(db: &Connection, workspace: &str) -> Result<()> {
    let legacy_table: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'goal_fenced_mutation_calls')",
        [],
        |row| row.get(0),
    )?;
    let unfinished: bool = legacy_table && db.query_row(
        "SELECT EXISTS(SELECT 1 FROM goal_fenced_mutation_calls c JOIN goals g ON g.id = c.goal_id
            WHERE g.workspace_id = ?1 AND c.completed_at IS NULL)",
        [workspace],
        |row| row.get(0),
    )?;
    if unfinished {
        return Err(conflict(
            "A migrated workspace writer still requires verified reconciliation",
        ));
    }
    Ok(())
}
