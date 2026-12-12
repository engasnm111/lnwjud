//! Register a subproject without granting it MCP access or changing the selection.
use super::{McpHost, ToolContract, decode_tool, policy::Permission, schema_tool, workspace_files};
use crate::{Result, RuntimeError, file_edit, store};
use rusqlite::TransactionBehavior;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Register {
    workspace_id: Option<String>,
    parent_workspace_id: Option<String>,
    path: PathBuf,
    approval_id: Option<String>,
}

pub(super) fn tools() -> [ToolContract; 1] {
    [schema_tool::<Register>(
        "workspace_register",
        "Register an existing subdirectory of the active project after approval. Accepts a relative or absolute path. Does not select it or enable access.",
    )]
}
pub(super) fn permission(name: &str) -> Option<Permission> {
    (name == "workspace_register").then_some(Permission::Write)
}

pub(super) fn invoke(host: &McpHost, name: &str, args: Map<String, Value>) -> Result<Value> {
    let request: Register = decode_tool(name, args)?;
    host.check_workspace(request.workspace_id.as_deref())?;
    host.check_workspace(request.parent_workspace_id.as_deref())?;
    let files = &host.files;
    let project = files.workspace();
    let relative = files.read_input_path(&request.path, false)?;
    let canonical = files.canonical_read_path(&relative)?;
    let target = project.real_root_path.join(&canonical);
    if canonical != relative
        || canonical.as_os_str().is_empty()
        || !store::is_project_path(&target, host.store.profile_dir())
        || !files.directory().metadata(&canonical)?.is_dir()
    {
        return Err(RuntimeError::Denied(
            "Choose an existing subproject without links".into(),
        ));
    }
    let path = target
        .to_str()
        .ok_or_else(|| RuntimeError::Input("Invalid project path".into()))?;
    if !store::full_bypass_enabled(&*host.store.connection()?, host.actor)? {
        let digest = hex::encode(Sha256::digest(path.as_bytes()));
        file_edit::authorize_action(
            &host.store,
            &project.id,
            host.actor,
            name,
            path,
            &digest,
            request.approval_id.as_deref(),
        )?;
    }
    // Persist the already checked location. Never register a link destination
    // returned by a second unguarded path lookup after approval.
    let mut db = host.store.connection()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !store::same_workspace_path(&dunce::canonicalize(&target)?, &target)
        || !files.directory().metadata(&canonical)?.is_dir()
    {
        return Err(RuntimeError::Conflict("Project directory changed".into()));
    }
    let registration = store::register_workspace_from(&tx, &target, &target)?;
    if registration.archived_at.is_some() {
        return Err(RuntimeError::Conflict(
            "Restore the archived project in Desktop first".into(),
        ));
    }
    tx.commit()?;
    workspace_files::workspace_info(&registration.workspace)
}
