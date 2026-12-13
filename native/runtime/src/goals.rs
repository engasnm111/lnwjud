//! Durable Goal state and revision-checked checkpoints shared by the native transports.

mod scheduled;

pub(crate) use scheduled::{
    CancelContinuation, ClaimContinuation, PrepareContinuation, ScheduleReceipt,
};

use std::{collections::HashSet, error::Error, io};

use rusqlite::functions::FunctionFlags;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, types::Type};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{Result, RuntimeError, store::Store};
use crate::{engineering::InspectDiff, git::SourceState};

const GOAL_COLUMNS: &str =
    "id, workspace_id, goal_key, owner_client_id, objective, plan_json, status, revision,
    current_phase, next_action, blockers_json, active_task_ids_json,
    created_at, updated_at, acceptance_criteria_json, user_intent_revision, iteration_policy_json,
    tracked_tasks_json, engineering_metadata_json, current_context_capsule_id, workflow_json";
const MAX_CHECKPOINT_BYTES: usize = 128 * 1024;
const GOAL_CONTRACT_READER_VERSION: i64 = 4;

pub(crate) struct ObservationContext {
    pub objective: String,
    pub scoped_path: Option<std::path::PathBuf>,
    pub policy_digest: String,
}

pub(crate) struct LegacyEngineeringAdoption<'a> {
    pub goal_id: &'a str,
    pub expected_revision: i64,
    pub metadata: &'a Value,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunGoal {
    pub workspace_id: Option<String>,
    pub goal_key: String,
    pub objective: Option<String>,
    pub plan: Option<NewPlan>,
    pub acceptance_criteria: Option<Vec<NewCriterion>>,
    pub scheduled_continuation: Option<Scheduling>,
}

impl RunGoal {
    pub(crate) fn from_engineering(
        goal_key: String,
        objective: String,
        steps: Value,
    ) -> Result<Self> {
        let steps = serde_json::from_value(steps).map_err(|_| RuntimeError::Unavailable)?;
        Ok(Self {
            workspace_id: None,
            goal_key,
            objective: Some(objective),
            plan: Some(NewPlan { steps }),
            acceptance_criteria: None,
            scheduled_continuation: None,
        })
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Scheduling {
    Off,
    Auto,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NewPlan {
    steps: Vec<NewCriterion>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NewCriterion {
    id: String,
    title: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct Plan {
    steps: Vec<PlanStep>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct PlanStep {
    id: String,
    title: String,
    status: StepStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum StepStatus {
    Pending,
    InProgress,
    Completed,
    Blocked,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StepUpdate {
    step_id: String,
    status: StepStatus,
    summary: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GetGoal {
    pub goal_id: Option<String>,
    pub workspace_id: Option<String>,
    pub goal_key: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct GetScheduledContinuation {
    continuation_id: Option<String>,
    goal_id: Option<String>,
    latest: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListGoals {
    pub workspace_id: Option<String>,
    status: Option<GoalStatus>,
    #[schemars(range(min = 1, max = 50))]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum GoalStatus {
    Active,
    Completed,
    Failed,
    Blocked,
    Cancelled,
}

impl GoalStatus {
    fn name(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Blocked => "blocked",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TrackedTask {
    task_id: String,
    provider: TaskProvider,
    role: TaskRole,
    cancel_with_goal: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, Eq, Hash, PartialEq)]
#[serde(rename_all = "snake_case")]
enum TaskProvider {
    Process,
    Codex,
    Shell,
    #[serde(skip_deserializing)]
    #[schemars(skip)]
    LegacyAuto,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum TaskRole {
    BlockingJob,
    SupportingService,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CheckpointGoal {
    pub workspace_id: Option<String>,
    pub goal_id: String,
    pub expected_revision: i64,
    pub expected_user_intent_revision: Option<i64>,
    pub current_phase: String,
    pub summary: String,
    pub next_action: String,
    #[serde(default)]
    step_updates: Vec<StepUpdate>,
    #[serde(default)]
    pub blockers: Vec<String>,
    #[serde(default)]
    pub evidence: Vec<Evidence>,
    pub resume_context: Option<Value>,
    active_task_ids: Option<Vec<String>>,
    tracked_tasks: Option<Vec<TrackedTask>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateAcceptance {
    pub workspace_id: Option<String>,
    pub goal_id: String,
    pub expected_revision: i64,
    pub expected_user_intent_revision: Option<i64>,
    updates: Vec<CriterionUpdate>,
    summary: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ReviseIntent {
    pub workspace_id: Option<String>,
    goal_id: String,
    expected_revision: i64,
    expected_user_intent_revision: i64,
    #[schemars(length(min = 1, max = 8192))]
    steering: String,
    #[schemars(length(min = 1, max = 4096))]
    next_action: Option<String>,
    #[serde(default)]
    #[schemars(length(max = 32))]
    stale_engineering_gate_ids: Vec<String>,
    #[serde(default, rename = "userConfirmed")]
    _user_confirmed: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CriterionUpdate {
    criterion_id: String,
    status: CriterionStatus,
    evidence: Option<Vec<Evidence>>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum CriterionStatus {
    Pending,
    Completed,
    Blocked,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    kind: EvidenceKind,
    value: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum EvidenceKind {
    Path,
    Hash,
    Task,
    Note,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FinishGoal {
    pub workspace_id: Option<String>,
    pub goal_id: String,
    pub expected_revision: i64,
    pub expected_user_intent_revision: Option<i64>,
    pub status: FinishStatus,
    pub summary: String,
    #[serde(default)]
    pub evidence: Vec<Evidence>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FinishStatus {
    #[serde(skip)]
    #[schemars(skip)]
    Cancelled,
    Completed,
    Failed,
    Blocked,
}

impl FinishStatus {
    fn value(&self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Blocked => "blocked",
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Goal {
    goal_id: String,
    workspace_id: String,
    goal_key: String,
    #[serde(skip)]
    owner_client_id: String,
    objective: String,
    plan: Plan,
    status: String,
    revision: i64,
    current_phase: String,
    next_action: String,
    blockers: Vec<String>,
    active_task_ids: Vec<String>,
    created_at: String,
    updated_at: String,
    acceptance_criteria: Vec<Value>,
    user_intent_revision: i64,
    iteration_policy: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    tracked_tasks: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    engineering: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    current_context_capsule_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workflow: Option<Value>,
}

pub(crate) fn configure_connection(db: &Connection) -> Result<()> {
    let compatibility: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'runtime_compatibility')",
        [],
        |row| row.get(0),
    )?;
    if compatibility {
        let floor: Option<i64> = db
            .query_row(
                "SELECT minimum_reader FROM runtime_compatibility WHERE scope = 'goal_contract'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if !matches!(floor, Some(1..=GOAL_CONTRACT_READER_VERSION)) {
            return Err(conflict(
                "The profile requires a different Goal contract version",
            ));
        }
    }
    db.create_scalar_function(
        "lnwjud_goal_contract_schema",
        0,
        FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_INNOCUOUS,
        |_| Ok(GOAL_CONTRACT_READER_VERSION),
    )?;
    Ok(())
}

pub(crate) fn prepare_schema(db: &Connection) -> Result<()> {
    db.execute_batch(include_str!("goal-schema.sql"))?;
    for (table, name, definition) in [
        (
            "goals",
            "acceptance_criteria_json",
            "TEXT NOT NULL DEFAULT '[]'",
        ),
        (
            "goals",
            "user_intent_revision",
            "INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "goals",
            "iteration_policy_json",
            "TEXT NOT NULL DEFAULT '{\"mode\":\"outcome\",\"maxIterations\":1,\"currentIteration\":0,\"stopOnNoNewEvidence\":true}'",
        ),
        ("goals", "tracked_tasks_json", "TEXT"),
        ("goals", "engineering_metadata_json", "TEXT"),
        ("goals", "current_context_capsule_id", "TEXT"),
        ("goals", "workflow_json", "TEXT"),
        (
            "goals",
            "native_schedule_policy",
            "TEXT CHECK(native_schedule_policy IN ('auto','off'))",
        ),
        ("goal_checkpoints", "tracked_tasks_json", "TEXT"),
        ("goal_checkpoints", "resume_context_json", "TEXT"),
    ] {
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
            [table, name],
            |row| row.get(0),
        )?;
        if !exists {
            db.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN {name} {definition}"
            ))?;
        }
    }
    // Older native profiles and staged Electron profiles stored worker credentials here.
    // Drop only the retired columns. Goal rows and their foreign-key dependents remain intact.
    for column in [
        "lease_owner_client_id",
        "lease_owner_session_id",
        "lease_token_hash",
        "lease_duration_seconds",
        "lease_generation",
        "lease_activity_seq",
        "lease_heartbeat_at",
        "lease_expires_at",
    ] {
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('goals') WHERE name = ?1)",
            [column],
            |row| row.get(0),
        )?;
        if exists {
            db.execute_batch(&format!("ALTER TABLE goals DROP COLUMN {column}"))?;
        }
    }
    for column in [
        "orphan_probe_started_at",
        "orphan_probe_lease_generation",
        "orphan_probe_activity_seq",
    ] {
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('goal_scheduled_continuations') WHERE name = ?1)",
            [column],
            |row| row.get(0),
        )?;
        if exists {
            db.execute_batch(&format!(
                "ALTER TABLE goal_scheduled_continuations DROP COLUMN {column}"
            ))?;
        }
    }
    scheduled::migrate_run_history(db)?;
    db.prepare(&format!("SELECT {GOAL_COLUMNS} FROM goals LIMIT 0"))?;
    Ok(())
}

impl Store {
    pub fn run_goal(&self, workspace: &str, actor: &str, request: RunGoal) -> Result<Value> {
        self.run_prepared_goal(workspace, actor, request, None)
    }

    pub(crate) fn run_prepared_goal(
        &self,
        workspace: &str,
        actor: &str,
        request: RunGoal,
        engineering: Option<Value>,
    ) -> Result<Value> {
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = Self::run_in_transaction(&tx, workspace, actor, request, engineering)?;
        tx.commit()?;
        Ok(result)
    }

    pub(crate) fn run_in_transaction(
        transaction: &Connection,
        workspace: &str,
        actor: &str,
        request: RunGoal,
        engineering: Option<Value>,
    ) -> Result<Value> {
        verify_key(&request.goal_key)?;
        let schedule_policy = request.scheduled_continuation.map(|policy| match policy {
            Scheduling::Auto => "auto",
            Scheduling::Off => "off",
        });
        let existing = lookup(transaction, workspace, "goal_key", &request.goal_key)?;
        let goal_id = if let Some(goal) = existing {
            verify_owner(&goal, actor)?;
            if request
                .objective
                .is_some_and(|objective| objective.trim() != goal.objective)
            {
                return Err(conflict(
                    "The objective differs from this goal's current objective",
                ));
            }
            match (&goal.engineering, &engineering) {
                (Some(previous), Some(current))
                    if previous["nativePolicyVersion"] == 1
                        && previous["policyDigest"] == current["policyDigest"]
                        && previous["scopedPath"] == current["scopedPath"] => {}
                (None, None) => (),
                _ => {
                    return Err(conflict(
                        "Resume with the same prepared Engineering policy and scope",
                    ));
                }
            }
            if goal.status != "active" {
                return start_result(&goal);
            }
            goal.goal_id
        } else {
            let objective = bounded_text(request.objective.as_deref().unwrap_or_default(), 4096)?;
            let draft = request.plan.map_or_else(Vec::new, |plan| plan.steps);
            verify_items(&draft)?;
            let criteria = request.acceptance_criteria.unwrap_or_default();
            verify_items(&criteria)?;
            let steps = draft
                .into_iter()
                .map(|step| PlanStep {
                    id: step.id,
                    title: step.title,
                    status: StepStatus::Pending,
                    summary: None,
                })
                .collect();
            let acceptance = criteria
                .iter()
                .map(|criterion| {
                    json!({
                        "id": criterion.id, "title": criterion.title, "status": "pending"
                    })
                })
                .collect::<Vec<_>>();
            let id = Uuid::new_v4().to_string();
            transaction.execute(
                "INSERT INTO goals (id, workspace_id, goal_key, owner_client_id, objective,
                    plan_json, status, revision, current_phase, next_action, acceptance_criteria_json,
                    blockers_json, active_task_ids_json, created_at, updated_at, engineering_metadata_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'active', 0, 'Starting', ?5, ?7, '[]', '[]',
                    strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), ?8)",
                params![id, workspace, request.goal_key, actor, objective, json_string(&Plan { steps })?, json_string(&acceptance)?, engineering.as_ref().map(json_string).transpose()?],
            )?;
            id
        };
        if let Some(policy) = schedule_policy {
            transaction.execute(
                "UPDATE goals SET native_schedule_policy = ?2 WHERE id = ?1 AND native_schedule_policy IS NOT ?2",
                params![goal_id, policy],
            )?;
        }
        let goal = require_goal(transaction, workspace, actor, &goal_id)?;
        start_result(&goal)
    }

    pub(crate) fn adopt_legacy_engineering(
        &self,
        workspace: &str,
        actor: &str,
        adoption: LegacyEngineeringAdoption<'_>,
    ) -> Result<Value> {
        let mut connection = self.connection()?;
        let db = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let goal = require_goal(&db, workspace, actor, adoption.goal_id)?;
        verify_revision(&goal, adoption.expected_revision, None)?;
        let legacy = goal
            .engineering
            .as_ref()
            .filter(|metadata| metadata.is_object() && metadata["nativePolicyVersion"] != 1)
            .ok_or_else(|| conflict("This Goal already uses a native Engineering policy"))?;
        if goal.status != "active" {
            return Err(conflict("Adoption requires an active Goal"));
        }
        require_no_tracked_blocking_jobs(&goal)?;
        if crate::jobs::active_in_workspace(&db, workspace)?
            || self.desktop_processes.blocks_workspace_mutation(workspace)
        {
            return Err(conflict(
                "Confirm that the previous Engineering writer has finished before adoption",
            ));
        }
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS legacy_engineering_history (
                goal_id TEXT PRIMARY KEY REFERENCES goals(id) ON DELETE RESTRICT,
                source_revision INTEGER NOT NULL, metadata_json TEXT NOT NULL, archived_at TEXT NOT NULL
             );",
        )?;
        db.execute(
            "INSERT INTO legacy_engineering_history (goal_id, source_revision, metadata_json, archived_at)
             VALUES (?1, ?2, ?3, strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            params![adoption.goal_id, adoption.expected_revision, json_string(legacy)?],
        )?;
        let changed = db.execute(
            "UPDATE goals SET engineering_metadata_json = ?3, revision = revision + 1
               WHERE id = ?1 AND revision = ?2 AND status = 'active'",
            params![
                adoption.goal_id,
                adoption.expected_revision,
                json_string(adoption.metadata)?
            ],
        )?;
        if changed != 1 {
            return Err(conflict(
                "The Goal changed before Engineering adoption could commit",
            ));
        }
        db.execute(
            "INSERT INTO goal_checkpoints (id, goal_id, revision, current_phase, summary, step_updates_json,
                next_action, blockers_json, evidence_json, active_task_ids_json, tracked_tasks_json,
                resume_context_json, created_at)
             SELECT ?1, g.id, g.revision, g.current_phase, 'Adopted the native Engineering policy',
                '[]', g.next_action, g.blockers_json, '[]', g.active_task_ids_json, g.tracked_tasks_json,
                (SELECT resume_context_json FROM goal_checkpoints WHERE goal_id = g.id ORDER BY revision DESC LIMIT 1),
                strftime('%Y-%m-%dT%H:%M:%fZ','now') FROM goals g WHERE g.id = ?2",
            params![Uuid::new_v4().to_string(), adoption.goal_id],
        )?;
        let adopted = require_goal(&db, workspace, actor, adoption.goal_id)?;
        let response = start_result(&adopted)?;
        db.commit()?;
        Ok(response)
    }

    /// Rebind changed source-derived policy without replacing the Goal or its
    /// native schedule. Old evidence stays archived; all required checks are
    /// re-established under the new policy digest.
    pub(crate) fn refresh_native_engineering(
        &self,
        workspace: &str,
        actor: &str,
        goal_id: &str,
        expected_revision: i64,
        metadata: &Value,
    ) -> Result<Value> {
        // engineering_start_task already holds the MCP workspace mutation permit.
        // Do not acquire the non-reentrant permit again while refreshing policy.
        self.mcp_processes.refresh_all();
        self.desktop_processes.refresh_all();
        let mut connection = self.connection()?;
        let db = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let goal = require_goal(&db, workspace, actor, goal_id)?;
        verify_revision(&goal, expected_revision, None)?;
        let previous = goal
            .engineering
            .as_ref()
            .filter(|entry| entry["nativePolicyVersion"] == 1)
            .ok_or_else(|| conflict("Only native Engineering Goals can refresh policy"))?;
        if goal.status != "active"
            || previous["scopedPath"] != metadata["scopedPath"]
            || previous["deliveryScope"] != metadata["deliveryScope"]
        {
            return Err(conflict(
                "Refresh requires the active Goal with unchanged scope",
            ));
        }
        if previous["policyDigest"] == metadata["policyDigest"] {
            return Err(conflict("Engineering policy is unchanged; resume normally"));
        }
        require_no_tracked_blocking_jobs(&goal)?;
        if crate::jobs::active_in_workspace(&db, workspace)?
            || self.desktop_processes.blocks_workspace_mutation(workspace)
            || self.mcp_processes.has_active_in_workspace(workspace)?
        {
            return Err(conflict(
                "Observe existing workspace jobs before refreshing Engineering policy",
            ));
        }
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS native_engineering_policy_history (
                goal_id TEXT NOT NULL REFERENCES goals(id) ON DELETE RESTRICT,
                source_revision INTEGER NOT NULL, metadata_json TEXT NOT NULL,
                archived_at TEXT NOT NULL, PRIMARY KEY(goal_id, source_revision)
             );",
        )?;
        db.execute(
            "INSERT INTO native_engineering_policy_history (goal_id, source_revision, metadata_json, archived_at)
             VALUES (?1, ?2, ?3, strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            params![goal_id, expected_revision, json_string(previous)?],
        )?;
        let changed = db.execute(
            "UPDATE goals SET engineering_metadata_json = ?3, revision = revision + 1,
                updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE id = ?1 AND revision = ?2 AND status = 'active'",
            params![goal_id, expected_revision, json_string(metadata)?],
        )?;
        if changed != 1 {
            return Err(conflict(
                "The Goal changed before Engineering policy refresh",
            ));
        }
        db.execute(
            "INSERT INTO goal_checkpoints (id, goal_id, revision, current_phase, summary, step_updates_json,
                next_action, blockers_json, evidence_json, active_task_ids_json, tracked_tasks_json,
                resume_context_json, created_at)
             SELECT ?1, g.id, g.revision, g.current_phase, 'Refreshed native Engineering policy; revalidate required gates',
                '[]', g.next_action, g.blockers_json, '[]', g.active_task_ids_json, g.tracked_tasks_json,
                (SELECT resume_context_json FROM goal_checkpoints WHERE goal_id = g.id ORDER BY revision DESC LIMIT 1),
                strftime('%Y-%m-%dT%H:%M:%fZ','now') FROM goals g WHERE g.id = ?2",
            params![Uuid::new_v4().to_string(), goal_id],
        )?;
        let updated = require_goal(&db, workspace, actor, goal_id)?;
        let response = start_result(&updated)?;
        db.commit()?;
        Ok(response)
    }

    pub(crate) fn owned_goal_workspace(&self, actor: &str, id: &str) -> Result<Option<String>> {
        Ok(self
            .connection()?
            .query_row(
                "SELECT workspace_id FROM goals WHERE id = ?1 AND owner_client_id = ?2",
                [id, actor],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn get_goal(&self, workspace: &str, actor: &str, request: GetGoal) -> Result<Value> {
        let connection = self.connection()?;
        let goal = match (request.goal_id, request.goal_key) {
            (Some(id), None) => require_goal(&connection, workspace, actor, &id)?,
            (None, Some(key)) => {
                verify_key(&key)?;
                let goal =
                    lookup(&connection, workspace, "goal_key", &key)?.ok_or_else(goal_missing)?;
                verify_owner(&goal, actor)?;
                goal
            }
            _ => return Err(invalid("Provide goalId or goalKey")),
        };
        snapshot(&goal, &connection)
    }

    pub(crate) fn watcher_goals(
        &self,
        workspace: &crate::store::Workspace,
        workspace_name: &str,
    ) -> Result<Vec<Value>> {
        use crate::watcher::date;
        let database = self.connection()?;
        let mut goals = database.prepare_cached(&format!(
            "SELECT {GOAL_COLUMNS},
                (SELECT created_at FROM goal_checkpoints c WHERE c.goal_id = goals.id
                 ORDER BY c.revision DESC LIMIT 1) AS last_checkpoint_at
             FROM goals WHERE workspace_id = ?1 AND status = 'active'
             ORDER BY updated_at DESC, id DESC LIMIT 50"
        ))?;
        let mut published = Vec::new();
        let mut rows = goals.query([&workspace.id])?;
        while let Some(row) = rows.next()? {
            let goal = read_goal(row)?;
            let mut summary = watcher_goal(&database, &goal, workspace_name)?;
            let started: Option<String> = row.get("last_checkpoint_at")?;
            if let Some(timestamp) = started.as_deref().and_then(date) {
                summary["lastCheckpointAt"] = json!(timestamp);
            }
            published.push(summary);
        }
        Ok(published)
    }

    pub(crate) fn watcher_checkpoints(
        &self,
        workspaces: &std::collections::BTreeSet<String>,
        limit: i64,
    ) -> Result<Vec<Value>> {
        use crate::watcher::{date, public_text};
        let database = self.connection()?;
        let mut checkpoints = database.prepare_cached(
            "SELECT c.id, c.current_phase, c.next_action, c.blockers_json, c.created_at, g.workspace_id
               FROM goal_checkpoints c JOIN goals g ON g.id = c.goal_id
              WHERE g.status = 'active' AND g.workspace_id IN (SELECT value FROM json_each(?1))
              ORDER BY julianday(c.created_at) DESC, c.revision DESC, c.id DESC
              LIMIT ?2",
        )?;
        let ids = json_string(workspaces)?;
        let mut rows = checkpoints.query(params![ids, limit])?;
        let mut events = Vec::new();
        while let Some(row) = rows.next()? {
            let recorded_at: String = row.get(4)?;
            let Some(timestamp) = date(&recorded_at) else {
                continue;
            };
            let id: String = row.get(0)?;
            let phase: String = row.get(1)?;
            let next: String = row.get(2)?;
            let blockers: Vec<Value> = json_column(row, 3)?;
            let workspace: String = row.get(5)?;
            let mut event = json!({
                "id": format!("checkpoint:{id}"),
                "kind": "goal.checkpoint",
                "timestamp": timestamp,
                "status": if blockers.is_empty() { "done" } else { "blocked" },
                "actor": "@lnwjud",
                "workspaceId": workspace,
                "summary": if phase.is_empty() { "Goal checkpoint".to_owned() } else { public_text(&phase, 256) },
            });
            if !next.is_empty() {
                event["detail"] = json!(public_text(&next, 500));
            }
            events.push(event);
        }
        Ok(events)
    }

    pub(crate) fn get_scheduled_continuation(
        &self,
        workspace: &str,
        actor: &str,
        request: GetScheduledContinuation,
    ) -> Result<Value> {
        let database = self.connection()?;
        scheduled::snapshot(&database, workspace, actor, request)
    }

    pub fn list_goals(&self, workspace: &str, actor: &str, request: ListGoals) -> Result<Value> {
        let limit = request.limit.unwrap_or(10);
        if !(1..=50).contains(&limit) {
            return Err(invalid("Choose between one and fifty Goals"));
        }
        let connection = self.connection()?;
        let mut statement = connection.prepare_cached(
            "SELECT id, goal_key, objective, status, revision, current_phase, next_action, updated_at
             FROM goals WHERE workspace_id = ?1 AND owner_client_id = ?2
                 AND (?3 IS NULL OR status = ?3)
             ORDER BY updated_at DESC, id LIMIT ?4",
        )?;
        let rows = statement.query_map(
            params![
                workspace,
                actor,
                request.status.as_ref().map(GoalStatus::name),
                limit as i64
            ],
            |row| {
                Ok(json!({
                    "goalId": row.get::<_, String>(0)?, "goalKey": row.get::<_, String>(1)?,
                    "objective": row.get::<_, String>(2)?, "status": row.get::<_, String>(3)?,
                    "revision": row.get::<_, i64>(4)?, "currentPhase": row.get::<_, String>(5)?,
                    "nextAction": row.get::<_, String>(6)?, "updatedAt": row.get::<_, String>(7)?,
                    "workspaceId": workspace,
                }))
            },
        )?;
        Ok(json!({ "goals": rows.collect::<rusqlite::Result<Vec<_>>>()? }))
    }

    pub(crate) fn engineering_observation_context(
        &self,
        workspace: &str,
        actor: &str,
        request: &InspectDiff,
    ) -> Result<ObservationContext> {
        let connection = self.connection()?;
        let goal = validate_observation_owner(&connection, workspace, actor, request)?;
        let metadata = goal
            .engineering
            .as_ref()
            .ok_or_else(|| invalid("The Goal has no native Engineering metadata"))?;
        Ok(ObservationContext {
            objective: goal.objective,
            scoped_path: metadata["scopedPath"]
                .as_str()
                .map(std::path::PathBuf::from),
            policy_digest: metadata["policyDigest"]
                .as_str()
                .ok_or(RuntimeError::Unavailable)?
                .to_owned(),
        })
    }

    pub(crate) fn record_engineering_diff(
        &self,
        workspace: &str,
        actor: &str,
        request: InspectDiff,
        policy_digest: &str,
        source: SourceState,
    ) -> Result<Value> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let goal = validate_observation_owner(&transaction, workspace, actor, &request)?;
        let mut metadata = goal
            .engineering
            .ok_or_else(|| invalid("The Goal has no native Engineering metadata"))?;
        if metadata["policyDigest"] != policy_digest {
            return Err(conflict(
                "The Engineering policy changed during the observation",
            ));
        }
        let gates = metadata["gates"]
            .as_array_mut()
            .ok_or(RuntimeError::Unavailable)?;
        let gate = gates
            .iter_mut()
            .find(|gate| gate["id"] == "diff" && gate["applicability"] == "required")
            .ok_or_else(|| invalid("This task does not have an applicable diff gate"))?;
        let observed_at: String =
            transaction.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |row| {
                row.get(0)
            })?;
        let evidence = json!({
            "source": "host_observed", "workspaceId": workspace, "observedAt": observed_at,
            "sourceDigest": source.digest, "commit": source.commit, "observationId": Uuid::new_v4().to_string(),
        });
        gate["status"] = json!("passed");
        gate["evidence"] = evidence.clone();
        gate["basedOnUserIntentRevision"] = json!(goal.user_intent_revision);
        transaction.execute(
            "UPDATE goals SET engineering_metadata_json = ?3, revision = revision + 1,
                updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?1 AND revision = ?2",
            params![goal.goal_id, goal.revision, json_string(&metadata)?],
        )?;
        transaction.execute(
            "INSERT INTO goal_checkpoints (id, goal_id, revision, current_phase, summary,
                 step_updates_json, next_action, blockers_json, evidence_json, active_task_ids_json,
                 tracked_tasks_json, resume_context_json, created_at)
             SELECT ?1, g.id, g.revision, g.current_phase, ?2, '[]', g.next_action, g.blockers_json,
                 ?3, g.active_task_ids_json, g.tracked_tasks_json,
                 (SELECT resume_context_json FROM goal_checkpoints WHERE goal_id = g.id ORDER BY revision DESC LIMIT 1),
                 strftime('%Y-%m-%dT%H:%M:%fZ', 'now') FROM goals g WHERE g.id = ?4",
            params![Uuid::new_v4().to_string(), "Recorded the host-observed Git source state",
                json_string(&json!([{ "kind": "hash", "value": evidence["sourceDigest"] }]))?, goal.goal_id],
        )?;
        transaction.commit()?;
        Ok(
            json!({ "goalId": goal.goal_id, "gateId": "diff", "revision": goal.revision + 1, "evidence": evidence }),
        )
    }

    pub(crate) fn record_engineering_gate(
        &self,
        workspace: &str,
        actor: &str,
        request: InspectDiff,
        receipt: GateReceipt<'_>,
    ) -> Result<Value> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let goal = validate_observation_owner(&transaction, workspace, actor, &request)?;
        if goal.user_intent_revision != receipt.intent_revision {
            return Err(conflict("The user's instructions changed after the check"));
        }
        let mut metadata = goal
            .engineering
            .ok_or_else(|| invalid("The Goal has no native Engineering metadata"))?;
        if metadata["policyDigest"] != receipt.policy_digest {
            return Err(conflict("The Engineering policy changed after the check"));
        }
        let gate = metadata["gates"]
            .as_array_mut()
            .and_then(|gates| {
                gates.iter_mut().find(|gate| {
                    gate["id"] == receipt.gate_id && gate["applicability"] == "required"
                })
            })
            .ok_or_else(|| invalid("This evidence does not match an applicable gate"))?;
        let (source, observation, summary, checkpoint_evidence) = match receipt.source {
            #[cfg(windows)]
            GateSource::Process => (
                "host_observed",
                receipt.result["jobId"].clone(),
                "Recorded a verified Engineering check",
                json!([
                    { "kind": "task", "value": receipt.result["jobId"] },
                    { "kind": "hash", "value": receipt.result["outputDigest"] }
                ]),
            ),
            GateSource::Review => (
                "local_review",
                receipt.result["reviewId"].clone(),
                "Recorded a locally authorized Engineering review",
                json!([
                    { "kind": "note", "value": receipt.result["note"] },
                    { "kind": "hash", "value": receipt.result["sourceDigest"] }
                ]),
            ),
        };
        if gate["status"] == "passed"
            && gate["evidence"]["observationId"] == observation
            && gate["evidence"]["sourceDigest"] == receipt.result["sourceDigest"]
        {
            return Ok(json!({
                "goalId": goal.goal_id, "revision": goal.revision,
                "gateId": receipt.gate_id, "evidence": gate["evidence"],
            }));
        }
        let mut evidence = receipt.result;
        evidence["source"] = json!(source);
        evidence["observationId"] = observation;
        evidence["workspaceId"] = json!(workspace);
        evidence["observedAt"] = json!(transaction.query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
            [],
            |row| row.get::<_, String>(0)
        )?);
        gate["status"] = json!("passed");
        gate["evidence"] = evidence.clone();
        gate["basedOnUserIntentRevision"] = json!(goal.user_intent_revision);
        transaction.execute(
            "UPDATE goals SET engineering_metadata_json = ?3, revision = revision + 1,
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?1 AND revision = ?2",
            params![goal.goal_id, goal.revision, json_string(&metadata)?],
        )?;
        transaction.execute(
            "INSERT INTO goal_checkpoints (id, goal_id, revision, current_phase, summary,
                 step_updates_json, next_action, blockers_json, evidence_json, active_task_ids_json,
                 tracked_tasks_json, resume_context_json, created_at)
             SELECT ?1, g.id, g.revision, g.current_phase, ?2, '[]', g.next_action, g.blockers_json,
                 ?3, g.active_task_ids_json, g.tracked_tasks_json,
                 (SELECT resume_context_json FROM goal_checkpoints WHERE goal_id = g.id ORDER BY revision DESC LIMIT 1),
                 strftime('%Y-%m-%dT%H:%M:%fZ', 'now') FROM goals g WHERE g.id = ?4",
            params![Uuid::new_v4().to_string(), summary, json_string(&checkpoint_evidence)?, goal.goal_id],
        )?;
        transaction.commit()?;
        Ok(json!({
            "goalId": goal.goal_id, "revision": goal.revision + 1,
            "gateId": receipt.gate_id, "evidence": evidence,
        }))
    }

    pub fn checkpoint_goal(
        &self,
        workspace: &str,
        actor: &str,
        request: CheckpointGoal,
    ) -> Result<Value> {
        let files = if request
            .evidence
            .iter()
            .any(|e| matches!(e.kind, EvidenceKind::Path))
        {
            let registered = self
                .list_workspaces()?
                .into_iter()
                .find(|w| w.id == workspace)
                .ok_or_else(|| RuntimeError::NotFound("Workspace was not found".to_owned()))?;
            Some(crate::files::WorkspaceFiles::open(registered)?)
        } else {
            None
        };
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let goal = require_goal(&transaction, workspace, actor, &request.goal_id)?;
        verify_revision(
            &goal,
            request.expected_revision,
            request.expected_user_intent_revision,
        )?;
        let (request, staged) =
            self.attach_checkpoint_evidence(workspace, files.as_ref(), request)?;
        let result = Self::checkpoint_in_transaction(&transaction, workspace, actor, request)?;
        transaction.commit()?;
        for checkpoint in staged {
            checkpoint.retain();
        }
        Ok(result)
    }

    fn attach_checkpoint_evidence(
        &self,
        workspace: &str,
        files: Option<&crate::files::WorkspaceFiles>,
        mut request: CheckpointGoal,
    ) -> Result<(
        CheckpointGoal,
        Vec<crate::file_checkpoints::PendingCheckpoint>,
    )> {
        use std::io::Read;
        const LIMIT: u64 = 2 * 1024 * 1024;
        let mut staged = Vec::new();
        let Some(files) = files else {
            return Ok((request, staged));
        };
        for evidence in &mut request.evidence {
            if !matches!(evidence.kind, EvidenceKind::Path) {
                continue;
            }
            let candidate = std::path::Path::new(&evidence.value);
            let Ok(relative) = files.scoped_path(candidate) else {
                continue;
            };
            let Ok(file) = files.open_guarded_read(relative) else {
                continue;
            };
            let mut bytes = Vec::new();
            if file.take(LIMIT + 1).read_to_end(&mut bytes).is_err()
                || bytes.len() as u64 > LIMIT
                || bytes.contains(&0)
                || std::str::from_utf8(&bytes).is_err()
            {
                continue;
            }
            let digest = hex::encode(Sha256::digest(&bytes));
            let checkpoint = crate::file_checkpoints::stage(
                self, workspace, relative, &bytes, &digest, &digest,
            )?;
            evidence.kind = EvidenceKind::Note;
            evidence.value = format!("file-checkpoint:{}", checkpoint.id());
            staged.push(checkpoint);
        }
        Ok((request, staged))
    }

    pub(crate) fn checkpoint_in_transaction(
        transaction: &Connection,
        workspace: &str,
        actor: &str,
        request: CheckpointGoal,
    ) -> Result<Value> {
        let phase = bounded_text(&request.current_phase, 256)?;
        let summary = bounded_text(&request.summary, 8192)?;
        let next_action = bounded_text(&request.next_action, 4096)?;
        let evidence = json_string(&request.evidence)?;
        let blockers = json_string(&request.blockers)?;
        let update_json = json_string(&request.step_updates)?;
        let resume_context = request
            .resume_context
            .as_ref()
            .map(json_string)
            .transpose()?;

        let mut goal = require_goal(transaction, workspace, actor, &request.goal_id)?;
        require_native_engineering_policy(&goal)?;
        verify_revision(
            &goal,
            request.expected_revision,
            request.expected_user_intent_revision,
        )?;

        let tasks = normalize_tracking(request.active_task_ids, request.tracked_tasks)?;
        let (active, tracked) = if let Some(tasks) = tasks {
            let blocking = tasks
                .iter()
                .filter(|task| matches!(task.role, TaskRole::BlockingJob))
                .map(|task| task.task_id.as_str())
                .collect::<Vec<_>>();
            (json_string(&blocking)?, Some(json_string(&tasks)?))
        } else {
            (
                json_string(&goal.active_task_ids)?,
                goal.tracked_tasks.as_ref().map(json_string).transpose()?,
            )
        };
        let mut touched = HashSet::new();
        for update in &request.step_updates {
            if !touched.insert(update.step_id.as_str()) {
                return Err(invalid(
                    "A plan step can only be updated once per checkpoint",
                ));
            }
            let step = goal
                .plan
                .steps
                .iter_mut()
                .find(|step| step.id == update.step_id)
                .ok_or_else(|| invalid("Checkpoint refers to an unknown plan step"))?;
            step.status = update.status;
            step.summary = update.summary.clone();
        }
        let changed = transaction.execute(
            "UPDATE goals SET revision = revision + 1, plan_json = ?4, current_phase = ?5, next_action = ?6,
                blockers_json = ?7, active_task_ids_json = ?8, tracked_tasks_json = ?9,
                updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ?1 AND revision = ?2 AND owner_client_id = ?3 AND status = 'active'",
            params![goal.goal_id, request.expected_revision, actor,
                json_string(&goal.plan)?, phase, next_action, blockers, active, tracked],
        )?;
        if changed != 1 {
            return Err(conflict("The goal changed or is no longer active"));
        }
        transaction.execute(
            "INSERT INTO goal_checkpoints (id, goal_id, revision, current_phase, summary, step_updates_json,
                    next_action, blockers_json, evidence_json, active_task_ids_json, tracked_tasks_json,
                    resume_context_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
            params![Uuid::new_v4().to_string(), goal.goal_id, request.expected_revision + 1,
                phase, summary, update_json, next_action, blockers, evidence, active, tracked, resume_context],
        )?;
        let updated = require_goal(transaction, workspace, actor, &goal.goal_id)?;
        snapshot(&updated, transaction)
    }

    pub fn update_goal_acceptance(
        &self,
        workspace: &str,
        actor: &str,
        request: UpdateAcceptance,
    ) -> Result<Value> {
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = Self::acceptance_in_transaction(&tx, workspace, actor, request)?;
        tx.commit()?;
        Ok(result)
    }

    pub(crate) fn acceptance_in_transaction(
        transaction: &Connection,
        workspace: &str,
        actor: &str,
        request: UpdateAcceptance,
    ) -> Result<Value> {
        if request.updates.len() > 50 {
            return Err(invalid("Update at most 50 acceptance criteria per request"));
        }
        let summary = bounded_text(
            request
                .summary
                .as_deref()
                .unwrap_or("Acceptance criteria updated"),
            2048,
        )?;
        let mut goal = require_goal(transaction, workspace, actor, &request.goal_id)?;
        require_native_engineering_policy(&goal)?;
        verify_revision(
            &goal,
            request.expected_revision,
            request.expected_user_intent_revision,
        )?;
        let mut seen = HashSet::new();
        let mut checkpoint_evidence = Vec::new();
        for update in &request.updates {
            if !seen.insert(update.criterion_id.as_str()) {
                return Err(invalid(
                    "An acceptance criterion can only be updated once per request",
                ));
            }
            let criterion = goal
                .acceptance_criteria
                .iter_mut()
                .find(|criterion| criterion["id"] == update.criterion_id)
                .ok_or_else(|| invalid("Unknown acceptance criterion"))?;
            criterion["status"] = json!(update.status);
            if let Some(evidence) = &update.evidence {
                if evidence.len() > 20 {
                    return Err(invalid("Select at most 20 items of evidence per criterion"));
                }
                criterion["evidence"] = json!(evidence);
                checkpoint_evidence.extend(evidence);
            }
        }
        let changed = transaction.execute(
            "UPDATE goals SET acceptance_criteria_json = ?4, revision = revision + 1,
                updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ?1 AND revision = ?2 AND owner_client_id = ?3 AND status = 'active'",
            params![
                goal.goal_id,
                request.expected_revision,
                actor,
                json_string(&goal.acceptance_criteria)?
            ],
        )?;
        if changed != 1 {
            return Err(conflict("The goal changed or is no longer active"));
        }
        transaction.execute(
            "INSERT INTO goal_checkpoints (id, goal_id, revision, current_phase, summary, step_updates_json,
                    next_action, blockers_json, evidence_json, active_task_ids_json, created_at)
             SELECT ?1, id, revision, current_phase, ?2, '[]', next_action, blockers_json, ?3,
                    active_task_ids_json, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             FROM goals WHERE id = ?4",
            params![Uuid::new_v4().to_string(), summary, json_string(&checkpoint_evidence)?, goal.goal_id],
        )?;
        let updated = require_goal(transaction, workspace, actor, &goal.goal_id)?;
        snapshot(&updated, transaction)
    }

    pub(crate) fn revise_goal_intent(
        &self,
        workspace: &str,
        actor: &str,
        request: ReviseIntent,
    ) -> Result<Value> {
        let steering = bounded_text(&request.steering, 8192)?;
        let next_action = request
            .next_action
            .as_deref()
            .map(|value| bounded_text(value, 4096))
            .transpose()?;
        if request.stale_engineering_gate_ids.len() > 32 {
            return Err(invalid("Select up to 32 Engineering gates"));
        }
        let access = InspectDiff {
            goal_id: request.goal_id,
            expected_revision: request.expected_revision,
            expected_user_intent_revision: Some(request.expected_user_intent_revision),
        };
        let mut database = self.connection()?;
        let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let goal = validate_observation_owner(&transaction, workspace, actor, &access)?;
        let intent = goal
            .user_intent_revision
            .checked_add(1)
            .ok_or_else(|| conflict("The Goal intent revision cannot advance"))?;
        let mut metadata = goal.engineering;
        let affected = &request.stale_engineering_gate_ids;
        if let Some(gates) = metadata
            .as_mut()
            .and_then(|entry| entry["gates"].as_array_mut())
        {
            for id in affected {
                if !gates.iter().any(|gate| gate["id"] == id.as_str()) {
                    return Err(invalid("An affected Engineering gate was not found"));
                }
            }
            for gate in gates {
                let stale = gate["id"]
                    .as_str()
                    .is_some_and(|id| affected.iter().any(|candidate| candidate == id));
                if stale && gate["applicability"] != "not_applicable" {
                    gate["status"] = json!("stale");
                } else {
                    gate["basedOnUserIntentRevision"] = json!(intent);
                }
            }
        } else if !affected.is_empty() {
            return Err(invalid("This Goal has no Engineering gates"));
        }
        let metadata = metadata.as_ref().map(json_string).transpose()?;
        transaction.execute(
            "UPDATE goals SET user_intent_revision = ?3, revision = revision + 1,
                 next_action = coalesce(?4, next_action), engineering_metadata_json = ?5,
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ?1 AND revision = ?2",
            params![goal.goal_id, goal.revision, intent, next_action, metadata],
        )?;
        transaction.execute(
            "INSERT INTO goal_checkpoints (id, goal_id, revision, current_phase, summary,
                step_updates_json, next_action, blockers_json, evidence_json, active_task_ids_json,
                tracked_tasks_json, resume_context_json, created_at)
             SELECT ?1, g.id, g.revision, g.current_phase, ?2, '[]', g.next_action, g.blockers_json,
                 ?3, g.active_task_ids_json, g.tracked_tasks_json,
                 (SELECT resume_context_json FROM goal_checkpoints WHERE goal_id = g.id ORDER BY revision DESC LIMIT 1),
                 strftime('%Y-%m-%dT%H:%M:%fZ', 'now') FROM goals g WHERE g.id = ?4",
            params![Uuid::new_v4().to_string(), "Recorded updated user instructions",
                json_string(&json!([{ "kind": "note", "value": steering }]))?, goal.goal_id],
        )?;
        let updated = require_goal(&transaction, workspace, actor, &goal.goal_id)?;
        let result = snapshot(&updated, &transaction)?;
        transaction.commit()?;
        Ok(result)
    }

    pub fn finish_goal(&self, workspace: &str, actor: &str, request: FinishGoal) -> Result<Value> {
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = Self::finish_in_transaction(&tx, workspace, actor, request)?;
        tx.commit()?;
        Ok(result)
    }

    pub(crate) fn finish_in_transaction(
        transaction: &Connection,
        workspace: &str,
        actor: &str,
        request: FinishGoal,
    ) -> Result<Value> {
        let summary = bounded_text(&request.summary, 8192)?;
        let evidence = json_string(&request.evidence)?;
        let goal = require_goal(transaction, workspace, actor, &request.goal_id)?;
        require_no_tracked_blocking_jobs(&goal)?;
        require_native_engineering_policy(&goal)?;
        verify_revision(
            &goal,
            request.expected_revision,
            request.expected_user_intent_revision,
        )?;
        if matches!(request.status, FinishStatus::Completed) {
            scheduled::require_cleanup_before_completion(transaction, &goal.goal_id)?;
        }
        if !crate::jobs::active_for_goal(transaction, &goal.goal_id)?.is_empty() {
            return Err(conflict(
                "Observe or cancel the live Engineering checks before finishing this goal",
            ));
        }
        if matches!(request.status, FinishStatus::Completed)
            && (!goal.blockers.is_empty()
                || goal
                    .plan
                    .steps
                    .iter()
                    .any(|step| step.status != StepStatus::Completed))
        {
            return Err(conflict(
                "Complete the Goal plan and resolve its blockers before finishing",
            ));
        }
        if matches!(request.status, FinishStatus::Completed)
            && goal
                .acceptance_criteria
                .iter()
                .any(|criterion| criterion["status"] != "completed")
        {
            return Err(conflict(
                "The goal still has unfinished acceptance criteria",
            ));
        }
        if matches!(request.status, FinishStatus::Completed)
            && let Some(metadata) = goal.engineering.as_ref()
            && crate::engineering::task_readiness(&goal_fields(&goal)?, metadata)["ready"] != true
        {
            return Err(conflict(
                "Complete the required Engineering gates, steps and acceptance criteria before finishing",
            ));
        }

        let changed = transaction.execute(
            "UPDATE goals SET status = ?4, revision = revision + 1, terminal_summary = ?5,
                terminal_evidence_json = ?6, terminal_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
                updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ?1 AND revision = ?2 AND owner_client_id = ?3 AND status = 'active'",
            params![
                goal.goal_id,
                request.expected_revision,
                actor,
                request.status.value(),
                summary,
                evidence
            ],
        )?;
        if changed != 1 {
            return Err(conflict("The goal changed or is no longer active"));
        }
        transaction.execute(
            "INSERT INTO goal_checkpoints (id, goal_id, revision, current_phase, summary, step_updates_json,
                    next_action, blockers_json, evidence_json, active_task_ids_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, '[]', ?6, '[]', ?7, '[]', strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
            params![Uuid::new_v4().to_string(), goal.goal_id, request.expected_revision + 1,
                goal.current_phase, summary, goal.next_action, evidence],
        )?;
        let finished = require_goal(transaction, workspace, actor, &goal.goal_id)?;
        snapshot(&finished, transaction)
    }
}

pub(crate) struct GateReceipt<'a> {
    pub gate_id: &'a str,
    pub policy_digest: &'a str,
    pub intent_revision: i64,
    pub result: Value,
    pub source: GateSource,
}

pub(crate) enum GateSource {
    #[cfg(windows)]
    Process,
    Review,
}

#[cfg(windows)]
pub(crate) fn check_job_admission(
    db: &Connection,
    workspace: &str,
    actor: &str,
    access: &InspectDiff,
    gate_id: &str,
    policy_digest: &str,
) -> Result<i64> {
    let goal = validate_observation_owner(db, workspace, actor, access)?;
    let metadata = goal
        .engineering
        .ok_or_else(|| invalid("The Goal has no native Engineering metadata"))?;
    if metadata["policyDigest"] != policy_digest {
        return Err(conflict("The Engineering policy changed before the check"));
    }
    let applicable = metadata["gates"].as_array().is_some_and(|gates| {
        gates
            .iter()
            .any(|gate| gate["id"] == gate_id && gate["applicability"] == "required")
    });
    if !applicable {
        return Err(invalid("This job does not match an applicable gate"));
    }
    Ok(goal.user_intent_revision)
}

fn require_goal(db: &Connection, workspace: &str, actor: &str, id: &str) -> Result<Goal> {
    let goal = lookup(db, workspace, "id", id)?.ok_or_else(goal_missing)?;
    verify_owner(&goal, actor)?;
    Ok(goal)
}

fn validate_observation_owner(
    db: &Connection,
    workspace: &str,
    actor: &str,
    request: &InspectDiff,
) -> Result<Goal> {
    let goal = require_goal(db, workspace, actor, &request.goal_id)?;
    if goal.status != "active" {
        return Err(conflict("The goal is no longer active"));
    }
    require_native_engineering_policy(&goal)?;
    verify_revision(
        &goal,
        request.expected_revision,
        request.expected_user_intent_revision,
    )?;
    Ok(goal)
}

fn lookup(
    db: &Connection,
    workspace: &str,
    column: &'static str,
    value: &str,
) -> Result<Option<Goal>> {
    let query =
        format!("SELECT {GOAL_COLUMNS} FROM goals WHERE workspace_id = ?1 AND {column} = ?2");
    Ok(db
        .prepare_cached(&query)?
        .query_row([workspace, value], read_goal)
        .optional()?)
}

fn read_goal(row: &Row<'_>) -> rusqlite::Result<Goal> {
    Ok(Goal {
        goal_id: row.get(0)?,
        workspace_id: row.get(1)?,
        goal_key: row.get(2)?,
        owner_client_id: row.get(3)?,
        objective: row.get(4)?,
        plan: json_column(row, 5)?,
        status: row.get(6)?,
        revision: row.get(7)?,
        current_phase: row.get(8)?,
        next_action: row.get(9)?,
        blockers: json_column(row, 10)?,
        active_task_ids: json_column(row, 11)?,
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
        acceptance_criteria: json_column(row, 14)?,
        user_intent_revision: row.get(15)?,
        iteration_policy: json_column(row, 16)?,
        tracked_tasks: optional_json_column(row, 17)?,
        engineering: optional_json_column(row, 18)?,
        current_context_capsule_id: row.get(19)?,
        workflow: optional_json_column(row, 20)?,
    })
}

fn snapshot(goal: &Goal, db: &Connection) -> Result<Value> {
    let mut result = goal_fields(goal)?;
    let native_jobs = crate::jobs::active_for_goal(db, &goal.goal_id)?;
    if !native_jobs.is_empty() {
        let mut tracked = goal.tracked_tasks.clone().unwrap_or_default();
        tracked.extend(native_jobs.iter().map(|id| {
            json!({
                "taskId": id, "role": "blocking_job", "provider": "native_engineering_job",
                "cancelWithGoal": true,
            })
        }));
        result["trackedTasks"] = json!(tracked);
    }
    let checkpoint = db
        .query_row(
            "SELECT revision, current_phase, summary, next_action, blockers_json, evidence_json,
                resume_context_json, created_at, active_task_ids_json, tracked_tasks_json
         FROM goal_checkpoints WHERE goal_id = ?1 ORDER BY revision DESC LIMIT 1",
            [&goal.goal_id],
            |row| {
                Ok(json!({
                    "revision": row.get::<_, i64>(0)?,
                    "currentPhase": row.get::<_, String>(1)?,
                    "summary": row.get::<_, String>(2)?,
                    "nextAction": row.get::<_, String>(3)?,
                    "blockers": json_column::<Value>(row, 4)?,
                    "evidence": json_column::<Value>(row, 5)?,
                    "resumeContext": optional_json_column::<Value>(row, 6)?,
                    "createdAt": row.get::<_, String>(7)?,
                    "activeTaskIds": json_column::<Value>(row, 8)?,
                    "trackedTasks": optional_json_column::<Value>(row, 9)?,
                }))
            },
        )
        .optional()?;
    if let Some(checkpoint) = checkpoint {
        result["lastCheckpoint"] = checkpoint;
    }
    if goal.status != "active" {
        let (summary, evidence, at) = db.query_row(
            "SELECT terminal_summary, terminal_evidence_json, terminal_at FROM goals WHERE id = ?1",
            [&goal.goal_id],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    optional_json_column::<Value>(row, 1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )?;
        result["terminalSummary"] = json!(summary);
        result["terminalEvidence"] = json!(evidence);
        result["terminalAt"] = json!(at);
    }
    Ok(result)
}

fn start_result(goal: &Goal) -> Result<Value> {
    let mut result = goal_fields(goal)?;
    result["acquired"] = json!(goal.status == "active");
    Ok(result)
}

fn goal_fields(goal: &Goal) -> Result<Value> {
    let mut value = serde_json::to_value(goal).map_err(|_| RuntimeError::Unavailable)?;
    value["completedSteps"] = json!(
        goal.plan
            .steps
            .iter()
            .filter(|step| step.status == StepStatus::Completed)
            .collect::<Vec<_>>()
    );
    value["pendingSteps"] = json!(
        goal.plan
            .steps
            .iter()
            .filter(|step| step.status != StepStatus::Completed)
            .collect::<Vec<_>>()
    );
    Ok(value)
}

fn watcher_goal(db: &Connection, goal: &Goal, workspace_name: &str) -> Result<Value> {
    use crate::watcher::{date, public_text};
    let mut blocking_jobs: HashSet<String> = goal.active_task_ids.iter().cloned().collect();
    if let Some(tasks) = &goal.tracked_tasks {
        for task in tasks
            .iter()
            .filter(|task| task["role"] != "supporting_service")
        {
            if let Some(id) = task["taskId"].as_str() {
                blocking_jobs.insert(id.to_owned());
            }
        }
    }
    blocking_jobs.extend(crate::jobs::active_for_goal(db, &goal.goal_id)?);
    let mut blockers: Vec<_> = goal
        .blockers
        .iter()
        .take(32)
        .map(|text| public_text(text, 300))
        .collect();
    let engineering_ready = match &goal.engineering {
        Some(metadata) if metadata["nativePolicyVersion"] == 1 => {
            let readiness = crate::engineering::task_readiness(&goal_fields(goal)?, metadata);
            if let Some(unresolved) = readiness["unresolvedGateIds"].as_array() {
                blockers.extend(unresolved.iter().take(16).filter_map(|id| {
                    id.as_str().map(|id| {
                        format!(
                            "Engineering gate requires evidence: {}",
                            public_text(id, 128)
                        )
                    })
                }));
            }
            readiness["ready"] == true
        }
        Some(_) => {
            blockers.push(
                "Engineering evidence from the legacy profile needs reconciliation".to_owned(),
            );
            false
        }
        None => true,
    };
    let completion_ready = !goal.plan.steps.is_empty()
        && goal
            .plan
            .steps
            .iter()
            .all(|step| step.status == StepStatus::Completed)
        && goal
            .acceptance_criteria
            .iter()
            .all(|criterion| criterion["status"] == "completed")
        && engineering_ready
        && blockers.is_empty()
        && blocking_jobs.is_empty();
    let status = if !blockers.is_empty() {
        "blocked"
    } else if completion_ready {
        "idle"
    } else {
        "waiting"
    };
    let milestones: Vec<_> = goal
        .plan
        .steps
        .iter()
        .take(128)
        .map(|step| {
            json!({
                "id": step.id,
                "title": public_text(&step.title, 300),
                "status": step.status,
            })
        })
        .collect();
    let acceptance: Vec<_> = goal
        .acceptance_criteria
        .iter()
        .take(128)
        .filter_map(|criterion| {
            let status = criterion["status"].as_str()?;
            matches!(status, "pending" | "completed" | "blocked").then_some(())?;
            Some(json!({
                "id": criterion["id"].as_str()?,
                "title": public_text(criterion["title"].as_str()?, 300),
                "status": status,
            }))
        })
        .collect();
    let mut result = json!({
        "id": goal.goal_id,
        "key": public_text(&goal.goal_key, 128),
        "objective": public_text(&goal.objective, 1000),
        "currentTask": public_text(&goal.next_action, 500),
        "currentPhase": public_text(&goal.current_phase, 256),
        "status": status,
        "blockers": blockers,
        "milestones": milestones,
        "acceptanceCriteria": acceptance,
        "workspaceId": goal.workspace_id,
        "workspaceName": workspace_name,
        "lifecycle": "active",
        "completionReady": completion_ready,
        "activeTaskCount": blocking_jobs.len(),
    });
    if let Some(created_at) = date(&goal.created_at) {
        result["createdAt"] = json!(created_at);
    }
    if let Some(updated_at) = date(&goal.updated_at) {
        result["updatedAt"] = json!(updated_at);
    }
    Ok(result)
}

fn normalize_tracking(
    ids: Option<Vec<String>>,
    tasks: Option<Vec<TrackedTask>>,
) -> Result<Option<Vec<TrackedTask>>> {
    if ids.is_none() && tasks.is_none() {
        return Ok(None);
    }
    if ids.as_ref().is_some_and(|ids| !ids.is_empty()) && tasks.is_some() {
        return Err(invalid("Use trackedTasks or activeTaskIds in a checkpoint"));
    }
    let tasks = tasks.unwrap_or_else(|| {
        ids.unwrap_or_default()
            .into_iter()
            .map(|task_id| TrackedTask {
                task_id,
                provider: TaskProvider::LegacyAuto,
                role: TaskRole::BlockingJob,
                cancel_with_goal: true,
            })
            .collect()
    });
    let mut seen = HashSet::new();
    if tasks.len() > 50 {
        return Err(invalid("Track at most 50 tasks for a Goal"));
    }
    for task in &tasks {
        let id = bounded_text(&task.task_id, 256)?;
        if id != task.task_id || !seen.insert((&task.provider, id)) {
            return Err(invalid("Use unique, exact provider and task identifiers"));
        }
    }
    Ok(Some(tasks))
}

fn require_native_engineering_policy(goal: &Goal) -> Result<()> {
    if goal
        .engineering
        .as_ref()
        .is_some_and(|metadata| metadata["nativePolicyVersion"] != 1)
    {
        return Err(conflict(
            "Adopt the imported Engineering policy before changing this Goal",
        ));
    }
    Ok(())
}

fn require_no_tracked_blocking_jobs(goal: &Goal) -> Result<()> {
    let tracked_job = goal.tracked_tasks.as_ref().is_some_and(|tasks| {
        tasks
            .iter()
            .any(|task| task["role"] != "supporting_service")
    });
    if tracked_job || !goal.active_task_ids.is_empty() {
        return Err(conflict(
            "Reconcile the previous blocking jobs before changing this Goal",
        ));
    }
    Ok(())
}

fn has_scheduled_continuations(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'goal_scheduled_continuations')",
        [],
        |row| row.get(0),
    )?)
}

fn read_scheduled_continuation(row: &Row<'_>) -> Result<Value> {
    let mut result = serde_json::Map::new();
    for (field, column) in [
        ("continuationId", "id"),
        ("goalId", "goal_id"),
        ("status", "status"),
        ("occurrence", "occurrence"),
        ("destination", "destination"),
        ("executionPreference", "execution_preference"),
        ("dueAt", "due_at"),
        ("createdAt", "created_at"),
        ("updatedAt", "updated_at"),
    ] {
        result.insert(field.to_owned(), row.get::<_, String>(column)?.into());
    }
    for (field, column) in [
        ("generation", "generation"),
        ("sourceGoalRevision", "source_goal_revision"),
        ("version", "version"),
    ] {
        result.insert(field.to_owned(), row.get::<_, i64>(column)?.into());
    }
    // Some early 5.x databases predate recurring runs and collision recovery.
    let count = schedule_column::<i64>(row, "reschedule_count")?.unwrap_or_default();
    result.insert("rescheduleCount".to_owned(), count.into());
    for (field, column) in [
        ("confirmedRunsOn", "confirmed_runs_on"),
        ("pendingDueAt", "pending_due_at"),
        ("nativeTaskId", "native_task_id"),
        ("rescheduleReason", "reschedule_reason"),
        ("lastCollisionAt", "last_collision_at"),
        ("lastRescheduledAt", "last_rescheduled_at"),
    ] {
        if let Some(value) = schedule_column::<String>(row, column)? {
            result.insert(field.to_owned(), value.into());
        }
    }
    if let Some(value) = schedule_column::<i64>(row, "interval_minutes")? {
        result.insert("intervalMinutes".to_owned(), value.into());
    }
    Ok(Value::Object(result))
}

fn schedule_column<T: rusqlite::types::FromSql>(row: &Row<'_>, name: &str) -> Result<Option<T>> {
    match row.as_ref().column_index(name) {
        Ok(index) => Ok(row.get(index)?),
        Err(rusqlite::Error::InvalidColumnName(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn verify_owner(goal: &Goal, actor: &str) -> Result<()> {
    if goal.owner_client_id != actor {
        return Err(RuntimeError::Denied(
            "The goal belongs to another client".to_owned(),
        ));
    }
    Ok(())
}

fn verify_revision(goal: &Goal, revision: i64, intent: Option<i64>) -> Result<()> {
    if revision != goal.revision || intent.is_some_and(|intent| intent != goal.user_intent_revision)
    {
        return Err(conflict(
            "The goal revision changed. Read the latest goal before retrying",
        ));
    }
    Ok(())
}

fn verify_items(items: &[NewCriterion]) -> Result<()> {
    if items.len() > 128 {
        return Err(invalid(
            "A goal may have at most 128 steps or acceptance criteria",
        ));
    }
    let mut seen = HashSet::new();
    for item in items {
        verify_key(&item.id)?;
        bounded_text(&item.title, 512)?;
        if !seen.insert(&item.id) {
            return Err(invalid("Goal step and criterion IDs must be unique"));
        }
    }
    Ok(())
}

fn verify_key(key: &str) -> Result<()> {
    if key.len() > 128
        || !key
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
    {
        return Err(invalid(
            "Use an alphanumeric goal or step ID with optional . _ : -",
        ));
    }
    Ok(())
}

fn bounded_text(text: &str, bytes: usize) -> Result<&str> {
    let text = text.trim();
    if text.is_empty() || text.len() > bytes {
        return Err(invalid("A required goal field is empty or too long"));
    }
    Ok(text)
}

fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn json_string<T: Serialize>(value: &T) -> Result<String> {
    let result = serde_json::to_string(value).map_err(|_| RuntimeError::Unavailable)?;
    if result.len() > MAX_CHECKPOINT_BYTES {
        return Err(RuntimeError::Limit(
            "Goal state exceeds the checkpoint size limit".to_owned(),
        ));
    }
    Ok(result)
}

fn json_column<T: DeserializeOwned>(row: &Row<'_>, index: usize) -> rusqlite::Result<T> {
    let serialized: String = row.get(index)?;
    serde_json::from_str(&serialized).map_err(|err| column_error(index, err))
}

fn optional_json_column<T: DeserializeOwned>(
    row: &Row<'_>,
    index: usize,
) -> rusqlite::Result<Option<T>> {
    let serialized: Option<String> = row.get(index)?;
    serialized
        .map(|value| serde_json::from_str(&value).map_err(|err| column_error(index, err)))
        .transpose()
}

fn column_error(index: usize, error: impl Error + Send + Sync + 'static) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        index,
        Type::Text,
        Box::new(io::Error::new(io::ErrorKind::InvalidData, error)),
    )
}

fn goal_missing() -> RuntimeError {
    RuntimeError::NotFound("The goal was not found in this workspace".to_owned())
}

fn invalid(message: &str) -> RuntimeError {
    RuntimeError::Input(message.to_owned())
}

fn conflict(message: &str) -> RuntimeError {
    RuntimeError::Conflict(message.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn goal_path_evidence_is_scoped_and_failed_checkpoints_leave_no_snapshots() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let parent = tempfile::tempdir()?;
        let root = parent.path().join("workspace");
        std::fs::create_dir(&root)?;
        std::fs::write(root.join("valid.txt"), b"valid")?;
        std::fs::write(parent.path().join("outside.txt"), b"outside")?;
        let store = Store::open(profile.path())?;
        let workspace = store.register_workspace(&root)?;
        let goal = store.run_goal(&workspace.id, "fixture", serde_json::from_value(json!({
            "goalKey":"evidence-fixture","objective":"Capture bounded evidence","scheduledContinuation":"off"
        })).unwrap())?;
        let request = |updates: Value| {
            serde_json::from_value(json!({
            "goalId":goal["goalId"],"expectedRevision":goal["revision"],
            "currentPhase":"fixture","summary":"fixture","nextAction":"continue",
            "stepUpdates":updates,
            "evidence":[{"kind":"path","value":"valid.txt"},{"kind":"path","value":"../outside.txt"}]
        })).unwrap()
        };
        assert!(
            store
                .checkpoint_goal(&workspace.id, "other-client", request(json!([])))
                .is_err()
        );
        assert!(crate::file_checkpoints::desktop_list(&store, &workspace.id)?.is_empty());
        assert!(
            store
                .checkpoint_goal(
                    &workspace.id,
                    "fixture",
                    request(json!([{"stepId":"missing","status":"completed"}]))
                )
                .is_err()
        );
        assert!(crate::file_checkpoints::desktop_list(&store, &workspace.id)?.is_empty());
        store.checkpoint_goal(&workspace.id, "fixture", request(json!([])))?;
        let saved = crate::file_checkpoints::desktop_list(&store, &workspace.id)?;
        assert_eq!(saved.len(), 1);
        Ok(())
    }

    #[test]
    fn migrated_continuations_are_projected_only_for_the_owning_workspace_and_client() -> Result<()>
    {
        let profile = tempfile::tempdir()?;
        let root = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let workspace = store.register_workspace(root.path())?;
        let request = serde_json::from_value(json!({
            "goalKey": "migrated", "objective": "Inspect an existing scheduled continuation",
        }))
        .expect("valid Goal request");
        let goal = store.run_goal(&workspace.id, "test-client", request)?;
        let goal_id = goal["goalId"].as_str().expect("Goal ID");
        let connection = store.connection()?;
        connection.execute_batch(
            "CREATE TABLE goal_scheduled_continuations (
                id TEXT NOT NULL, goal_id TEXT NOT NULL, generation INTEGER NOT NULL,
                source_goal_revision INTEGER NOT NULL, status TEXT NOT NULL, occurrence TEXT NOT NULL,
                destination TEXT NOT NULL, execution_preference TEXT NOT NULL, confirmed_runs_on TEXT,
                due_at TEXT NOT NULL, native_task_id TEXT, request_fingerprint TEXT NOT NULL,
                version INTEGER NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
            );",
        )?;
        connection.execute(
            "INSERT INTO goal_scheduled_continuations
             VALUES ('previous', ?1, 1, 2, 'claimed', 'once', 'current_chat', 'cloud', NULL,
                     '2026-11-30T01:00:00Z', NULL, 'private-fingerprint', 3,
                     '2026-11-30T00:00:00Z', '2026-11-30T01:00:00Z')",
            [goal_id],
        )?;
        drop(connection);
        let by_id = || {
            serde_json::from_value(json!({ "continuationId": "previous" }))
                .expect("valid schedule request")
        };
        let old = store.get_scheduled_continuation(&workspace.id, "test-client", by_id())?;
        assert_eq!(old["generation"], 1);
        assert_eq!(old["rescheduleCount"], 0);
        assert!(old.get("orphanRecoveryCount").is_none());
        assert!(old.get("intervalMinutes").is_none());
        assert!(old.get("requestFingerprint").is_none());
        assert!(old.get("ownerClientId").is_none());

        let connection = store.connection()?;
        connection.execute_batch(
            "ALTER TABLE goal_scheduled_continuations ADD COLUMN interval_minutes INTEGER;",
        )?;
        connection.execute(
            "INSERT INTO goal_scheduled_continuations
             VALUES ('ongoing', ?1, 2, 4, 'scheduled', 'interval', 'current_chat', 'cloud', 'unverified',
                     '2026-11-30T02:00:00Z', 'fixture-native-task', 'private-fingerprint', 1,
                     '2026-11-30T01:05:00Z', '2026-11-30T01:05:00Z', 60)",
            [goal_id],
        )?;
        drop(connection);
        let latest = serde_json::from_value(json!({ "goalId": goal_id, "latest": true }))
            .expect("valid latest schedule request");
        let schedule = store.get_scheduled_continuation(&workspace.id, "test-client", latest)?;
        assert_eq!(schedule["continuationId"], "ongoing");
        assert_eq!(schedule["intervalMinutes"], 60);
        assert_eq!(schedule["nativeTaskId"], "fixture-native-task");
        assert_eq!(schedule["confirmedRunsOn"], "unverified");
        assert!(matches!(
            store.get_scheduled_continuation(&workspace.id, "other-client", by_id()),
            Err(RuntimeError::Denied(_))
        ));
        assert!(matches!(
            store.get_scheduled_continuation("other-workspace", "test-client", by_id()),
            Err(RuntimeError::Input(_))
        ));
        Ok(())
    }

    #[test]
    fn active_goal_resumes_without_worker_lease_and_preserves_revision_and_owner() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let root = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let workspace = store.register_workspace(root.path())?;
        let initial = store.run_goal(
            &workspace.id,
            "test-client",
            serde_json::from_value(
                json!({"goalKey":"resume","objective":"Continue existing work"}),
            )
            .unwrap(),
        )?;
        let id = initial["goalId"].as_str().unwrap();
        // Simulate an earlier native database with a checkpoint and stale worker state.
        let first_checkpoint = serde_json::from_value(json!({
            "goalId":id,"expectedRevision":initial["revision"],"currentPhase":"working",
            "summary":"Persist progress","nextAction":"continue",
            "resumeContext":{"worktree":"preserve this context"},
            "trackedTasks":[{"taskId":"fixture-job","provider":"process","role":"blocking_job","cancelWithGoal":true}]
        }))
        .unwrap();
        let initial = store.checkpoint_goal(&workspace.id, "test-client", first_checkpoint)?;
        {
            let legacy = store.connection()?;
            legacy.execute_batch(
                "ALTER TABLE goals ADD COLUMN lease_token_hash TEXT;
                 ALTER TABLE goals ADD COLUMN lease_expires_at TEXT;
                 UPDATE goals SET lease_token_hash='old', lease_expires_at='2099-01-01T00:00:00Z';
                 PRAGMA user_version=2;",
            )?;
        }
        drop(store);
        let store = Store::open(profile.path())?;
        let retired_columns: i64 = store.connection()?.query_row(
            "SELECT count(*) FROM pragma_table_info('goals') WHERE name GLOB 'lease_*'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(retired_columns, 0);
        let existing = store.get_goal(
            &workspace.id,
            "test-client",
            GetGoal {
                goal_id: Some(id.to_owned()),
                workspace_id: None,
                goal_key: None,
            },
        )?;
        assert_eq!(
            existing["lastCheckpoint"]["resumeContext"]["worktree"],
            "preserve this context"
        );
        let request = || serde_json::from_value::<RunGoal>(json!({"goalKey":"resume"})).unwrap();
        assert!(matches!(
            store.run_goal(&workspace.id, "other-client", request()),
            Err(RuntimeError::Denied(_))
        ));
        let resumed = store.run_goal(&workspace.id, "test-client", request())?;
        assert_eq!(resumed["acquired"], true);
        assert_eq!(resumed["goalId"], initial["goalId"]);
        assert_eq!(resumed["revision"], initial["revision"]);
        assert!(resumed.get("leaseToken").is_none());
        let checkpoint = || {
            serde_json::from_value(json!({
                "goalId":id,"expectedRevision":initial["revision"],"currentPhase":"working",
                "summary":"Continue without worker ownership","nextAction":"continue"
            }))
            .unwrap()
        };
        assert!(
            store
                .checkpoint_goal(&workspace.id, "other-client", checkpoint())
                .is_err()
        );
        let saved = store.checkpoint_goal(&workspace.id, "test-client", checkpoint())?;
        assert_eq!(saved["revision"], 2);
        assert_eq!(saved["trackedTasks"][0]["taskId"], "fixture-job");
        assert_eq!(
            saved["lastCheckpoint"]["activeTaskIds"],
            json!(["fixture-job"])
        );
        assert!(
            store
                .checkpoint_goal(&workspace.id, "test-client", checkpoint())
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn scheduled_goal_does_not_reserve_workspace() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let root = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let workspace = store.register_workspace(root.path())?;
        let request = |key: &str| -> RunGoal {
            serde_json::from_value(
                json!({ "goalKey": key, "objective": "Verify workspace ownership" }),
            )
            .expect("valid request")
        };
        let existing = store.run_goal(&workspace.id, "test-client", request("scheduled"))?;
        {
            let connection = store.connection()?;
            connection.execute_batch(
                "CREATE TABLE goal_scheduled_continuations (goal_id TEXT NOT NULL, status TEXT NOT NULL);",
            )?;
            connection.execute(
                "INSERT INTO goal_scheduled_continuations VALUES (?1, 'scheduled')",
                [existing["goalId"].as_str().expect("goal id")],
            )?;
        }

        let other = store.run_goal(&workspace.id, "test-client", request("other"))?;
        assert_eq!(other["acquired"], true);
        store.connection()?.execute(
            "UPDATE goal_scheduled_continuations SET status = 'cancelled'",
            [],
        )?;
        let next = store.run_goal(&workspace.id, "test-client", request("other"))?;
        assert_eq!(next["acquired"], true);
        Ok(())
    }
}
