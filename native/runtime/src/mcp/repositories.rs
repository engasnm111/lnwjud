//! Repository imports and detached worktrees never accept Git option strings.
//! Every publication has a new project-relative destination and an exact owner.
use super::{
    McpHost, ToolContract, decode_tool, policy::Permission, schema_tool, workspace_files::read_tool,
};
use crate::{
    Result, RuntimeError, file_edit,
    store::{self, Store},
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
mod import;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Tree {
    workspace_id: String,
    worktree_path: String,
    #[serde(rename = "ref")]
    reference: Option<String>,
    dry_run: Option<bool>,
    user_confirmed: Option<bool>,
    approval_id: Option<String>,
}
pub(super) fn tools() -> [ToolContract; 5] {
    [
        schema_tool::<import::Start>(
            "git_clone_safe",
            "Import a public GitHub HTTPS repository at an exact 40-digit commit into a new child directory after approval. Use a fresh UUID requestId. Existing destinations are never replaced.",
        ),
        read_tool::<import::Handle>(
            "git_clone_status",
            "Read the status of an owned, commit-pinned import by taskId.",
        ),
        schema_tool::<import::Handle>(
            "git_clone_cancel",
            "Cancel a running import owned by this session. A partial directory is retained for inspection.",
        ),
        schema_tool::<Tree>(
            "git_worktree_spawn",
            "Preview a new detached Git worktree under .worktrees/<name>. Use dryRun=false and confirmation to create it at HEAD or an exact commit.",
        ),
        schema_tool::<Tree>(
            "git_worktree_remove",
            "Preview removal of an unchanged, clean detached worktree created by this session. Requires confirmation and approval. Never forces removal.",
        ),
    ]
}
pub(super) fn permission(name: &str) -> Option<Permission> {
    Some(match name {
        "git_clone_safe" | "git_clone_cancel" => Permission::Execute,
        "git_clone_status" => Permission::Read,
        "git_worktree_spawn" => Permission::Write,
        "git_worktree_remove" => Permission::Dangerous,
        _ => return None,
    })
}
pub(super) fn approved_action(name: &str) -> bool {
    matches!(
        name,
        "git_clone_safe" | "git_worktree_spawn" | "git_worktree_remove"
    )
}
fn digest(input: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(input.as_ref()))
}
fn owner(h: &McpHost) -> String {
    digest(
        json!([
            h.store.profile_dir(),
            h.files.workspace().id,
            h.actor,
            h.session_id()
        ])
        .to_string(),
    )
}
fn label(s: &str) -> bool {
    (1..=100).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && !s.ends_with('.')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}
fn oid(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn conflict() -> RuntimeError {
    RuntimeError::Conflict(
        "Git operation could not be verified. Existing or partially created files are retained."
            .into(),
    )
}
fn authorize(
    h: &McpHost,
    name: &str,
    target: &str,
    binding: &str,
    approval: Option<&str>,
) -> Result<()> {
    if !store::full_bypass_enabled(&*h.store.connection()?, h.actor)? {
        file_edit::authorize_action(
            &h.store,
            &h.files.workspace().id,
            h.actor,
            name,
            target,
            binding,
            approval,
        )?
    }
    Ok(())
}
fn git_command(dir: &Path) -> Result<Command> {
    let bin = crate::optional_tools::discover("git").ok_or(RuntimeError::Unavailable)?;
    let mut cmd = Command::new(bin);
    cmd.current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_clear();
    for key in [
        "PATH",
        "SystemRoot",
        "WINDIR",
        "TEMP",
        "TMP",
        "TMPDIR",
        "LANG",
    ] {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    let empty = if cfg!(windows) { "NUL" } else { "/dev/null" };
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", empty)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "https")
        .args([
            "-c",
            "credential.helper=",
            "-c",
            "http.followRedirects=false",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.symlinks=false",
            "-c",
            "submodule.recurse=false",
            "-c",
            &format!("core.hooksPath={empty}"),
        ]);
    Ok(cmd)
}
fn run(command: &mut Command, stop: &AtomicBool) -> Result<()> {
    #[cfg(windows)]
    let (mut child, _tree) = crate::windows_process_tree::spawn(command)?;
    #[cfg(unix)]
    let mut child = {
        use std::os::unix::process::CommandExt;
        command.process_group(0).spawn()?
    };
    let end = Instant::now() + Duration::from_secs(120);
    loop {
        if stop.load(Ordering::Acquire) || Instant::now() > end {
            #[cfg(unix)]
            if let Ok(id) = i32::try_from(child.id())
                && id > 1
            {
                // SAFETY: the unreaped child still owns its private process group.
                unsafe {
                    libc::kill(-id, libc::SIGKILL);
                }
            }
            let _ = child.kill();
            let _ = child.wait();
            return Err(conflict());
        }
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(conflict())
            };
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub(super) fn invoke(h: &McpHost, name: &str, args: Map<String, Value>) -> Result<Value> {
    match name {
        "git_clone_safe" => import::start(h, decode_tool(name, args)?),
        "git_clone_status" | "git_clone_cancel" => {
            import::inspect(h, decode_tool(name, args)?, name == "git_clone_cancel")
        }
        _ => tree(h, name, decode_tool(name, args)?),
    }
}

fn tree(h: &McpHost, name: &str, req: Tree) -> Result<Value> {
    h.check_workspace(Some(&req.workspace_id))?;
    let leaf = req
        .worktree_path
        .strip_prefix(".worktrees/")
        .filter(|s| label(s))
        .ok_or_else(|| RuntimeError::Input("Use .worktrees/<simple-name>".into()))?;
    let root = &h.files.workspace().real_root_path;
    let relative = h.files.scoped_path(Path::new(&req.worktree_path))?;
    let parent = root.join(".worktrees");
    let target = parent.join(leaf);
    let own = owner(h);
    let key = format!(
        "native_tree_{}",
        digest(json!([req.workspace_id, leaf]).to_string())
    );
    let parent_ok = || -> Result<()> {
        if parent.try_exists()? && (dunce::canonicalize(&parent)? != parent || !parent.is_dir()) {
            return Err(conflict());
        }
        Ok(())
    };
    parent_ok()?;
    if root.join(relative) != target || dunce::canonicalize(root)? != *root {
        return Err(conflict());
    }
    let repo = crate::git::repository(&h.files)?;
    if dunce::canonicalize(repo.path())? != root.join(".git") {
        return Err(conflict());
    }
    let remove = name == "git_worktree_remove";
    let commit = if remove {
        let saved = h
            .store
            .setting(&key)?
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .ok_or_else(conflict)?;
        if saved["owner"] != own || saved["path"] != json!(target) {
            return Err(RuntimeError::Denied(
                "This session does not own the worktree".into(),
            ));
        }
        let commit = saved["commit"].as_str().ok_or_else(conflict)?.to_owned();
        check_clean(&target, root, &commit)?;
        commit
    } else {
        if target.try_exists()? || h.store.setting(&key)?.is_some() {
            return Err(conflict());
        }
        let revision = req.reference.as_deref().unwrap_or("HEAD");
        if revision != "HEAD" && !oid(revision) {
            return Err(RuntimeError::Input("Use HEAD or a full commit ID".into()));
        }
        repo.revparse_single(revision)
            .and_then(|o| o.peel_to_commit())
            .map_err(|_| conflict())?
            .id()
            .to_string()
    };
    let plan = json!({"worktreePath":relative,"commit":commit,"detached":true,"operation":name});
    if req.dry_run != Some(false) {
        return Ok(json!({"plan":plan,"dryRun":true,"applied":false}));
    }
    if req.user_confirmed != Some(true) {
        return Err(RuntimeError::Denied(
            "Confirm the exact worktree operation".into(),
        ));
    }
    authorize(
        h,
        name,
        &format!("{} at {commit}", req.worktree_path),
        &digest(json!([own, plan]).to_string()),
        req.approval_id.as_deref(),
    )?;
    h.verify_idle_workspace()?;
    let _guard = h.store.enter_mutation(&req.workspace_id)?;
    h.verify_idle_workspace()?;
    parent_ok()?;
    let mut git = git_command(root)?;
    if remove {
        check_clean(&target, root, &commit)?;
        run(
            git.args(["worktree", "remove", "--"]).arg(&target),
            &h.cancelled,
        )?;
        if target.try_exists()? {
            return Err(conflict());
        }
        h.store
            .connection()?
            .execute("DELETE FROM settings WHERE key=?1", [key])?;
    } else {
        if !parent.try_exists()? {
            h.files.directory().create_dir(".worktrees")?;
        }
        parent_ok()?;
        if target.try_exists()? {
            return Err(conflict());
        }
        run(
            git.args(["worktree", "add", "--detach", "--"])
                .arg(&target)
                .arg(&commit),
            &h.cancelled,
        )?;
        check_clean(&target, root, &commit)?;
        store::write_setting(
            &*h.store.connection()?,
            &key,
            &json!({"owner":own,"path":target,"commit":commit}).to_string(),
        )?;
    }
    Ok(json!({"plan":plan,"dryRun":false,"applied":true}))
}

fn check_clean(target: &Path, root: &Path, expected: &str) -> Result<()> {
    if dunce::canonicalize(target)? != target || !target.join(".git").symlink_metadata()?.is_file()
    {
        return Err(conflict());
    }
    let repo = git2::Repository::open(target).map_err(|_| conflict())?;
    let mut options = git2::StatusOptions::new();
    options
        .include_untracked(true)
        .include_ignored(true)
        .recurse_untracked_dirs(true);
    if !repo.is_worktree()
        || !repo.head_detached().map_err(|_| conflict())?
        || !dunce::canonicalize(repo.path())?.starts_with(root.join(".git/worktrees"))
        || dunce::canonicalize(repo.workdir().ok_or_else(conflict)?)? != target
        || repo
            .head()
            .ok()
            .and_then(|h| h.target())
            .map(|id| id.to_string())
            .as_deref()
            != Some(expected)
        || !repo
            .statuses(Some(&mut options))
            .map_err(|_| conflict())?
            .is_empty()
    {
        return Err(conflict());
    }
    Ok(())
}
