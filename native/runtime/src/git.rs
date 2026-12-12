//! Read Git state inside an approved workspace without launching external Git commands.

use std::{
    fmt::Write as _,
    io::Read,
    path::{Path, PathBuf},
};

use git2::{
    DiffFormat, DiffOptions, ErrorCode, Repository, RepositoryOpenFlags, Status, StatusOptions,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

use crate::{Result, RuntimeError, files::WorkspaceFiles};

const MAX_BYTES: usize = 4 * 1024 * 1024;
const DEFAULT_BYTES: usize = 1024 * 1024;
const MAX_STATUS: usize = 5_000;

pub(crate) struct SourceState {
    pub commit: Option<String>,
    pub digest: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct GitDiffArgs {
    pub workspace_id: String,
    pub(crate) path: Option<PathBuf>,
    #[serde(default)]
    pub(crate) staged: bool,
    #[schemars(range(min = 1, max = 4194304))]
    pub(crate) max_bytes: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct GitLogArgs {
    pub workspace_id: String,
    #[schemars(range(min = 1, max = 100))]
    pub(crate) max_commits: Option<usize>,
    #[schemars(range(min = 1, max = 4194304))]
    pub(crate) max_bytes: Option<usize>,
}

#[derive(Serialize)]
pub(crate) struct GitStatus {
    pub entries: Vec<StatusEntry>,
    pub truncated: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StatusEntry {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub kind: &'static str,
    index_status: char,
    worktree_status: char,
}

#[derive(Serialize)]
pub(crate) struct GitDiff {
    patch: String,
    truncated: bool,
}

#[derive(Serialize)]
pub(crate) struct GitLog {
    entries: Vec<LogEntry>,
    truncated: bool,
}

#[derive(Serialize)]
struct LogEntry {
    hash: String,
    author: String,
    date: String,
    subject: String,
}

#[derive(Default)]
pub(crate) struct Overview {
    pub branch: String,
    pub commit: String,
    pub latest_subject: Option<String>,
    pub latest_at: Option<String>,
    pub changed_files: usize,
}

pub(crate) fn repository(files: &WorkspaceFiles) -> Result<Repository> {
    let workspace = &files.workspace().real_root_path;
    let repo = Repository::open_ext(
        workspace,
        RepositoryOpenFlags::NO_SEARCH,
        std::iter::empty::<&Path>(),
    )
    .map_err(map_git_error)?;
    let root = repo
        .workdir()
        .ok_or_else(|| RuntimeError::Input("Choose a Git worktree".to_owned()))?;
    if dunce::canonicalize(root)? != *workspace {
        return Err(RuntimeError::Denied(
            "The Git worktree does not match this workspace".to_owned(),
        ));
    }
    Ok(repo)
}

pub(crate) fn status(files: &WorkspaceFiles) -> Result<GitStatus> {
    let repo = repository(files)?;
    status_for_repository(&repo)
}

fn status_for_repository(repo: &Repository) -> Result<GitStatus> {
    let statuses = status_entries(repo)?;
    let mut entries = Vec::new();
    const INDEX: [Status; 5] = [
        Status::INDEX_NEW,
        Status::INDEX_MODIFIED,
        Status::INDEX_DELETED,
        Status::INDEX_RENAMED,
        Status::INDEX_TYPECHANGE,
    ];
    const WORKTREE: [Status; 5] = [
        Status::WT_NEW,
        Status::WT_MODIFIED,
        Status::WT_DELETED,
        Status::WT_RENAMED,
        Status::WT_TYPECHANGE,
    ];
    let mut truncated = false;
    for entry in statuses.iter() {
        if ignored_directory_reparse_point(repo, &entry)? {
            continue;
        }
        if entries.len() == MAX_STATUS {
            truncated = true;
            break;
        }
        let state = entry.status();
        let (kind, x, y) = if state.contains(Status::CONFLICTED) {
            ("unmerged", 'U', 'U')
        } else if state.contains(Status::WT_NEW)
            && !state.intersects(INDEX.iter().copied().fold(Status::empty(), |a, b| a | b))
        {
            ("untracked", '?', '?')
        } else {
            let x = change(state, INDEX);
            let y = change(state, WORKTREE);
            let kind = if x == 'R' || y == 'R' {
                "renamed"
            } else if x == 'A' {
                "added"
            } else if x == 'D' || y == 'D' {
                "deleted"
            } else {
                "modified"
            };
            (kind, x, y)
        };
        let rename = if x == 'R' {
            entry.head_to_index()
        } else if y == 'R' {
            entry.index_to_workdir()
        } else {
            None
        };
        let path = rename
            .as_ref()
            .and_then(|delta| delta.new_file().path())
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|| String::from_utf8_lossy(entry.path_bytes()).into_owned());
        let old_path = rename
            .as_ref()
            .and_then(|delta| delta.old_file().path())
            .map(|path| path.to_string_lossy().into_owned());
        entries.push(StatusEntry {
            path,
            old_path,
            kind,
            index_status: x,
            worktree_status: y,
        });
    }
    Ok(GitStatus { entries, truncated })
}

pub(crate) fn desktop_summary(files: &WorkspaceFiles) -> Result<serde_json::Value> {
    let repo = repository(files)?;
    let status = status_for_repository(&repo)?;
    let branch = repo
        .head()
        .ok()
        .and_then(|head| head.shorthand().ok().map(str::to_owned));
    let staged = status
        .entries
        .iter()
        .filter(|entry| !matches!(entry.index_status, ' ' | '?'))
        .count();
    Ok(serde_json::json!({
        "isRepo": true,
        "repositoryPath": files.workspace().real_root_path,
        "branch": branch,
        "changedFiles": status.entries.len(),
        "stagedFiles": staged,
        "message": if status.truncated { "Git status was truncated" } else { "" },
        "entries": status.entries,
    }))
}

pub(crate) fn desktop_diff(
    files: &WorkspaceFiles,
    path: PathBuf,
    staged: bool,
) -> Result<serde_json::Value> {
    let result = diff(
        files,
        GitDiffArgs {
            workspace_id: files.workspace().id.clone(),
            path: Some(path.clone()),
            staged,
            max_bytes: None,
        },
    )?;
    Ok(serde_json::json!({
        "path": path,
        "patch": result.patch,
        "truncated": result.truncated,
    }))
}

fn status_entries(repo: &Repository) -> Result<git2::Statuses<'_>> {
    let mut options = StatusOptions::new();
    options
        .include_untracked(true)
        .recurse_untracked_dirs(true)
        .renames_head_to_index(true);
    repo.statuses(Some(&mut options)).map_err(map_git_error)
}

/// libgit2 treats Windows directory junctions as link-like untracked entries,
/// even when Git's directory-only ignore rule matches them. Recheck only
/// untracked directory reparse points with directory syntax; never suppress
/// tracked changes or follow a junction into its target.
#[cfg(windows)]
fn ignored_directory_reparse_point(
    repo: &Repository,
    entry: &git2::StatusEntry<'_>,
) -> Result<bool> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    };

    if entry.status() != Status::WT_NEW {
        return Ok(false);
    }
    let (Some(root), Ok(path)) = (repo.workdir(), entry.path()) else {
        return Ok(false);
    };
    let Ok(metadata) = std::fs::symlink_metadata(root.join(path)) else {
        return Ok(false);
    };
    let attributes = metadata.file_attributes();
    if attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
        != (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
    {
        return Ok(false);
    }
    let directory_path = format!("{}/", path.trim_end_matches('/'));
    repo.status_should_ignore(Path::new(&directory_path))
        .map_err(map_git_error)
}

#[cfg(not(windows))]
fn ignored_directory_reparse_point(
    _repo: &Repository,
    _entry: &git2::StatusEntry<'_>,
) -> Result<bool> {
    Ok(false)
}

pub(crate) fn overview(files: &WorkspaceFiles) -> Result<Overview> {
    let repo = repository(files)?;
    let mut changed_files = 0;
    for entry in status_entries(&repo)?.iter() {
        if !ignored_directory_reparse_point(&repo, &entry)? {
            changed_files += 1;
        }
    }
    let head = match repo.head() {
        Ok(head) => head,
        Err(error) if error.code() == ErrorCode::UnbornBranch => {
            return Ok(Overview {
                changed_files,
                ..Overview::default()
            });
        }
        Err(error) => return Err(map_git_error(error)),
    };
    let commit = head.peel_to_commit().map_err(map_git_error)?;
    Ok(Overview {
        branch: head.shorthand().unwrap_or_default().to_owned(),
        commit: commit.id().to_string(),
        latest_subject: commit.summary().map_err(map_git_error)?.map(str::to_owned),
        latest_at: format_time(commit.author().when()),
        changed_files,
    })
}

fn change(status: Status, flags: [Status; 5]) -> char {
    flags
        .into_iter()
        .zip(['A', 'M', 'D', 'R', 'T'])
        .find_map(|(flag, code)| status.contains(flag).then_some(code))
        .unwrap_or(' ')
}

pub(crate) fn diff(files: &WorkspaceFiles, request: GitDiffArgs) -> Result<GitDiff> {
    let limit = byte_limit(request.max_bytes)?;
    let mut options = DiffOptions::new();
    if let Some(path) = request.path.as_deref() {
        let path = files.scope_root(Some(path))?;
        if path != Path::new(".") {
            options.disable_pathspec_match(true).pathspec(path);
        }
    }
    let repo = repository(files)?;
    let diff = if request.staged {
        let tree = match repo.head().and_then(|head| head.peel_to_tree()) {
            Ok(tree) => Some(tree),
            Err(error) if error.code() == ErrorCode::UnbornBranch => None,
            Err(error) => return Err(map_git_error(error)),
        };
        repo.diff_tree_to_index(tree.as_ref(), None, Some(&mut options))
    } else {
        repo.diff_index_to_workdir(None, Some(&mut options))
    }
    .map_err(map_git_error)?;
    let mut buffer = Vec::new();
    let mut truncated = false;
    let printed = diff.print(DiffFormat::Patch, |_delta, _hunk, line| {
        let prefix = line.origin();
        let needs_prefix = matches!(prefix, ' ' | '+' | '-');
        let remaining = limit - buffer.len();
        if needs_prefix && remaining > 0 {
            buffer.push(prefix as u8);
        }
        let remaining = limit - buffer.len();
        let content = line.content();
        buffer.extend_from_slice(&content[..content.len().min(remaining)]);
        truncated = content.len() > remaining
            || needs_prefix && buffer.len() == limit && content.is_empty();
        !truncated
    });
    if !truncated {
        printed.map_err(map_git_error)?;
    }
    Ok(GitDiff {
        patch: String::from_utf8_lossy(&buffer).into_owned(),
        truncated,
    })
}

pub(crate) fn log(files: &WorkspaceFiles, request: GitLogArgs) -> Result<GitLog> {
    let limit = byte_limit(request.max_bytes)?;
    let count = request.max_commits.unwrap_or(20);
    if !(1..=100).contains(&count) {
        return Err(RuntimeError::Input(
            "Git log limit is outside the supported range".to_owned(),
        ));
    }
    let repo = repository(files)?;
    let mut walk = repo.revwalk().map_err(map_git_error)?;
    walk.push_head().map_err(map_git_error)?;
    walk.set_sorting(git2::Sort::TIME).map_err(map_git_error)?;
    let mut entries = Vec::new();
    let mut remaining = limit;
    let mut truncated = false;
    for id in walk.take(count) {
        let commit = repo
            .find_commit(id.map_err(map_git_error)?)
            .map_err(map_git_error)?;
        let source = commit.author();
        let subject = commit.summary().map_err(map_git_error)?.unwrap_or_default();
        let date = format_time(source.when()).unwrap_or_default();
        let author = String::from_utf8_lossy(source.name_bytes());
        let hash = commit.id().to_string();
        let Some(next) =
            remaining.checked_sub(hash.len() + author.len() + date.len() + subject.len() + 4)
        else {
            truncated = true;
            break;
        };
        remaining = next;
        entries.push(LogEntry {
            hash,
            author: author.into_owned(),
            date,
            subject: subject.to_owned(),
        });
    }
    Ok(GitLog { entries, truncated })
}

pub(crate) fn blame_porcelain(files: &WorkspaceFiles, path: &Path) -> Result<String> {
    let relative = files.read_input_path(path, false)?;
    let file = files.open_guarded_read(&relative)?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err(RuntimeError::Limit(
            "The file exceeds the Git blame input limit".to_owned(),
        ));
    }
    if crate::files::contains_credentials(&bytes) {
        return Err(crate::files::secret_access_denied());
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| RuntimeError::Input("Git blame requires a UTF-8 workspace file".to_owned()))?;
    let repo = repository(files)?;
    let historical = repo.blame_file(&relative, None).map_err(map_git_error)?;
    let current = historical.blame_buffer(&bytes).map_err(map_git_error)?;
    let mut output = String::new();
    let mut seen = std::collections::HashMap::new();
    for (index, line) in text.split_terminator('\n').enumerate() {
        let line_number = index + 1;
        let Some(hunk) = current.get_line(line_number) else {
            return Err(RuntimeError::Conflict(
                "Git blame could not map a workspace line".to_owned(),
            ));
        };
        let id = hunk.final_commit_id();
        let original = hunk.orig_start_line() + (line_number - hunk.final_start_line());
        let first = hunk.final_start_line() == line_number;
        write!(output, "{id} {original} {line_number}").map_err(|_| RuntimeError::Unavailable)?;
        if first {
            write!(output, " {}", hunk.lines_in_hunk()).map_err(|_| RuntimeError::Unavailable)?;
        }
        output.push('\n');
        let details = if let Some(saved) = seen.get(&id) {
            saved
        } else {
            let metadata = if id.is_zero() {
                String::from(
                    "author Not Committed Yet\nauthor-mail <not.committed.yet>\nauthor-time 0\nauthor-tz +0000\ncommitter Not Committed Yet\ncommitter-mail <not.committed.yet>\ncommitter-time 0\ncommitter-tz +0000\nsummary Version of file in working tree\n",
                )
            } else {
                let commit = repo.find_commit(id).map_err(map_git_error)?;
                let mut metadata = String::new();
                write_blame_signature(&mut metadata, "author", &commit.author())?;
                write_blame_signature(&mut metadata, "committer", &commit.committer())?;
                writeln!(
                    metadata,
                    "summary {}",
                    commit.summary().map_err(map_git_error)?.unwrap_or_default()
                )
                .map_err(|_| RuntimeError::Unavailable)?;
                metadata
            };
            seen.entry(id).or_insert(metadata)
        };
        output.push_str(details);
        if hunk.is_boundary() {
            output.push_str("boundary\n");
        }
        let original_path = hunk.path().unwrap_or(&relative).to_string_lossy();
        writeln!(output, "filename {original_path}\n\t{line}")
            .map_err(|_| RuntimeError::Unavailable)?;
        if output.len() > 8 * 1024 * 1024 {
            return Err(RuntimeError::Limit(
                "Git blame exceeded the output limit".to_owned(),
            ));
        }
    }
    Ok(output)
}

fn write_blame_signature(
    output: &mut String,
    role: &str,
    signature: &git2::Signature<'_>,
) -> Result<()> {
    let when = signature.when();
    let minutes = when.offset_minutes().unsigned_abs();
    let sign = if when.offset_minutes() < 0 { '-' } else { '+' };
    writeln!(
        output,
        "{role} {}\n{role}-mail <{}>\n{role}-time {}\n{role}-tz {sign}{:02}{:02}",
        String::from_utf8_lossy(signature.name_bytes()),
        String::from_utf8_lossy(signature.email_bytes()),
        when.seconds(),
        minutes / 60,
        minutes % 60,
    )
    .map_err(|_| RuntimeError::Unavailable)
}

fn format_time(when: git2::Time) -> Option<String> {
    let time = OffsetDateTime::from_unix_timestamp(when.seconds()).ok()?;
    let offset = UtcOffset::from_whole_seconds(when.offset_minutes().saturating_mul(60)).ok()?;
    time.to_offset(offset).format(&Rfc3339).ok()
}

pub(crate) fn source_state(files: &WorkspaceFiles) -> Result<SourceState> {
    const MAX_INPUT: u64 = 128 * 1024 * 1024;
    let repo = repository(files)?;
    let commit = match repo.head() {
        Ok(head) => Some(
            head.peel_to_commit()
                .map_err(map_git_error)?
                .id()
                .to_string(),
        ),
        Err(error) if error.code() == ErrorCode::UnbornBranch => None,
        Err(error) => return Err(map_git_error(error)),
    };
    let status = status(files)?;
    if status.truncated {
        return Err(incomplete_state());
    }
    let mut work = Sha256::new();
    work.update(b"lnwjud-source-state:v1\0");
    work.update(commit.as_deref().unwrap_or("unborn").as_bytes());
    for staged in [true, false] {
        let patch = diff(
            files,
            GitDiffArgs {
                workspace_id: files.workspace().id.clone(),
                path: None,
                staged,
                max_bytes: Some(MAX_BYTES),
            },
        )?;
        if patch.truncated {
            return Err(incomplete_state());
        }
        work.update(Sha256::digest(patch.patch.as_bytes()));
    }
    let mut remaining = MAX_INPUT;
    let mut buffer = vec![0; 128 * 1024];
    for entry in status.entries {
        work.update(Sha256::digest(
            serde_json::to_vec(&entry).map_err(|_| RuntimeError::Unavailable)?,
        ));
        let path = files.scoped_path(Path::new(&entry.path))?;
        let metadata = match files.directory().symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => return Err(incomplete_state()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if metadata.len() > remaining {
            return Err(incomplete_state());
        }
        let mut file = files.open_regular_file(path)?.take(remaining + 1);
        let mut observed = 0;
        let mut digest = Sha256::new();
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            observed += count as u64;
            digest.update(&buffer[..count]);
        }
        if observed != metadata.len() {
            return Err(incomplete_state());
        }
        remaining -= observed;
        work.update(digest.finalize());
    }
    Ok(SourceState {
        commit,
        digest: hex::encode(work.finalize()),
    })
}

fn incomplete_state() -> RuntimeError {
    RuntimeError::Limit(
        "The complete source state could not be captured within the supported bounds".to_owned(),
    )
}

fn byte_limit(limit: Option<usize>) -> Result<usize> {
    let limit = limit.unwrap_or(DEFAULT_BYTES);
    if !(1..=MAX_BYTES).contains(&limit) {
        return Err(RuntimeError::Input(
            "Git byte limit is outside the supported range".to_owned(),
        ));
    }
    Ok(limit)
}

fn map_git_error(error: git2::Error) -> RuntimeError {
    match error.code() {
        ErrorCode::NotFound | ErrorCode::UnbornBranch => RuntimeError::NotFound(
            "The registered workspace has no matching Git metadata".to_owned(),
        ),
        _ => RuntimeError::Conflict("The Git worktree could not be read".to_owned()),
    }
}

#[cfg(all(test, windows))]
mod windows_status_tests {
    use super::*;
    use std::{fs, process::Command};

    #[test]
    fn junction_directory_excludes_match_git_status() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        let target = fixture.path().join("external");
        fs::create_dir_all(&root)?;
        fs::create_dir_all(&target)?;
        fs::write(target.join("outside.txt"), "outside")?;
        let repo = Repository::init(&root).map_err(map_git_error)?;
        fs::create_dir_all(root.join(".agents").join("skills"))?;
        fs::write(
            repo.path().join("info/exclude"),
            ".agents/skills/ppt-master/\n",
        )?;
        fs::write(root.join("ordinary.txt"), "untracked")?;
        // Directory-only rules must not suppress an ordinary file.
        fs::write(root.join("file-only"), "untracked")?;
        fs::write(root.join(".gitignore"), "file-only/\n")?;
        for name in ["ppt-master", "visible-junction"] {
            let output = Command::new("cmd.exe")
                .args(["/D", "/C", "mklink", "/J"])
                .arg(root.join(".agents").join("skills").join(name))
                .arg(&target)
                .output()?;
            assert!(output.status.success(), "junction fixture: {:?}", output);
        }

        let status = status_for_repository(&repo)?;
        let paths: Vec<_> = status
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect();
        let ignored = paths
            .iter()
            .any(|path| path.starts_with(".agents/skills/ppt-master"));
        let visible = paths
            .iter()
            .any(|path| path.starts_with(".agents/skills/visible-junction"));
        let file = paths.contains(&"file-only") && paths.contains(&"ordinary.txt");
        for name in ["ppt-master", "visible-junction"] {
            fs::remove_dir(root.join(".agents").join("skills").join(name))?;
        }
        assert!(
            !ignored,
            "ignored junction appeared in native status: {paths:?}"
        );
        assert!(visible, "unignored junction must not be hidden: {paths:?}");
        assert!(
            file,
            "directory rules must not hide ordinary files: {paths:?}"
        );
        Ok(())
    }
}
