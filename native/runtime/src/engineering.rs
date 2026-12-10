//! Read-only policy preparation for the Engineering Harness.

use std::{
    collections::BTreeMap,
    io::{self, Read},
    path::{Path, PathBuf},
};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    Result, RuntimeError,
    files::{FileRead, WorkspaceFiles},
    git,
    goals::{GetGoal, RunGoal},
    store::Store,
};

const GLOBAL_SETTINGS: &str = "engineering_harness_settings_v1";
const WORKSPACE_SETTINGS: &str = "engineering_harness_workspace_overrides_v1";
const PROJECT_PROFILE: &str = ".lnwjud/project-profile.json";
const MAX_PROJECT_PROFILE_BYTES: usize = 128 * 1024;
const MAX_AGENT_SCOPES: usize = 16;
const MAX_INSTRUCTION_BYTES: u64 = 64 * 1024;

mod settings;

pub(crate) use settings::{desktop_preferences, save_global_settings, save_workspace_overrides};

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PrepareTask {
    pub workspace_id: String,
    #[schemars(length(min = 1, max = 32768))]
    pub objective: String,
    pub scoped_path: Option<PathBuf>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct StartTask {
    pub workspace_id: String,
    goal_key: String,
    #[schemars(length(min = 1, max = 4096))]
    objective: String,
    scoped_path: Option<PathBuf>,
    adopt_legacy_revision: Option<i64>,
    /// Explicitly refresh a changed native policy at the exact existing Goal revision.
    refresh_policy_revision: Option<i64>,
    /// Explicit user opt-in/out; omit to preserve the existing schedule policy.
    scheduled_continuation: Option<crate::goals::Scheduling>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TaskStatus {
    goal_id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct InspectDiff {
    pub goal_id: String,
    pub expected_revision: i64,
    pub expected_user_intent_revision: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Review {
    client: ReviewClient,
    access: InspectDiff,
    review_id: uuid::Uuid,
    gate_id: String,
    reviewer: String,
    note: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ReviewClient {
    Desktop,
    Stdio,
}

pub fn record_local_review(data: &Path, workspace: &Path, input: impl Read) -> Result<Value> {
    let mut body = zeroize::Zeroizing::new(Vec::new());
    input.take(24 * 1024 + 1).read_to_end(&mut body)?;
    if body.len() > 24 * 1024 {
        return Err(RuntimeError::Limit(
            "The review receipt is too large".to_owned(),
        ));
    }
    let request: Review = serde_json::from_slice(&body)
        .map_err(|_| RuntimeError::Input("Invalid local Engineering review".to_owned()))?;
    drop(body);
    let note = request.note.trim();
    let reviewer = request.reviewer.trim();
    if !matches!(
        request.gate_id.as_str(),
        "coverage" | "docs_impact" | "self_review" | "independent_review" | "security_review"
    ) || reviewer.is_empty()
        || reviewer.len() > 256
        || reviewer.chars().any(char::is_control)
        || note.is_empty()
        || note.len() > 4096
    {
        return Err(RuntimeError::Input(
            "Choose a review gate and provide the reviewer's name and findings".to_owned(),
        ));
    }
    let intent_revision = request
        .access
        .expected_user_intent_revision
        .ok_or_else(|| {
            RuntimeError::Input("A local review must include the user intent revision".to_owned())
        })?;
    let store = Store::open(data)?;
    let workspace = dunce::canonicalize(workspace)?;
    let files = WorkspaceFiles::open(crate::profile_ipc::active_workspace(
        &store,
        Some(&workspace),
    )?)?;
    let workspace = &files.workspace().id;
    let _mutation = store.enter_mutation(workspace)?;
    if crate::jobs::active_in_workspace(&*store.connection()?, workspace)? {
        return Err(RuntimeError::Conflict(
            "Workspace work is still active; record the review after it settles".to_owned(),
        ));
    }
    let actor = match request.client {
        ReviewClient::Desktop => "desktop-mcp-http",
        ReviewClient::Stdio => crate::profile_ipc::STDIO_ACTOR,
    };
    let context = store.engineering_observation_context(workspace, actor, &request.access)?;
    let current = prepare_scoped(
        &store,
        &files,
        &context.objective,
        context.scoped_path.as_deref(),
    )?;
    if !current.enabled || current.policy_digest != context.policy_digest {
        return Err(RuntimeError::Conflict(
            "The Engineering policy changed before the review was recorded".to_owned(),
        ));
    }
    let source = git::source_state(&files)?;
    store.record_engineering_gate(workspace, actor, request.access, crate::goals::GateReceipt {
        gate_id: &request.gate_id,
        policy_digest: &context.policy_digest,
        intent_revision,
        source: crate::goals::GateSource::Review,
        result: json!({ "reviewId": request.review_id, "reviewer": reviewer, "note": note, "sourceDigest": source.digest, "commit": source.commit }),
    })
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    Standard,
    #[default]
    Senior,
    Strict,
    Custom,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ApplyTo {
    #[default]
    CodingProjects,
    AllWorkspaces,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct GlobalSettings {
    schema_version: u32,
    enabled: bool,
    profile: Preset,
    apply_to: ApplyTo,
    auto_project_assessment: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    custom: Option<Value>,
    #[serde(flatten)]
    delivery_options: BTreeMap<String, Value>,
}

impl Default for GlobalSettings {
    fn default() -> Self {
        Self {
            schema_version: 1,
            enabled: false,
            profile: Preset::Senior,
            apply_to: ApplyTo::CodingProjects,
            auto_project_assessment: true,
            custom: None,
            delivery_options: BTreeMap::new(),
        }
    }
}

pub(crate) fn set_enabled(store: &Store, enabled: bool) -> Result<()> {
    use rusqlite::TransactionBehavior;

    let mut database = store.connection()?;
    let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let stored = crate::store::setting_from(&transaction, GLOBAL_SETTINGS)?;
    let (mut current, diagnostic) = settings::parse_global_settings(stored.as_deref());
    if diagnostic.is_some() {
        return Err(RuntimeError::Conflict(
            "The Engineering settings use an unrecognized format".to_owned(),
        ));
    }
    current.enabled = enabled;
    let json = serde_json::to_string(&current).map_err(|_| RuntimeError::Unavailable)?;
    crate::store::write_setting(&transaction, GLOBAL_SETTINGS, &json)?;
    transaction.commit()?;
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum WorkspaceMode {
    #[default]
    Inherit,
    On,
    Off,
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct WorkspaceOverride {
    mode: WorkspaceMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<Preset>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ProjectMode {
    #[default]
    Inherit,
    Off,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct ProjectPolicy {
    mode: ProjectMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<Preset>,
    commands: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    architecture: Option<ArchitecturePolicy>,
    required_platforms: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ArchitecturePolicy {
    check_command: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ProjectProfile {
    engineering: ProjectPolicy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum TaskScope {
    Coding,
    NonCode,
    Unknown,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum PolicySource {
    Global,
    Workspace,
    Project,
    TaskScope,
    ProjectSignal,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineeringPreparation {
    pub objective: String,
    pub workspace_id: String,
    pub enabled: bool,
    pub profile: Preset,
    source: PolicySource,
    task_scope: TaskScope,
    project: ProjectPolicy,
    pub manifests: Vec<String>,
    pub policy_digest: String,
    assessment: Assessment,
    #[serde(skip_serializing)]
    custom: Option<Value>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Assessment {
    instructions: Vec<Instruction>,
    code_graph_indexed: bool,
    fingerprint: String,
    warnings: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Instruction {
    path: String,
    scope_path: String,
    status: &'static str,
    bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    freshness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
}

pub fn prepare(
    store: &Store,
    files: &WorkspaceFiles,
    objective: &str,
) -> Result<EngineeringPreparation> {
    prepare_scoped(store, files, objective, None)
}

pub fn prepare_scoped(
    store: &Store,
    files: &WorkspaceFiles,
    objective: &str,
    scope_path: Option<&Path>,
) -> Result<EngineeringPreparation> {
    let objective = objective.trim();
    if objective.is_empty() || objective.encode_utf16().count() > 32_768 {
        return Err(RuntimeError::Input(
            "Engineering objective is empty or too long".to_owned(),
        ));
    }

    let global = store.setting(GLOBAL_SETTINGS)?;
    let (global, _) = settings::parse_global_settings(global.as_deref());
    let id = &files.workspace().id;
    let workspace = store.setting(WORKSPACE_SETTINGS)?;
    let workspace = settings::parse_workspace_overrides(workspace.as_deref())
        .remove(id)
        .unwrap_or_default();

    let (mut enabled, mut source) = match workspace.mode {
        WorkspaceMode::On => (true, PolicySource::Workspace),
        WorkspaceMode::Off => (false, PolicySource::Workspace),
        WorkspaceMode::Inherit => (global.enabled, PolicySource::Global),
    };
    let scope = classify_objective(objective);
    let mut project = ProjectPolicy::default();
    let mut sources = BTreeMap::new();
    let mut manifests = Vec::new();
    let root = &files.workspace().real_root_path;
    let scope_path = match scope_path.filter(|path| {
        *path != root && *path != files.workspace().root_path && *path != Path::new(".")
    }) {
        Some(scope) => Some(files.scoped_path(scope)?),
        None => None,
    };
    let mut instructions = Vec::new();

    if enabled && scope == TaskScope::Coding {
        if let Some(document) = optional_text(files, PROJECT_PROFILE)? {
            if document.len() > MAX_PROJECT_PROFILE_BYTES {
                return Err(RuntimeError::Limit(
                    "Project profile exceeds its size limit".to_owned(),
                ));
            }
            project = serde_json::from_str::<ProjectProfile>(&document)
                .map_err(|_| invalid_project())?
                .engineering;
            validate_project(&project)?;
            sources.insert(
                PROJECT_PROFILE,
                hex::encode(Sha256::digest(document.as_bytes())),
            );
        }
        if project.mode == ProjectMode::Off {
            enabled = false;
            source = PolicySource::Project;
        } else {
            for name in [
                "Cargo.toml",
                "package.json",
                "pyproject.toml",
                "go.mod",
                "pom.xml",
                "build.gradle",
                "Gemfile",
                "composer.json",
            ] {
                if let Some(text) = optional_text(files, name)? {
                    manifests.push(name.to_owned());
                    sources.insert(name, hex::encode(Sha256::digest(text.as_bytes())));
                }
            }
            if global.apply_to == ApplyTo::CodingProjects && manifests.is_empty() {
                enabled = false;
                source = PolicySource::ProjectSignal;
            }
        }
    } else if enabled {
        enabled = false;
        source = PolicySource::TaskScope;
    }

    if enabled {
        instructions = assessment_instructions(files, scope_path)?;
    }
    let instruction_sources = instructions.iter().map(|entry| json!({
        "path": entry.path, "status": entry.status, "bytes": entry.bytes, "freshness": entry.freshness
    })).collect::<Vec<_>>();
    let code_graph_indexed = enabled
        && files
            .directory()
            .metadata(".codegraph")
            .is_ok_and(|metadata| metadata.is_dir());
    let warnings = instructions
        .iter()
        .filter_map(|entry| match entry.status {
            "truncated" => Some(format!(
                "{} exceeds {} bytes and was truncated.",
                entry.path, MAX_INSTRUCTION_BYTES
            )),
            "unreadable" => Some(format!("{} could not be read.", entry.path)),
            _ => None,
        })
        .collect();

    let base = workspace.profile.unwrap_or(global.profile);
    let profile = match (base, project.profile) {
        (Preset::Custom, Some(Preset::Strict)) => Preset::Strict,
        (_, Some(project)) => base.max(project),
        _ => base,
    };
    let fingerprint = json!({
        "schemaVersion": 1,
        "workspaceId": id,
        "globalSettings": global,
        "workspaceOverride": workspace,
        "project": project,
        "projectSources": sources,
        "instructionSources": instruction_sources,
        "codeGraphIndexed": code_graph_indexed,
        "taskScope": scope,
        "enabled": enabled,
        "profile": profile
    });
    let policy_digest = hex::encode(Sha256::digest(fingerprint.to_string().as_bytes()));
    Ok(EngineeringPreparation {
        objective: objective.to_owned(),
        workspace_id: id.clone(),
        enabled,
        profile,
        source,
        task_scope: scope,
        project,
        manifests,
        assessment: Assessment {
            instructions,
            code_graph_indexed,
            fingerprint: policy_digest.clone(),
            warnings,
        },
        custom: global.custom,
        policy_digest,
    })
}

pub(crate) fn prepare_task(
    store: &Store,
    files: &WorkspaceFiles,
    request: PrepareTask,
) -> Result<Value> {
    let preparation = prepare_scoped(
        store,
        files,
        &request.objective,
        request.scoped_path.as_deref(),
    )?;
    let workflow = plan_workflow(&preparation);
    let manifest = preparation.manifests.first().map(String::as_str);
    let kind = match manifest {
        Some("Cargo.toml") => "rust",
        Some("package.json") => "javascript",
        Some("pyproject.toml") => "python",
        Some("go.mod") => "go",
        Some("pom.xml" | "build.gradle") => "java",
        Some("Gemfile") => "ruby",
        Some("composer.json") => "php",
        _ => "unknown",
    };
    let profile_available = preparation.project.mode != ProjectMode::Inherit
        || preparation.project.profile.is_some()
        || !preparation.project.commands.is_empty()
        || preparation.project.architecture.is_some()
        || !preparation.project.required_platforms.is_empty();
    let mut assessment =
        serde_json::to_value(&preparation.assessment).map_err(|_| RuntimeError::Unavailable)?;
    assessment["project"] = json!({
        "rootPath": files.workspace().real_root_path,
        "kind": kind, "detectedFiles": preparation.manifests,
        "confidence": if manifest.is_some() { "high" } else { "none" },
        "suggestedCommands": preparation.project.commands,
    });
    assessment["projectProfileStatus"] = json!(if profile_available {
        "loaded"
    } else {
        "missing"
    });
    assessment["projectProfile"] = if profile_available {
        json!({ "engineering": preparation.project })
    } else {
        json!({})
    };
    Ok(json!({
        "objective": preparation.objective,
        "assessment": assessment,
        "policy": {
            "enabled": preparation.enabled,
            "profile": preparation.profile,
            "source": preparation.source,
            "taskScope": preparation.task_scope,
            "policyDigest": preparation.policy_digest,
            "reasons": [policy_reason(&preparation)],
            "custom": preparation.custom,
        },
        "workflow": workflow,
        "engineeringTask": {
            "objective": preparation.objective,
            "scopedPath": request.scoped_path,
            "policyDigest": preparation.policy_digest,
            "primaryTaskKind": workflow["primaryTaskKind"],
            "riskTier": workflow["riskTier"],
            "deliveryScope": workflow["deliveryScope"],
        }
    }))
}

pub(crate) fn start_task(
    store: &Store,
    files: &WorkspaceFiles,
    actor: &str,
    request: StartTask,
) -> Result<Value> {
    let id = &files.workspace().id;
    let existing = match store.get_goal(
        id,
        actor,
        GetGoal {
            goal_id: None,
            workspace_id: None,
            goal_key: Some(request.goal_key.clone()),
        },
    ) {
        Ok(goal) => Some(goal),
        Err(RuntimeError::NotFound(_)) => None,
        Err(error) => return Err(error),
    };
    let refreshing = request.refresh_policy_revision.is_some();
    let legacy = existing
        .as_ref()
        .and_then(|goal| goal.get("engineering"))
        .filter(|metadata| metadata.is_object() && metadata["nativePolicyVersion"] != 1);
    if refreshing
        && (existing.is_none()
            || legacy.is_some()
            || request.adopt_legacy_revision.is_some()
            || request.scheduled_continuation.is_some())
    {
        return Err(RuntimeError::Conflict(
            "Refresh only an existing native Engineering Goal; change scheduling separately"
                .to_owned(),
        ));
    }
    if legacy.is_some() && request.scheduled_continuation.is_some() {
        return Err(RuntimeError::Conflict(
            "Adopt the existing Engineering Goal first, then resume it with the explicit scheduled continuation policy".to_owned(),
        ));
    }
    if request.adopt_legacy_revision.is_some() != legacy.is_some() {
        return Err(RuntimeError::Conflict(
            "Adopt an imported Engineering task with its exact current Goal revision".to_owned(),
        ));
    }
    if existing
        .as_ref()
        .is_some_and(|goal| goal["engineering"]["nativePolicyVersion"] != 1 && legacy.is_none())
    {
        return Err(RuntimeError::Conflict(
            "The existing task uses a different Goal workflow".to_owned(),
        ));
    }
    let previous_scope = existing
        .as_ref()
        .and_then(|goal| goal["engineering"]["scopedPath"].as_str())
        .map(PathBuf::from);
    if let Some(goal) = existing.as_ref().filter(|_| legacy.is_some() || refreshing) {
        if goal["objective"].as_str() != Some(request.objective.trim()) {
            return Err(RuntimeError::Conflict(
                "Engineering policy updates must preserve the original Goal objective".to_owned(),
            ));
        }
        if let Some(requested) = request.scoped_path.as_deref() {
            let previous = previous_scope
                .as_deref()
                .map(|path| files.scoped_path(path))
                .transpose()?;
            if previous != Some(files.scoped_path(requested)?) {
                return Err(RuntimeError::Denied(
                    "Engineering policy updates must preserve the previous Engineering scope"
                        .to_owned(),
                ));
            }
        }
    }
    let scope = if legacy.is_some() || refreshing {
        previous_scope
    } else {
        request.scoped_path.or(previous_scope)
    };
    let prepared = prepare_task(
        store,
        files,
        PrepareTask {
            workspace_id: request.workspace_id,
            objective: request.objective.clone(),
            scoped_path: scope.clone(),
        },
    )?;
    if prepared["policy"]["enabled"] != true {
        return Err(RuntimeError::Conflict(
            "Engineering Harness is disabled for this task".to_owned(),
        ));
    }
    let workflow = &prepared["workflow"];
    let mut metadata = json!({
        "schemaVersion": 1,
        "nativePolicyVersion": 1,
        "primaryTaskKind": workflow["primaryTaskKind"],
        "riskTier": workflow["riskTier"],
        "policyDigest": prepared["policy"]["policyDigest"],
        "deliveryScope": workflow["deliveryScope"],
        "scopedPath": scope,
        "gates": workflow["gates"],
    });
    if let (Some(expected_revision), Some(existing), Some(legacy)) =
        (request.adopt_legacy_revision, existing.as_ref(), legacy)
    {
        if legacy["deliveryScope"] != "local" || metadata["deliveryScope"] != "local" {
            return Err(RuntimeError::Conflict(
                "Legacy adoption requires an Engineering Goal for local validation".to_owned(),
            ));
        }
        let intent = existing["userIntentRevision"]
            .as_i64()
            .ok_or(RuntimeError::Unavailable)?;
        retain_required_gates(&mut metadata, legacy, intent)?;
        return store.adopt_legacy_engineering(
            id,
            actor,
            crate::goals::LegacyEngineeringAdoption {
                goal_id: existing["goalId"]
                    .as_str()
                    .ok_or(RuntimeError::Unavailable)?,
                expected_revision,
                metadata: &metadata,
            },
        );
    }
    if let (Some(expected_revision), Some(existing)) =
        (request.refresh_policy_revision, existing.as_ref())
    {
        let previous = &existing["engineering"];
        if previous["nativePolicyVersion"] != 1
            || previous["deliveryScope"] != metadata["deliveryScope"]
        {
            return Err(RuntimeError::Conflict(
                "Refresh requires the same native Engineering delivery scope".to_owned(),
            ));
        }
        let intent = existing["userIntentRevision"]
            .as_i64()
            .ok_or(RuntimeError::Unavailable)?;
        retain_required_gates(&mut metadata, previous, intent)?;
        return store.refresh_native_engineering(
            id,
            actor,
            existing["goalId"]
                .as_str()
                .ok_or(RuntimeError::Unavailable)?,
            expected_revision,
            &metadata,
        );
    }
    let mut goal_request = RunGoal::from_engineering(
        request.goal_key,
        request.objective,
        workflow["workflow"].clone(),
    )?;
    goal_request.scheduled_continuation = request.scheduled_continuation;
    store.run_prepared_goal(id, actor, goal_request, Some(metadata))
}

fn retain_required_gates(metadata: &mut Value, legacy: &Value, intent: i64) -> Result<()> {
    if legacy["reviewFindings"].as_array().is_some_and(|findings| {
        findings.iter().any(|finding| {
            finding["severity"] == "blocking"
                && !matches!(finding["state"].as_str(), Some("rejected" | "resolved"))
        })
    }) {
        return Err(RuntimeError::Conflict(
            "Resolve the existing blocking Engineering review findings before changing policy"
                .to_owned(),
        ));
    }
    let risks = ["low", "medium", "high", "critical"];
    let risk_rank = |value: &Value| risks.iter().position(|risk| value == *risk);
    let (Some(previous_risk), Some(current_risk)) = (
        risk_rank(&legacy["riskTier"]),
        risk_rank(&metadata["riskTier"]),
    ) else {
        return Err(RuntimeError::Unavailable);
    };
    metadata["riskTier"] = json!(risks[previous_risk.max(current_risk)]);
    let previous = legacy["gates"]
        .as_array()
        .ok_or(RuntimeError::Unavailable)?;
    let current = metadata["gates"]
        .as_array_mut()
        .ok_or(RuntimeError::Unavailable)?;
    for old_gate in previous.iter().filter(|gate| {
        matches!(
            gate["applicability"].as_str(),
            Some("required" | "unresolved")
        )
    }) {
        let gate = match current.iter().position(|gate| gate["id"] == old_gate["id"]) {
            Some(index) => &mut current[index],
            None => {
                current.push(json!({
                    "id": old_gate["id"], "title": old_gate["title"], "reason": old_gate["reason"],
                }));
                current.last_mut().ok_or(RuntimeError::Unavailable)?
            }
        };
        if let Some(command) = old_gate["checkCommand"].as_str() {
            if gate["checkCommand"]
                .as_str()
                .is_some_and(|current| current != command)
            {
                return Err(RuntimeError::Conflict(
                    "The previous Engineering check command differs from the current policy"
                        .to_owned(),
                ));
            }
            gate["checkCommand"] = json!(command);
        }
        if let Some(previous_platforms) = old_gate["requiredPlatforms"].as_array() {
            let mut platforms = gate["requiredPlatforms"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            for platform in previous_platforms {
                if !platforms.contains(platform) {
                    platforms.push(platform.clone());
                }
            }
            gate["requiredPlatforms"] = json!(platforms);
        }
        gate["applicability"] = old_gate["applicability"].clone();
        gate["status"] = json!("pending");
    }
    for gate in current {
        gate["basedOnUserIntentRevision"] = json!(intent);
    }
    Ok(())
}

pub(crate) fn task_status(
    store: &Store,
    files: &WorkspaceFiles,
    actor: &str,
    request: TaskStatus,
) -> Result<Value> {
    let id = &files.workspace().id;
    let goal = store.get_goal(
        id,
        actor,
        GetGoal {
            goal_id: Some(request.goal_id),
            workspace_id: None,
            goal_key: None,
        },
    )?;
    let metadata = goal
        .get("engineering")
        .filter(|value| value.is_object())
        .ok_or_else(|| {
            RuntimeError::Input("The Goal does not have an Engineering task".to_owned())
        })?;
    let objective = goal["objective"]
        .as_str()
        .ok_or(RuntimeError::Unavailable)?;
    let current = prepare_task(
        store,
        files,
        PrepareTask {
            workspace_id: id.clone(),
            objective: objective.to_owned(),
            scoped_path: metadata["scopedPath"].as_str().map(PathBuf::from),
        },
    )?;
    let requires_adoption = goal["status"] == "active" && metadata["nativePolicyVersion"] != 1;
    let readiness = task_readiness(&goal, metadata);
    let policy_changed = current["policy"]["policyDigest"] != metadata["policyDigest"];
    let boundary = if goal["status"] != "active" {
        goal["status"].clone()
    } else if requires_adoption {
        json!("policy_adoption_required")
    } else if goal["blockers"]
        .as_array()
        .is_some_and(|blockers| !blockers.is_empty())
    {
        json!("blocked")
    } else if policy_changed || readiness["ready"] != true {
        json!("checks_pending")
    } else if metadata["deliveryScope"] == "local" {
        json!("ready_locally")
    } else {
        json!(format!(
            "{}_ready",
            metadata["deliveryScope"].as_str().unwrap_or("unknown")
        ))
    };
    Ok(json!({
        "goalId": goal["goalId"], "workspaceId": id, "status": goal["status"],
        "revision": goal["revision"], "requiresLegacyAdoption": requires_adoption,
        "currentPhase": goal["currentPhase"], "nextAction": goal["nextAction"],
        "blockers": goal["blockers"], "acceptanceCriteria": goal["acceptanceCriteria"],
        "readiness": readiness, "incompleteStepIds": readiness["incompleteStepIds"],
        "incompleteAcceptanceIds": readiness["incompleteAcceptanceIds"],
        "unresolvedGateIds": readiness["unresolvedGateIds"], "primaryTaskKind": metadata["primaryTaskKind"],
        "riskTier": metadata["riskTier"], "deliveryScope": metadata["deliveryScope"], "gates": metadata["gates"],
        "deliveryBoundary": boundary, "effectivePolicy": current["policy"], "policyChanged": policy_changed,
        "policyRefreshRevision": if goal["status"] == "active" && !requires_adoption && policy_changed && current["policy"]["enabled"] == true { goal["revision"].clone() } else { Value::Null },
        "engineeringTask": { "goalId": goal["goalId"], "policyDigest": metadata["policyDigest"],
            "goalRevision": goal["revision"], "userIntentRevision": goal["userIntentRevision"], "scopedPath": metadata["scopedPath"] },
    }))
}

pub(crate) fn task_readiness(goal: &Value, metadata: &Value) -> Value {
    let remaining = |rows: &Value| {
        rows.as_array()
            .into_iter()
            .flatten()
            .filter(|row| row["status"] != "completed")
            .filter_map(|row| row["id"].as_str().map(str::to_owned))
            .collect::<Vec<_>>()
    };
    let steps = remaining(&goal["plan"]["steps"]);
    let acceptance = remaining(&goal["acceptanceCriteria"]);
    let gates = metadata["gates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| {
            row["applicability"] == "unresolved"
                || row["applicability"] == "required" && row["status"] != "passed"
        })
        .filter_map(|row| row["id"].as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    let blocked = goal["blockers"]
        .as_array()
        .is_some_and(|values| !values.is_empty());
    json!({ "ready": !blocked && steps.is_empty() && acceptance.is_empty() && gates.is_empty(),
        "incompleteStepIds": steps, "incompleteAcceptanceIds": acceptance, "unresolvedGateIds": gates })
}

pub(crate) fn inspect_diff(
    store: &Store,
    files: &WorkspaceFiles,
    actor: &str,
    request: InspectDiff,
) -> Result<Value> {
    let workspace = &files.workspace().id;
    let context = store.engineering_observation_context(workspace, actor, &request)?;
    let prepared = prepare_scoped(
        store,
        files,
        &context.objective,
        context.scoped_path.as_deref(),
    )?;
    if !prepared.enabled || prepared.policy_digest != context.policy_digest {
        return Err(RuntimeError::Conflict(
            "The Engineering policy changed during the task".to_owned(),
        ));
    }
    let source = git::source_state(files)?;
    store.record_engineering_diff(workspace, actor, request, &context.policy_digest, source)
}

pub(crate) fn verify_completion(
    store: &Store,
    files: &WorkspaceFiles,
    actor: &str,
    goal_id: &str,
) -> Result<()> {
    let id = &files.workspace().id;
    let goal = store.get_goal(
        id,
        actor,
        GetGoal {
            goal_id: Some(goal_id.to_owned()),
            workspace_id: None,
            goal_key: None,
        },
    )?;
    let Some(metadata) = goal
        .get("engineering")
        .filter(|entry| entry["nativePolicyVersion"] == 1)
    else {
        return Ok(());
    };
    if task_readiness(&goal, metadata)["ready"] != true {
        return Ok(());
    }
    let objective = goal["objective"]
        .as_str()
        .ok_or(RuntimeError::Unavailable)?;
    let scoped = metadata["scopedPath"].as_str().map(Path::new);
    let current = prepare_scoped(store, files, objective, scoped)?;
    if metadata["policyDigest"] != current.policy_digest || !current.enabled {
        return Err(RuntimeError::Conflict(
            "The Engineering policy changed after validation".to_owned(),
        ));
    }
    let source = git::source_state(files)?;
    let observed: Vec<_> = metadata["gates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|gate| gate["status"] == "passed")
        .collect();
    if !observed.iter().any(|gate| gate["id"] == "diff")
        || observed
            .iter()
            .any(|gate| gate["evidence"]["sourceDigest"].as_str() != Some(source.digest.as_str()))
    {
        return Err(RuntimeError::Conflict(
            "The source changed after the Engineering evidence was recorded".to_owned(),
        ));
    }
    Ok(())
}

fn policy_reason(preparation: &EngineeringPreparation) -> &'static str {
    match preparation.source {
        PolicySource::Project => "Project policy disabled Engineering Harness for new tasks.",
        PolicySource::TaskScope => "Engineering preparation applies to coding tasks.",
        PolicySource::ProjectSignal => "No supported project manifest was found.",
        PolicySource::Workspace => "Using the workspace Engineering Harness setting.",
        PolicySource::Global => "Using the global Engineering Harness setting.",
    }
}

fn plan_workflow(preparation: &EngineeringPreparation) -> Value {
    use regex::RegexSet;
    use std::sync::LazyLock;
    static TASK_PATTERNS: LazyLock<RegexSet> = LazyLock::new(|| {
        RegexSet::new([
            r"\b(incident|outage)\b|production down|service down|เหตุขัดข้อง|ระบบล่ม",
            r"\b(review|audit)\b|ตรวจ(?:สอบ|โค้ด)|รีวิวโค้ด",
            r"\b(docs?|readme|typo|documentation)\b|เอกสาร|คำผิด",
            r"css[- ]only|style[- ]only|icon[- ]only|spacing[- ]only|ระยะห่าง|ไอคอน",
            r"\b(refactor|restructure|rewrite)\b|รีแฟ[คก]เตอร์|ปรับโครงสร้าง",
            r"\b(bug|fix|broken|fails?|error|regression|cannot|crash)\b|แก้บั[๊กค]+|แก้ปัญหา|พัง|เออเรอร์",
            r"\b(add|implement|feature|create|support|enable|improve|enhance)\b|เพิ่ม|สร้าง|รองรับ|ปรับปรุง",
            r"\b(dependency|upgrade|maintenance|chore|cleanup)\b|อัปเดต dependency|บำรุงรักษา",
        ])
        .expect("static task patterns")
    });
    let text = preparation.objective.to_lowercase();
    let delivery = requested_delivery(&text);
    let matched = TASK_PATTERNS.matches(&text);
    // Documentation often accompanies a functional change. It must not
    // suppress the regression/coverage plan for the implementation.
    static MECHANICAL_FIX: LazyLock<RegexSet> = LazyLock::new(|| {
        RegexSet::new([
            r"\b(typo|spelling|grammar)\b|คำผิด|สะกด",
            r"\b(bug|broken|fails?|error|regression|cannot|crash|oauth|api|database|scheduler|harness)\b|แก้บั[๊กค]+|แก้ปัญหา|พัง",
        ]).expect("static mechanical-fix patterns")
    });
    let mechanical_fix = MECHANICAL_FIX.matches(&text);
    let doc_or_style_fix = (matched.matched(2) || matched.matched(3))
        && mechanical_fix.matched(0)
        && !mechanical_fix.matched(1)
        && !matched.matched(4)
        && !matched.matched(6);
    let mut task = if matched.matched(0) {
        "incident"
    } else if matched.matched(4) {
        "refactor"
    } else if matched.matched(5) && !doc_or_style_fix {
        "bugfix"
    } else if matched.matched(6) {
        "feature"
    } else if matched.matched(2) {
        "docs"
    } else if matched.matched(3) || matched.matched(7) {
        "maintenance"
    } else if matched.matched(1) {
        "review"
    } else {
        "unknown"
    };
    let implementation_kind = task;
    let behavioral = matches!(
        implementation_kind,
        "feature" | "bugfix" | "refactor" | "incident"
    );
    if delivery == "release" {
        task = "release";
    }
    let has = |tokens: &[&str]| tokens.iter().any(|word| text.contains(word));
    let persists = has(&[
        "persist",
        "storage",
        "session",
        "token",
        "database",
        "restart",
        "ฐานข้อมูล",
        "โทเคน",
        "เซสชัน",
    ]);
    let security = has(&[
        "auth",
        "token",
        "permission",
        "security",
        "credential",
        "oauth",
        "สิทธิ์",
        "โทเคน",
    ]);
    let mut platforms: Vec<&str> = preparation
        .project
        .required_platforms
        .iter()
        .map(String::as_str)
        .collect();
    if platforms.is_empty() {
        for (terms, target) in [
            (&["windows"][..], "win32"),
            (&["macos", "mac os"][..], "darwin"),
            (&["linux"][..], "linux"),
        ] {
            if has(terms) {
                platforms.push(target);
            }
        }
    }
    let mechanical = !behavioral && (task == "docs" || task == "maintenance" && matched.matched(3));
    let (risk, reason) = if matches!(delivery, "release" | "deploy")
        || has(&[
            "data migration",
            "destructive",
            "drop table",
            "credential boundary",
        ]) {
        (
            "critical",
            "Delivery or data-boundary work requires recovery and provenance evidence.",
        )
    } else if persists
        || security
        || platforms.len() > 1
        || has(&[
            "schema",
            "migration",
            "cross-platform",
            "native app",
            "concurr",
            "race condition",
            "api contract",
        ])
    {
        (
            "high",
            "The change touches a persistent, security, concurrency or platform contract.",
        )
    } else if mechanical {
        (
            "low",
            "The change is documentation or a bounded mechanical edit.",
        )
    } else {
        (
            "medium",
            "Verify the requested behavior with focused evidence.",
        )
    };
    let custom = preparation
        .custom
        .as_ref()
        .filter(|_| preparation.profile == Preset::Custom);
    let strict = preparation.profile == Preset::Strict
        || custom.is_some_and(|custom| custom["validation"] == "strict");
    let review = preparation.profile == Preset::Strict
        || custom.is_some_and(|custom| custom["review"] == "always");
    let high = matches!(risk, "high" | "critical");
    let mut gates = vec![gate(
        "diff",
        "Diff and static inspection",
        "Verify that the change matches the requested scope.",
        true,
    )];
    if behavioral {
        gates.push(gate(
            "coverage",
            "Existing coverage inspection",
            "Find the tests that exercise the affected behavior.",
            true,
        ));
        gates.push(gate(
            "focused_validation",
            "Focused validation",
            "Run the smallest relevant regression or diagnostic.",
            risk != "low",
        ));
        if let Some(architecture) = &preparation.project.architecture {
            let mut check = gate(
                "architecture",
                "Project architecture check",
                "Run the architecture check declared by the project.",
                true,
            );
            check["checkCommand"] = json!(architecture.check_command);
            gates.push(check);
        }
    }
    if high || strict && behavioral {
        gates.push(gate(
            "integration",
            "Integration validation",
            "Prove the affected contract in combination with its callers.",
            true,
        ));
    }
    if persists {
        gates.push(gate(
            "restart_persistence",
            "Restart and persistence evidence",
            "Verify persisted state after a restart or reload.",
            true,
        ));
    }
    if security {
        gates.push(gate(
            "security_review",
            "Security boundary review",
            "Verify permission and credential boundaries.",
            true,
        ));
    }
    if !platforms.is_empty() {
        let mut check = gate(
            "cross_platform",
            "Cross-platform evidence",
            "Verify the change on its target platforms.",
            true,
        );
        check["requiredPlatforms"] = json!(platforms);
        gates.push(check);
    }
    if behavioral && (review || preparation.profile == Preset::Senior && risk != "low") {
        gates.push(gate(
            "self_review",
            "Implementation review",
            "Review compatibility, coverage and side effects.",
            true,
        ));
    }
    if high || review && behavioral {
        gates.push(gate(
            "independent_review",
            "Independent review",
            "Record an authorized independent review where available.",
            true,
        ));
    }
    gates.push(gate(
        "docs_impact",
        "Documentation impact",
        "Record any change to user, release or API documentation.",
        !custom.is_some_and(|custom| custom["docsImpactCheck"] == false),
    ));
    if matches!(delivery, "release" | "deploy") {
        gates.push(gate(
            "exact_sha_ci",
            "Exact-SHA hosted checks",
            "Verify the terminal run for the source SHA.",
            true,
        ));
        gates.push(gate(
            "package",
            "Artifact verification",
            "Verify the artifact and its provenance.",
            true,
        ));
    }
    let workflow_kind = if behavioral {
        implementation_kind
    } else {
        task
    };
    let steps: &[(&str, &str)] = match workflow_kind {
        "docs" => &[
            ("inspect", "Inspect the target and its conventions"),
            ("implement", "Make the requested edit"),
            ("validate", "Validate the resulting diff and links"),
        ],
        "review" => &[
            ("scope", "Identify the exact review base"),
            ("analyze", "Inspect the affected paths and callers"),
            ("report", "Report source-backed findings"),
        ],
        "bugfix" => &[
            (
                "reproduce",
                "Reproduce the issue or record the missing prerequisite",
            ),
            ("trace", "Identify the root cause"),
            ("plan", "Plan the fix and regression evidence"),
            ("implement", "Apply the fix"),
            ("validate", "Verify the fix"),
            ("review", "Review compatibility and side effects"),
        ],
        "refactor" => &[
            ("invariants", "Record current behavior and callers"),
            ("plan", "Plan the migration"),
            ("implement", "Refactor within the agreed scope"),
            ("validate", "Verify compatibility and architecture"),
            ("review", "Review dependency changes"),
        ],
        "release" => &[
            ("source", "Confirm the source SHA and authorization"),
            ("verify", "Verify the required checks"),
            ("artifacts", "Validate signatures and provenance"),
            ("deliver", "Complete authorized delivery"),
        ],
        _ => &[
            ("requirements", "Confirm the affected contracts"),
            ("architecture", "Inspect the existing design"),
            ("risk", "Identify risk and required evidence"),
            ("implement", "Implement the change"),
            ("validate", "Run relevant validation"),
            ("review", "Review the resulting change"),
        ],
    };
    let mut workflow = steps
        .iter()
        .map(|(id, title)| json!({ "id": id, "title": title }))
        .collect::<Vec<_>>();
    if matches!(delivery, "release" | "deploy") && workflow_kind != "release" {
        workflow.extend([
            json!({ "id": "delivery_source", "title": "Confirm the authorized delivery and exact source SHA" }),
            json!({ "id": "delivery_checks", "title": "Observe terminal hosted checks" }),
            json!({ "id": "delivery_artifacts", "title": "Verify artifacts and provenance" }),
            json!({ "id": "deliver", "title": "Complete and verify authorized delivery" }),
        ]);
    }
    let codegraph = preparation.assessment.code_graph_indexed
        && preparation.assessment.instructions.iter().any(|entry| {
            entry
                .content
                .as_deref()
                .is_some_and(|content| content.to_ascii_lowercase().contains("codegraph"))
        });
    json!({
        "primaryTaskKind": task, "riskTier": risk, "riskReasons": [reason], "deliveryScope": delivery,
        "analysisMode": if preparation.profile == Preset::Standard || custom.is_some_and(|value| value["analysis"] == "focused") { "focused" } else { "cross_file" },
        "selectedCodeIntelligence": if codegraph { "codegraph" } else { "lsp_search" },
        "codeIntelligenceReason": if codegraph { "The scoped instructions and local index select CodeGraph." } else { "Use available symbol inspection or workspace search." },
        "workflow": workflow,
        "gates": gates,
    })
}

fn gate(id: &str, title: &str, reason: &str, applicable: bool) -> Value {
    json!({ "id": id, "title": title, "reason": reason, "basedOnUserIntentRevision": 0,
        "applicability": if applicable { "required" } else { "not_applicable" },
        "status": if applicable { "pending" } else { "not_applicable" } })
}

fn requested_delivery(text: &str) -> &'static str {
    use regex::Regex;
    use std::sync::LazyLock;
    static ACTIONS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(deploy|release|merge|pull request|push|commit)\b|ส่งขึ้น\s+git|คอมมิต|เผยแพร่(?:รุ่น|เวอร์ชัน)").expect("static delivery patterns")
    });
    static CONTEXT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(not|never|don't|without|no|review|audit|compare|inspect|list|prior|previous|old|history|check)\b|ไม่|ห้าม|อย่า|ตรวจสอบ").expect("static delivery context")
    });
    // A noun phrase (release notes, merge conflict, commit hash) describes a
    // subject, not authorization for a remote mutation.
    static NON_DELIVERY_SUFFIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\s+(?:notes?|process|checklist|gates?|artifacts?|workflow|status|history|candidate|checks?|tests?|scripts?|metadata|docs?|documentation|hash|sha|id|conflicts?|notifications?|events?)\b")
            .expect("static delivery noun patterns")
    });
    const ORDER: [&str; 6] = [
        "deploy",
        "release",
        "merge",
        "pull_request",
        "push",
        "commit",
    ];
    let mut result = None;
    for clause in text.split(['\n', '.', ',', ';', '!']) {
        for found in ACTIONS.find_iter(clause) {
            if CONTEXT.is_match(&clause[..found.start()])
                || (matches!(
                    found.as_str(),
                    "release" | "merge" | "commit" | "push" | "pull request"
                ) && NON_DELIVERY_SUFFIX.is_match(&clause[found.end()..]))
            {
                continue;
            }
            let action = match found.as_str() {
                "deploy" => 0,
                "release" => 1,
                "merge" => 2,
                "pull request" => 3,
                "commit" | "คอมมิต" => 5,
                otherwise if otherwise.starts_with("เผยแพร่") => 1,
                _ => 4,
            };
            result = Some(result.map_or(action, |previous: usize| previous.min(action)));
        }
    }
    result.map_or("local", |position| ORDER[position])
}

fn assessment_instructions(
    files: &WorkspaceFiles,
    scoped_path: Option<&Path>,
) -> Result<Vec<Instruction>> {
    let mut target = scoped_path.unwrap_or(Path::new("."));
    let root = files.directory();
    while !target.as_os_str().is_empty() && target != Path::new(".") {
        match root.metadata(target) {
            Ok(metadata) if metadata.is_dir() => break,
            Ok(_) if Some(target) != scoped_path => {
                return Err(RuntimeError::Input(
                    "Scoped path traverses a file".to_owned(),
                ));
            }
            Ok(_) => (),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) => {}
            Err(error) => return Err(error.into()),
        }
        target = target.parent().unwrap_or(Path::new("."));
    }
    let canonical = if target.as_os_str().is_empty() {
        PathBuf::new()
    } else {
        root.canonicalize(target)?
    };
    for ancestor in canonical
        .ancestors()
        .filter(|path| !path.as_os_str().is_empty() && *path != Path::new("."))
    {
        match root.symlink_metadata(ancestor.join(".git")) {
            Ok(_) => {
                return Err(RuntimeError::Denied(
                    "Register the nested Git checkout as its own workspace".to_owned(),
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    let mut scope = PathBuf::new();
    let mut result = vec![read_instruction(files, &scope)];
    for segment in target
        .components()
        .filter_map(|segment| match segment {
            std::path::Component::Normal(name) => Some(name),
            _ => None,
        })
        .take(MAX_AGENT_SCOPES - 1)
    {
        scope.push(segment);
        result.push(read_instruction(files, &scope));
    }
    Ok(result)
}

fn read_instruction(files: &WorkspaceFiles, scope: &Path) -> Instruction {
    let path = scope.join("AGENTS.md");
    let mut finding = Instruction {
        path: path.to_string_lossy().replace('\\', "/"),
        scope_path: if scope.as_os_str().is_empty() {
            ".".to_owned()
        } else {
            scope.to_string_lossy().replace('\\', "/")
        },
        status: "unreadable",
        bytes: 0,
        freshness: None,
        content: None,
    };
    if let Err(error) = files.directory().symlink_metadata(&path) {
        if error.kind() == io::ErrorKind::NotFound {
            finding.status = "missing";
        }
        return finding;
    }
    let Ok(file) = files.open_regular_file(&path) else {
        return finding;
    };
    let Ok(metadata) = file.metadata() else {
        return finding;
    };
    finding.bytes = metadata.len();
    let mut bytes = Vec::new();
    if file
        .take(MAX_INSTRUCTION_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return finding;
    }
    let truncated =
        finding.bytes > MAX_INSTRUCTION_BYTES || bytes.len() as u64 > MAX_INSTRUCTION_BYTES;
    bytes.truncate(MAX_INSTRUCTION_BYTES as usize);
    if let Err(error) = std::str::from_utf8(&bytes) {
        if !truncated || error.error_len().is_some() {
            return finding;
        }
        bytes.truncate(error.valid_up_to());
    }
    finding.status = if truncated { "truncated" } else { "loaded" };
    finding.freshness = Some(hex::encode(Sha256::digest(&bytes)));
    finding.content = String::from_utf8(bytes).ok();
    finding
}

fn optional_text(files: &WorkspaceFiles, path: &str) -> Result<Option<String>> {
    match files.read(FileRead {
        path: Path::new(path).to_owned(),
        start_line: None,
        end_line: None,
    }) {
        Ok(file) => Ok(Some(file.content)),
        Err(RuntimeError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn validate_project(policy: &ProjectPolicy) -> Result<()> {
    let valid_command = |text: &str, maximum| {
        !text.trim().is_empty() && text.encode_utf16().count() <= maximum && !text.contains('\0')
    };
    if policy.profile == Some(Preset::Custom)
        || policy.commands.iter().any(|(key, text)| {
            !matches!(
                key.as_str(),
                "dev" | "test" | "lint" | "typecheck" | "build"
            ) || !valid_command(text, 4096)
        })
        || policy
            .architecture
            .as_ref()
            .is_some_and(|value| !valid_command(&value.check_command, 2048))
        || policy.required_platforms.len() > 3
        || policy
            .required_platforms
            .iter()
            .any(|platform| !matches!(platform.as_str(), "win32" | "darwin" | "linux"))
    {
        return Err(invalid_project());
    }
    Ok(())
}

fn invalid_project() -> RuntimeError {
    RuntimeError::Input("Invalid project Engineering Harness policy".to_owned())
}

fn classify_objective(objective: &str) -> TaskScope {
    let text = objective.to_lowercase();
    let contains_word = |options: &[&str]| {
        text.split(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
            .any(|word| options.contains(&word))
    };
    if contains_word(&[
        "code",
        "coding",
        "bug",
        "fix",
        "implement",
        "refactor",
        "api",
        "sdk",
        "database",
        "schema",
        "auth",
        "test",
        "lint",
        "typecheck",
        "compile",
        "build",
        "deploy",
        "release",
        "package",
        "dependency",
        "function",
        "class",
        "module",
        "repository",
        "repo",
        "css",
        "frontend",
        "backend",
        "migration",
        "commit",
        "commits",
        "diff",
        "readme",
        "docs",
        "markdown",
        "harness",
        "mcp",
        "scheduler",
        "ci",
    ]) || [
        "pull request",
        "โค้ด",
        "โปรแกรม",
        "บั๊ก",
        "ฐานข้อมูล",
        "ทดสอบ",
        "รีแฟคเตอร์",
        "รีแฟกเตอร์",
        "แก้บัค",
        "แก้โค้ด",
        "เอกสารโปรเจกต์",
        "ดีพลอย",
        "คอมมิต",
    ]
    .iter()
    .any(|pattern| text.contains(pattern))
    {
        return TaskScope::Coding;
    }
    if contains_word(&[
        "email",
        "invoice",
        "restaurant",
        "weather",
        "flight",
        "translate",
        "translation",
        "image",
        "photo",
        "recipe",
    ]) || [
        "อีเมล",
        "ใบเสนอราคา",
        "ร้านอาหาร",
        "อากาศ",
        "เที่ยวบิน",
        "แปล",
        "รูปภาพ",
        "อาหาร",
    ]
    .iter()
    .any(|pattern| text.contains(pattern))
    {
        return TaskScope::NonCode;
    }
    TaskScope::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;
    use std::fs;

    #[test]
    fn disabled_and_non_coding_tasks_skip_the_workspace_scan() -> Result<()> {
        let project = tempfile::tempdir()?;
        fs::create_dir(project.path().join(".lnwjud"))?;
        fs::write(
            project.path().join(PROJECT_PROFILE),
            b"intentionally malformed",
        )?;
        let data = tempfile::tempdir()?;
        let store = Store::open(data.path())?;
        let root = store.register_workspace(project.path())?;
        let files = WorkspaceFiles::open(root)?;
        let off = prepare(&store, &files, "Fix schema migration")?;
        assert!(!off.enabled);
        assert!(off.manifests.is_empty());

        let settings = GlobalSettings {
            enabled: true,
            ..GlobalSettings::default()
        };
        let settings = serde_json::to_string(&settings).expect("serialize settings");
        store.connection()?.execute(
            "INSERT INTO settings VALUES (?1, ?2)",
            (GLOBAL_SETTINGS, settings),
        )?;
        let non_coding = prepare(&store, &files, "แปลรูปภาพ")?;
        assert!(!non_coding.enabled);
        assert_eq!(non_coding.task_scope, TaskScope::NonCode);
        assert!(prepare(&store, &files, "ทดสอบโค้ด").is_err());
        Ok(())
    }

    #[test]
    fn workspace_override_and_project_policy_apply_to_the_requested_project() -> Result<()> {
        let project = tempfile::tempdir()?;
        fs::create_dir(project.path().join(".lnwjud"))?;
        fs::write(project.path().join(PROJECT_PROFILE), br#"{"engineering":{"profile":"strict","requiredPlatforms":["win32","linux","darwin"],"commands":{"test":"cargo test --locked"}}}"#)?;
        fs::write(project.path().join("Cargo.toml"), b"[workspace]\n")?;
        let data = tempfile::tempdir()?;
        let store = Store::open(data.path())?;
        let root = store.register_workspace(project.path())?;
        let patch = json!({ &root.id: { "mode": "on", "profile": "senior" } }).to_string();
        store.connection()?.execute(
            "INSERT INTO settings VALUES (?1, ?2)",
            (WORKSPACE_SETTINGS, patch),
        )?;
        let files = WorkspaceFiles::open(root)?;
        let before = prepare(&store, &files, "Run tests and build package")?;
        assert!(before.enabled);
        assert_eq!(before.manifests, ["Cargo.toml"]);
        assert_eq!(before.profile, Preset::Strict);
        assert!(matches!(before.source, PolicySource::Workspace));

        fs::write(
            project.path().join("Cargo.toml"),
            b"[workspace]\nresolver = \"3\"\n",
        )?;
        let after = prepare(&store, &files, "Run tests and build package")?;
        assert_ne!(before.policy_digest, after.policy_digest);
        fs::write(
            project.path().join(PROJECT_PROFILE),
            br#"{"engineering":{"mode":"off"}}"#,
        )?;
        let opted_out = prepare(&store, &files, "Run tests and build package")?;
        assert!(!opted_out.enabled);
        assert!(matches!(opted_out.source, PolicySource::Project));
        Ok(())
    }

    #[test]
    fn scoped_instructions_select_codegraph_and_bind_the_validation_plan() -> Result<()> {
        let project = tempfile::tempdir()?;
        fs::create_dir(project.path().join("src"))?;
        fs::create_dir(project.path().join(".codegraph"))?;
        fs::write(project.path().join("Cargo.toml"), b"[workspace]\n")?;
        fs::write(project.path().join("AGENTS.md"), b"Use CodeGraph first.\n")?;
        fs::write(project.path().join("src/AGENTS.md"), "ทดสอบการโหลดซ้ำ\n")?;
        let data = tempfile::tempdir()?;
        let store = Store::open(data.path())?;
        let workspace = store.register_workspace(project.path())?;
        let settings = GlobalSettings {
            enabled: true,
            ..GlobalSettings::default()
        };
        store.connection()?.execute(
            "INSERT INTO settings VALUES (?1, ?2)",
            (GLOBAL_SETTINGS, serde_json::to_string(&settings).unwrap()),
        )?;
        let files = WorkspaceFiles::open(workspace)?;
        let request = || PrepareTask {
            workspace_id: files.workspace().id.clone(),
            objective: "Fix a storage regression on Windows and Linux, do not push".to_owned(),
            scoped_path: Some(PathBuf::from("src/new.rs")),
        };
        let prepared = prepare_task(&store, &files, request())?;
        assert_eq!(
            prepared["assessment"]["instructions"][1]["content"],
            "ทดสอบการโหลดซ้ำ\n"
        );
        assert_eq!(
            prepared["workflow"]["selectedCodeIntelligence"],
            "codegraph"
        );
        assert_eq!(prepared["workflow"]["deliveryScope"], "local");
        assert_eq!(prepared["workflow"]["riskTier"], "high");
        let gates = prepared["workflow"]["gates"].as_array().unwrap();
        assert!(
            gates
                .iter()
                .any(|gate| gate["id"] == "cross_platform" && gate["status"] == "pending")
        );
        fs::write(project.path().join("src/AGENTS.md"), "ทดสอบข้ามแพลตฟอร์ม\n")?;
        let current = prepare_task(&store, &files, request())?;
        assert_ne!(
            current["policy"]["policyDigest"],
            prepared["policy"]["policyDigest"]
        );
        fs::create_dir(project.path().join("src/.git"))?;
        assert!(matches!(
            prepare_task(&store, &files, request()),
            Err(RuntimeError::Denied(_))
        ));
        Ok(())
    }

    #[test]
    fn engineering_tasks_preserve_prepared_plan_on_resume() -> Result<()> {
        let project = tempfile::tempdir()?;
        git2::Repository::init(project.path())
            .expect("create an engineering verification repository");
        fs::write(project.path().join("Cargo.toml"), b"[workspace]\n")?;
        let data = tempfile::tempdir()?;
        let store = Store::open(data.path())?;
        let workspace = store.register_workspace(project.path())?;
        let settings = GlobalSettings {
            enabled: true,
            ..GlobalSettings::default()
        };
        store.connection()?.execute(
            "INSERT INTO settings VALUES (?1, ?2)",
            (GLOBAL_SETTINGS, serde_json::to_string(&settings).unwrap()),
        )?;
        let files = WorkspaceFiles::open(workspace)?;
        let start = || StartTask {
            workspace_id: files.workspace().id.clone(),
            goal_key: "engineering-fixture".to_owned(),
            objective: "Refactor code that opens the database".to_owned(),
            scoped_path: None,
            adopt_legacy_revision: None,
            refresh_policy_revision: None,
            scheduled_continuation: None,
        };
        let started = start_task(&store, &files, "fixture", start())?;
        assert_eq!(started["acquired"], true);
        assert_eq!(started["engineering"]["nativePolicyVersion"], 1);
        let goal_id = started["goalId"].as_str().unwrap();
        let input = || TaskStatus {
            goal_id: goal_id.to_owned(),
        };
        let status = task_status(&store, &files, "fixture", input())?;
        assert_eq!(status["deliveryBoundary"], "checks_pending");
        assert_eq!(status["policyChanged"], false);
        assert!(
            status["unresolvedGateIds"]
                .as_array()
                .unwrap()
                .contains(&json!("restart_persistence"))
        );
        let finish = serde_json::from_value(json!({
            "goalId": goal_id, "expectedRevision": 0,
            "status": "completed", "summary": "Unverified completion",
        }))
        .unwrap();
        assert!(matches!(
            store.finish_goal(&files.workspace().id, "fixture", finish),
            Err(RuntimeError::Conflict(_))
        ));
        let observe = || InspectDiff {
            goal_id: goal_id.to_owned(),
            expected_revision: 0,
            expected_user_intent_revision: None,
        };
        let evidence = inspect_diff(&store, &files, "fixture", observe())?;
        assert_eq!(evidence["evidence"]["source"], "host_observed");
        assert_eq!(evidence["revision"], 1);
        assert!(matches!(
            inspect_diff(&store, &files, "fixture", observe()),
            Err(RuntimeError::Conflict(_))
        ));
        let after = task_status(&store, &files, "fixture", input())?;
        assert!(
            !after["unresolvedGateIds"]
                .as_array()
                .unwrap()
                .contains(&json!("diff"))
        );
        assert_eq!(
            start_task(&store, &files, "fixture", start())?["acquired"],
            true
        );
        let mut scheduled = start();
        scheduled.scheduled_continuation = Some(crate::goals::Scheduling::Auto);
        let resumed = start_task(&store, &files, "fixture", scheduled)?;
        assert_eq!(resumed["goalId"], goal_id);
        let prepared = store.prepare_scheduled_continuation(
            &files.workspace().id,
            "fixture",
            serde_json::from_value(json!({
                "goalId": goal_id, "expectedRevision": resumed["revision"],
                "currentPhase": "validation", "summary": "Existing Goal",
                "nextAction": "Resume validation"
            }))
            .unwrap(),
        )?;
        let continuation = prepared["continuation"]["continuationId"].as_str().unwrap();
        fs::write(
            project.path().join("AGENTS.md"),
            "Check the transaction first.\n",
        )?;
        let changed = task_status(&store, &files, "fixture", input())?;
        assert_eq!(changed["policyChanged"], true);
        let mut refresh = start();
        refresh.refresh_policy_revision = changed["policyRefreshRevision"].as_i64();
        assert!(refresh.refresh_policy_revision.is_some());
        let refreshed = start_task(&store, &files, "fixture", refresh)?;
        assert_eq!(refreshed["goalId"], goal_id);
        assert_eq!(
            refreshed["revision"].as_i64(),
            changed["revision"].as_i64().map(|n| n + 1)
        );
        let current = task_status(&store, &files, "fixture", input())?;
        assert_eq!(current["policyChanged"], false);
        assert!(
            current["unresolvedGateIds"]
                .as_array()
                .unwrap()
                .contains(&json!("diff"))
        );
        assert_eq!(
            store.connection()?.query_row(
                "SELECT COUNT(*) FROM goal_scheduled_continuations WHERE id=?1 AND goal_id=?2",
                params![continuation, goal_id],
                |row| row.get::<_, i64>(0),
            )?,
            1
        );
        assert_eq!(
            store.connection()?.query_row(
                "SELECT COUNT(*) FROM native_engineering_policy_history WHERE goal_id=?1",
                [goal_id],
                |row| row.get::<_, i64>(0),
            )?,
            1
        );
        Ok(())
    }

    #[test]
    fn mixed_documentation_and_implementation_preserve_behavioral_checks_and_delivery_intent()
    -> Result<()> {
        let project = tempfile::tempdir()?;
        fs::write(project.path().join("Cargo.toml"), b"[workspace]\n")?;
        let data = tempfile::tempdir()?;
        let store = Store::open(data.path())?;
        let workspace = store.register_workspace(project.path())?;
        let settings = GlobalSettings {
            enabled: true,
            ..GlobalSettings::default()
        };
        store.connection()?.execute(
            "INSERT INTO settings VALUES (?1, ?2)",
            (GLOBAL_SETTINGS, serde_json::to_string(&settings).unwrap()),
        )?;
        let files = WorkspaceFiles::open(workspace)?;
        let workflow = |objective: &str| -> Result<Value> {
            Ok(prepare_task(
                &store,
                &files,
                PrepareTask {
                    workspace_id: files.workspace().id.clone(),
                    objective: objective.to_owned(),
                    scoped_path: None,
                },
            )?["workflow"]
                .clone())
        };
        let mixed = workflow("Fix OAuth callback and update README release notes")?;
        assert_eq!(mixed["primaryTaskKind"], "bugfix");
        assert_eq!(mixed["deliveryScope"], "local");
        assert_eq!(mixed["riskTier"], "high");
        let required = |value: &Value, id: &str| {
            value["gates"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gate| gate["id"] == id && gate["applicability"] == "required")
        };
        assert!(required(&mixed, "focused_validation"));
        assert!(required(&mixed, "security_review"));
        let typo = workflow("Fix typo in README")?;
        assert_eq!(typo["primaryTaskKind"], "docs");
        assert_eq!(typo["riskTier"], "low");
        assert!(!required(&typo, "focused_validation"));
        let delivery = workflow("Fix OAuth callback and release v6.0.7")?;
        assert_eq!(delivery["deliveryScope"], "release");
        assert!(required(&delivery, "focused_validation"));
        assert!(required(&delivery, "exact_sha_ci"));
        assert!(
            delivery["workflow"]
                .as_array()
                .unwrap()
                .iter()
                .any(|step| step["id"] == "implement")
        );
        assert!(
            delivery["workflow"]
                .as_array()
                .unwrap()
                .iter()
                .any(|step| step["id"] == "deliver")
        );
        Ok(())
    }
}
