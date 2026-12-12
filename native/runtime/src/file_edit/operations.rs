//! Bounded multi-file writes and recoverable moves. Each approved request
//! binds the session, every selected path and the before/after hashes.
use super::*;
use crate::{
    files,
    mcp::{ToolContract, decode_tool, schema_tool},
};
use serde_json::{Map, Value, json};

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Preflight {
    workspace_id: Option<String>,
    path: PathBuf,
    user_confirmed: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Transfer {
    workspace_id: Option<String>,
    source_path: PathBuf,
    destination_path: PathBuf,
    approval_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Patch {
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 12))]
    files: Vec<Replacement>,
    approval_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Replacement {
    path: PathBuf,
    content: String,
    expected_sha256: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Remove {
    workspace_id: Option<String>,
    path: PathBuf,
    user_confirmed: bool,
    expected_sha256: Option<String>,
    approval_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Restore {
    workspace_id: Option<String>,
    recovery_id: String,
    user_confirmed: bool,
    approval_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Listing {
    workspace_id: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WriteStatus {
    workspace_id: Option<String>,
    operation_id: String,
}

pub(crate) fn tools() -> [ToolContract; 9] {
    [
        schema_tool::<Preflight>(
            "workspace_path_preflight",
            "Resolve a path within this project and check type, size, protection and parent availability.",
        ),
        schema_tool::<WriteStatus>(
            "write_file_status",
            "Read this connection's audited write outcome using its operationId.",
        ),
        schema_tool::<Patch>(
            "apply_patch",
            "Preflight up to twelve UTF-8 replacements. Approve the exact set once. Each file is committed individually with a checkpoint.",
        ),
        schema_tool::<Transfer>(
            "copy_file",
            "Copy a bounded UTF-8 workspace file without overwriting the destination.",
        ),
        schema_tool::<Transfer>(
            "move_file",
            "Move a UTF-8 workspace file to an unused path with an encrypted recovery copy.",
        ),
        schema_tool::<Remove>(
            "delete_file",
            "Remove one confirmed UTF-8 file with an encrypted recovery checkpoint. Never deletes directories.",
        ),
        schema_tool::<Listing>(
            "list_recovery_items",
            "List recent retained deletion snapshots for this project.",
        ),
        schema_tool::<Restore>(
            "restore_deleted_file",
            "Restore a confirmed encrypted deletion snapshot only if the original path is vacant.",
        ),
        schema_tool::<Listing>(
            "recovery_status",
            "Check retained recovery copies for integrity and conflicting destination paths.",
        ),
    ]
}

pub(crate) fn handles(name: &str) -> bool {
    matches!(
        name,
        "workspace_path_preflight"
            | "write_file_status"
            | "apply_patch"
            | "copy_file"
            | "move_file"
            | "delete_file"
            | "restore_deleted_file"
            | "list_recovery_items"
            | "recovery_status"
    )
}

pub(crate) fn modifies(name: &str) -> bool {
    matches!(
        name,
        "apply_patch" | "copy_file" | "move_file" | "delete_file" | "restore_deleted_file"
    )
}

fn input(message: &str) -> RuntimeError {
    RuntimeError::Input(message.into())
}

pub(crate) fn path_in_project(files: &WorkspaceFiles, path: &Path) -> Result<PathBuf> {
    let path = files.scoped_path(path)?;
    if files::secret_path(path)
        || path
            .components()
            .any(|part| part.as_os_str().eq_ignore_ascii_case(".git"))
    {
        return Err(files::secret_access_denied());
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        if files.canonical_read_path(parent)? != parent {
            return Err(files::read_path_denied());
        }
    }
    Ok(path.to_owned())
}

fn state(files: &WorkspaceFiles, path: &Path) -> Result<Option<ObservedFile>> {
    let (dir, leaf) = location(files, path)?;
    let observed = current(&dir, leaf)?;
    if observed
        .as_ref()
        .is_some_and(|f| files::contains_credentials(&f.data))
    {
        return Err(files::secret_access_denied());
    }
    Ok(observed)
}

fn location<'a>(files: &WorkspaceFiles, path: &'a Path) -> Result<(Dir, &'a Path)> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let dir = files.directory().open_dir(parent)?;
    Ok((
        dir,
        Path::new(
            path.file_name()
                .ok_or_else(|| input("Expected a filename"))?,
        ),
    ))
}

fn snapshot(files: &WorkspaceFiles, path: &Path) -> Result<ObservedFile> {
    state(files, path)?.ok_or_else(|| RuntimeError::NotFound("Source file not found".into()))
}

fn check_expected(expected: Option<&str>, before: Option<&str>) -> Result<()> {
    if let Some(expected) = expected
        && !before.is_some_and(|sha| sha.eq_ignore_ascii_case(expected))
    {
        return Err(RuntimeError::Conflict(
            "Workspace file changed before approval".into(),
        ));
    }
    Ok(())
}

pub(crate) fn destination_free(files: &WorkspaceFiles, path: &Path) -> Result<()> {
    if state(files, path)?.is_some() {
        return Err(RuntimeError::Conflict("Destination already exists".into()));
    }
    Ok(())
}

/// Publish a prepared binary document atomically, never replacing an existing file.
pub(crate) fn publish_document(files: &WorkspaceFiles, path: &Path, bytes: &[u8]) -> Result<()> {
    let relative = path_in_project(files, path)?;
    let (directory, leaf) = location(files, &relative)?;
    let name = PathBuf::from(format!(".lnwjud-document-{}.tmp", Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    let mut output = directory.open_with(&name, &options)?;
    let temporary = Temporary {
        directory: &directory,
        path: name,
    };
    output.write_all(bytes)?;
    output.sync_all()?;
    drop(output);
    directory.hard_link(&temporary.path, &directory, leaf)?;
    Ok(())
}

fn remove(
    store: &Store,
    files: &WorkspaceFiles,
    path: &Path,
    before: &ObservedFile,
) -> Result<Uuid> {
    let checkpoint = file_checkpoints::stage(
        store,
        &files.workspace().id,
        path,
        &before.data,
        &before.sha256,
        file_checkpoints::REMOVED,
    )?;
    let (dir, leaf) = location(files, path)?;
    if current(&dir, leaf)?.is_none_or(|item| item.sha256 != before.sha256) {
        return Err(RuntimeError::Conflict(
            "Source changed before removal".into(),
        ));
    }
    dir.remove_file(leaf)?;
    Ok(checkpoint.retain())
}

fn preflight(files: &WorkspaceFiles, requested: PathBuf) -> Result<Value> {
    let path = files.read_input_path(&requested, true)?;
    if files::secret_path(&path) {
        return Err(files::secret_access_denied());
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    files.canonical_read_path(parent)?;
    let (kind, size, readonly) = match files.directory().symlink_metadata(&path) {
        Ok(info) => {
            files.canonical_read_path(&path)?;
            let kind = if info.is_dir() {
                "directory"
            } else if info.is_file() {
                "file"
            } else {
                "other"
            };
            (
                kind,
                info.is_file().then(|| info.len()),
                Some(info.permissions().readonly()),
            )
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => ("missing", None, None),
        Err(e) => return Err(files::read_io_error(e)),
    };
    Ok(
        json!({"workspaceId":files.workspace().id,"path":path,"kind":kind,"exists":kind!="missing","parentAvailable":true,
        "bytes":size,"readOnly":readonly,"protected":protected_path(&path.to_string_lossy()),"sideEffectsStarted":false}),
    )
}

fn validate_workspace(files: &WorkspaceFiles, workspace: Option<&str>) -> Result<()> {
    if workspace.is_some_and(|id| id != files.workspace().id) {
        return Err(files::read_path_denied());
    }
    Ok(())
}

pub(crate) fn invoke(
    store: &Store,
    files: &WorkspaceFiles,
    actor: &str,
    session: &str,
    name: &str,
    args: Map<String, Value>,
) -> Result<Value> {
    let workspace = &files.workspace().id;
    let check = |workspace: &Option<String>| validate_workspace(files, workspace.as_deref());
    let mut writes = Vec::<Replacement>::new();
    let mut deletion = None;
    let mut source = None;
    let mut recovery = None;
    let approval = match name {
        "workspace_path_preflight" => {
            let req: Preflight = decode_tool(name, args)?;
            check(&req.workspace_id)?;
            let _ = req.user_confirmed;
            return preflight(files, req.path);
        }
        "write_file_status" => {
            let req: WriteStatus = decode_tool(name, args)?;
            check(&req.workspace_id)?;
            let id = Uuid::parse_str(&req.operation_id)
                .map_err(|_| input("Invalid write operationId"))?
                .to_string();
            let db = store.connection()?;
            let status=db.query_row(
                "SELECT result_code,timestamp FROM native_audit_events WHERE workspace_id=?1 AND action='mcp_tool:write_file'
                 AND json_extract(metadata_json,'$.sessionId')=?2 AND json_extract(metadata_json,'$.callId')=?3
                 ORDER BY result_code IS NULL, timestamp DESC LIMIT 1",params![workspace,session,id],
                |r| Ok((r.get::<_,Option<String>>(0)?, r.get::<_,String>(1)?))
            ).optional()?.ok_or_else(||RuntimeError::NotFound("Write operation not found for this session".into()))?;
            return Ok(
                json!({"operationId":id,"resultCode":status.0,"timestamp":status.1,"terminal":status.0.is_some()}),
            );
        }
        "list_recovery_items" | "recovery_status" => {
            let req: Listing = decode_tool(name, args)?;
            check(&req.workspace_id)?;
            let mut listing = file_checkpoints::recovery_items(store, workspace, req.limit)?;
            if name == "recovery_status" {
                for item in listing["items"]
                    .as_array_mut()
                    .ok_or(RuntimeError::Unavailable)?
                {
                    let id = item["recoveryId"]
                        .as_str()
                        .ok_or(RuntimeError::Unavailable)?;
                    let condition = match file_checkpoints::recover(store, workspace, id) {
                        Ok((header, _)) => match path_in_project(files, &header.path)
                            .and_then(|p| destination_free(files, &p))
                        {
                            Ok(()) => "restorable",
                            Err(RuntimeError::Conflict(_)) => "occupied",
                            Err(_) => "inaccessible",
                        },
                        Err(_) => "damaged",
                    };
                    item["status"] = json!(condition);
                }
            }
            return Ok(listing);
        }
        "copy_file" | "move_file" => {
            let req: Transfer = decode_tool(name, args)?;
            check(&req.workspace_id)?;
            let from = path_in_project(files, &req.source_path)?;
            let to = path_in_project(files, &req.destination_path)?;
            destination_free(files, &to)?;
            let previous = snapshot(files, &from)?;
            let content =
                String::from_utf8(previous.data.clone()).map_err(|_| input("Expected UTF-8"))?;
            source = Some(json!({"path":from,"sha256":previous.sha256}));
            writes.push(Replacement {
                path: to,
                content,
                expected_sha256: None,
            });
            if name == "move_file" {
                deletion = Some((from, previous));
            }
            req.approval_id
        }
        "apply_patch" => {
            let req: Patch = decode_tool(name, args)?;
            check(&req.workspace_id)?;
            if !(1..=12).contains(&req.files.len())
                || req
                    .files
                    .iter()
                    .map(|item| item.content.len())
                    .sum::<usize>()
                    > MAX_BYTES
            {
                return Err(input("Choose 1-12 files totalling at most 2 MiB"));
            }
            let mut paths = std::collections::BTreeSet::new();
            for mut item in req.files {
                item.path = path_in_project(files, &item.path)?;
                if !paths.insert(
                    item.path
                        .to_string_lossy()
                        .replace('\\', "/")
                        .to_lowercase(),
                ) || item.content.contains('\0')
                    || files::contains_credentials(item.content.as_bytes())
                {
                    return Err(input("Choose distinct non-sensitive UTF-8 files"));
                }
                let observed = state(files, &item.path)?.map(|v| v.sha256);
                check_expected(item.expected_sha256.as_deref(), observed.as_deref())?;
                item.expected_sha256 = observed;
                writes.push(item);
            }
            req.approval_id
        }
        "delete_file" => {
            let req: Remove = decode_tool(name, args)?;
            check(&req.workspace_id)?;
            if !req.user_confirmed {
                return Err(input("Confirm deletion first"));
            }
            let path = path_in_project(files, &req.path)?;
            let previous = snapshot(files, &path)?;
            check_expected(req.expected_sha256.as_deref(), Some(&previous.sha256))?;
            deletion = Some((path, previous));
            req.approval_id
        }
        "restore_deleted_file" => {
            let req: Restore = decode_tool(name, args)?;
            check(&req.workspace_id)?;
            if !req.user_confirmed {
                return Err(input("Confirm restoration first"));
            }
            let (header, content) = file_checkpoints::recover(store, workspace, &req.recovery_id)?;
            if header.replacement_sha256 != file_checkpoints::REMOVED {
                return Err(input("Expected a deletion recovery ID"));
            }
            let path = path_in_project(files, &header.path)?;
            destination_free(files, &path)?;
            writes.push(Replacement {
                path,
                content,
                expected_sha256: None,
            });
            recovery = Some(req.recovery_id);
            req.approval_id
        }
        _ => return Err(input("Unknown file operation")),
    };
    if !crate::store::full_bypass_enabled(&*store.connection()?, actor)? {
        let changes:Vec<_>=writes.iter().map(|item|json!({"path":item.path,"before":item.expected_sha256,"after":hex::encode(Sha256::digest(item.content.as_bytes()))})).collect();
        let removed = deletion
            .as_ref()
            .map(|(path, previous)| json!({"path":path,"before":previous.sha256}));
        let binding = json!([session, name, changes, removed, source, recovery]);
        let digest = hex::encode(Sha256::digest(binding.to_string().as_bytes()));
        let targets = writes
            .iter()
            .map(|item| item.path.display().to_string())
            .chain(
                deletion
                    .iter()
                    .map(|(path, _)| format!("remove {}", path.display())),
            )
            .collect::<Vec<_>>()
            .join(", ");
        authorize_action(
            store,
            workspace,
            actor,
            name,
            &targets,
            &digest,
            approval.as_deref(),
        )?;
    }
    let mut written = Vec::new();
    for item in writes {
        let result = write_checked(
            store,
            files,
            actor,
            WriteFile {
                workspace_id: Some(workspace.clone()),
                path: item.path,
                content: item.content,
                expected_sha256: item.expected_sha256,
                approval_id: None,
                _user_confirmed: false,
                require_approval: false,
            },
            WriteAuthority::ApprovedSet,
        );
        match result {
            Ok(value) => written.push(value),
            Err(e) if written.is_empty() => return Err(e),
            Err(e) => {
                return Err(RuntimeError::Conflict(format!(
                    "{} file(s) saved before {}. Inspect list_checkpoints before retrying.",
                    written.len(),
                    e.code()
                )));
            }
        }
    }
    let recovery_id = match deletion {
        Some((path, previous)) => Some(remove(store, files, &path, &previous).map_err(|e| {
            if name == "move_file" {
                RuntimeError::Conflict(format!(
                    "Destination copied, source removal failed ({}). Inspect both paths.",
                    e.code()
                ))
            } else {
                e
            }
        })?),
        None => None,
    };
    Ok(json!({"status":"completed","files":written,"recoveryId":recovery_id,"source":source}))
}
