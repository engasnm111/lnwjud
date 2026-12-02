use serde_json::{Map, Value, json};

use crate::{Result, RuntimeError, profile_ipc::STDIO_ACTOR, store::setting_from};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Permission {
    Read,
    Write,
    Execute,
    Dangerous,
}

impl Permission {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Read => "READ",
            Self::Write => "WRITE",
            Self::Execute => "EXECUTE",
            Self::Dangerous => "DANGEROUS",
        }
    }

    const fn mutation_kind(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Execute => "execute",
            Self::Dangerous => "destructive",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Decision {
    Allow,
    Ask,
    Deny,
}

impl Decision {
    fn parse(value: Option<&Value>, default: Self) -> Self {
        match value.and_then(Value::as_str) {
            Some("ALLOW") => Self::Allow,
            Some("ASK") => Self::Ask,
            Some("DENY") => Self::Deny,
            _ => default,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Allow => "ALLOW",
            Self::Ask => "ASK",
            Self::Deny => "DENY",
        }
    }
}

const SAFE: [Decision; 4] = [
    Decision::Allow,
    Decision::Ask,
    Decision::Ask,
    Decision::Deny,
];
const BALANCED: [Decision; 4] = [
    Decision::Allow,
    Decision::Allow,
    Decision::Allow,
    Decision::Ask,
];
const FULL: [Decision; 4] = [Decision::Allow; 4];

pub(super) struct Policy {
    profile: &'static str,
    decisions: [Decision; 4],
    file_write_approval: bool,
    bypass: bool,
}

impl Policy {
    pub(super) fn read(database: &rusqlite::Connection, actor: &str) -> Result<Self> {
        let direct = actor == STDIO_ACTOR;
        let key = if direct {
            "stdio_permission_profile"
        } else {
            "permission_profile"
        };
        let bypass = crate::store::full_bypass_enabled(database, actor)?;
        let configured = setting_from(database, key)?;
        let (profile, decisions) = if bypass {
            ("full", FULL)
        } else {
            match configured.as_deref() {
                Some("full") => ("full", FULL),
                Some("balanced") => ("balanced", BALANCED),
                Some("safe") => ("safe", SAFE),
                Some("custom") => {
                    let saved = setting_from(database, "custom_permission_profile")?
                        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
                    let decisions = ["read", "write", "execute", "dangerous"].map(|field| {
                        let index = match field {
                            "read" => 0,
                            "write" => 1,
                            "execute" => 2,
                            _ => 3,
                        };
                        Decision::parse(
                            saved.as_ref().and_then(|value| value.get(field)),
                            SAFE[index],
                        )
                    });
                    ("custom", decisions)
                }
                None if direct => ("full", FULL),
                None => ("balanced", BALANCED),
                Some(_) => {
                    return Err(RuntimeError::Denied(
                        "The saved permission profile is invalid".to_owned(),
                    ));
                }
            }
        };
        Ok(Self {
            profile,
            decisions,
            file_write_approval: !bypass
                && !matches!(configured.as_deref(), Some("balanced" | "full")),
            bypass,
        })
    }

    fn decision(&self, permission: Permission) -> Decision {
        self.decisions[permission as usize]
    }

    pub(super) fn profile_decision(&self, permission: Permission) -> &'static str {
        self.decision(permission).label()
    }

    pub(super) fn admit(&self, name: &str, arguments: &Map<String, Value>) -> Result<()> {
        let permission = classification(name, arguments)
            .ok_or_else(|| RuntimeError::NotFound("Tool is not available".to_owned()))?;
        match self.decision(permission) {
            Decision::Allow => Ok(()),
            Decision::Ask if has_native_approval(name) => Ok(()),
            Decision::Ask => Err(RuntimeError::Denied(
                "The active permission profile requires host approval for this operation"
                    .to_owned(),
            )),
            Decision::Deny => Err(RuntimeError::Denied(
                "Denied by the active permission profile".to_owned(),
            )),
        }
    }

    pub(super) fn summary(&self) -> Value {
        let [read, write, execute, dangerous] = self.decisions.map(Decision::label);
        json!({
            "profile": self.profile,
            "defaults": {"READ": read, "WRITE": write, "EXECUTE": execute, "DANGEROUS": dangerous},
            "authorizationMode": if self.bypass { "full_bypass" } else { "standard" },
            "bypassApplicationAuthorization": self.bypass,
            "invocationGuard": "ready",
            "operatingSystemAndRemotePolicyRemain": true,
            "goalLeaseFenceRemains": true,
        })
    }

    pub(super) fn preview(
        &self,
        name: &str,
        arguments: &Map<String, Value>,
        available: bool,
        rolling_fence: bool,
    ) -> Value {
        let mut result = json!({
            "tool": name,
            "profile": self.profile,
            "authorizationMode": if self.bypass { "full_bypass" } else { "standard" },
            "hostApprovalRequired": false,
            "goalLeaseRequired": false,
            "sideEffectsStarted": false,
            "advisory": true,
        });
        let Some(permission) = classification(name, arguments).filter(|_| available) else {
            result["decision"] = json!("deny");
            result["reason"] = json!("Unknown or disabled MCP tool");
            return result;
        };
        let write = matches!(name, "write_file" | "edit_file" | "restore_checkpoint");
        let development_mutation = matches!(
            name,
            "shell"
                | "process_start"
                | "process_stop"
                | "project_test"
                | "project_build"
                | "project_lint"
                | "project_typecheck"
        ) || (name == "git"
            && !arguments
                .get("operation")
                .and_then(Value::as_str)
                .is_some_and(|op| op.trim().eq_ignore_ascii_case("status")));
        let goal_lease_required = (write || development_mutation) && rolling_fence;
        let protected = arguments
            .get("path")
            .and_then(Value::as_str)
            .is_some_and(crate::file_edit::protected_path);
        let decision = self.decision(permission);
        let approval = !self.bypass
            && (matches!(name, "restore_checkpoint" | "codex_run")
                || (write && (self.file_write_approval || protected))
                || decision == Decision::Ask);
        let (outcome, reason) = match decision {
            Decision::Deny => ("deny", "Denied by the active permission profile"),
            _ if goal_lease_required && !arguments.contains_key("goalLease") => (
                "deny",
                "This rolling scheduled goal requires the current goalLease proof before workspace mutation",
            ),
            _ if goal_lease_required => (
                "unknown",
                "The exact Goal lease is checked at mutation dispatch",
            ),
            Decision::Ask if !has_native_approval(name) => {
                ("deny", "Host approval is unavailable for this operation")
            }
            _ if approval => ("ask", "The host requires exact-action approval"),
            _ => (
                "allow",
                "The active permission profile allows this action class",
            ),
        };
        result["decision"] = json!(outcome);
        result["reason"] = json!(reason);
        result["hostApprovalRequired"] = json!(approval);
        result["goalLeaseRequired"] = json!(goal_lease_required);
        result["mutationKind"] = json!(permission.mutation_kind());
        result
    }
}

pub(super) fn starts_workspace_mutation(name: &str, arguments: &Map<String, Value>) -> bool {
    matches!(
        name,
        "write_file"
            | "edit_file"
            | "restore_checkpoint"
            | "shell"
            | "project_test"
            | "project_build"
            | "project_lint"
            | "project_typecheck"
            | "engineering_start_task"
            | "engineering_inspect_diff"
    ) || (name == "git"
        && !arguments
            .get("operation")
            .and_then(Value::as_str)
            .is_some_and(|operation| operation.trim().eq_ignore_ascii_case("status")))
}

fn has_native_approval(name: &str) -> bool {
    matches!(
        name,
        "write_file" | "edit_file" | "restore_checkpoint" | "codex_run"
    )
}

pub(super) fn classification(name: &str, arguments: &Map<String, Value>) -> Option<Permission> {
    use Permission::*;
    if name == "shell" {
        return Some(
            if crate::shell::dangerous(
                arguments
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            ) {
                Dangerous
            } else {
                Execute
            },
        );
    }
    if matches!(name, "process_list" | "process_status" | "process_logs") {
        return Some(Read);
    }
    if matches!(
        name,
        "process_start"
            | "process_stop"
            | "git"
            | "project_test"
            | "project_build"
            | "project_lint"
            | "project_typecheck"
    ) {
        return Some(Execute);
    }
    if super::discovery::handles(name)
        || super::git_tools::handles(name)
        || super::logs::handles(name)
    {
        return Some(Read);
    }
    Some(match name {
        "workspace_list"
        | "workspace_info"
        | "workspace_tree"
        | "git_status"
        | "git_diff"
        | "git_log"
        | "read_file"
        | "read_files"
        | "read_many_files"
        | "read_file_page"
        | "read_file_page_continue"
        | "list_checkpoints"
        | "search_files"
        | "search_text"
        | "engineering_prepare_task"
        | "engineering_get_status"
        | "get_goal"
        | "list_goals"
        | "get_scheduled_continuation"
        | "office_list_worksheets"
        | "wsl_status"
        | "codex_status"
        | "workspace_index_status"
        | "inspect_workbook"
        | "render_excel_preview"
        | "compare_workbook_layout"
        | "symbol_search"
        | "find_definition"
        | "find_references"
        | "find_implementations"
        | "call_hierarchy"
        | "type_search"
        | "repo_map"
        | "context_expand"
        | "dependency_context"
        | "workspace_context"
        | "workspace_context_continue"
        | "workspace_full_scan"
        | "workspace_full_scan_continue"
        | "workspace_snapshot"
        | "permission_profile"
        | "permission_check" => Read,
        "write_file"
        | "edit_file"
        | "restore_checkpoint"
        | "engineering_start_task"
        | "engineering_inspect_diff"
        | "run_goal"
        | "cancel_scheduled_continuation"
        | "prepare_scheduled_continuation"
        | "claim_scheduled_continuation"
        | "record_scheduled_continuation_receipt"
        | "checkpoint_goal"
        | "update_goal_acceptance"
        | "revise_goal_intent"
        | "finish_goal"
        | "workspace_index" => Write,
        "codex_run" | "browser_open_url" => Execute,
        _ => return None,
    })
}
