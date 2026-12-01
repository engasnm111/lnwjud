//! Workspace-scoped file access. The directory capability remains open for the session.

use std::{
    io::{self, Read},
    path::{Component, Path, PathBuf},
    sync::OnceLock,
};

use cap_std::{
    ambient_authority,
    fs::{Dir, File, OpenOptions},
};
use serde::{Deserialize, Serialize};

use crate::{Result, RuntimeError, store::Workspace};

pub(crate) const MAX_READ_BYTES: u64 = 2 * 1024 * 1024;
pub(crate) const MAX_LINE: u32 = 1_000_000;

pub struct WorkspaceFiles {
    workspace: Workspace,
    root: Dir,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileRead {
    pub path: PathBuf,
    pub start_line: Option<u32>,
    pub end_line: Option<u32>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextRead {
    pub path: PathBuf,
    pub content: String,
    pub start_line: u32,
    pub end_line: u32,
    pub total_lines: u32,
    pub encoding: &'static str,
    pub mime_type: &'static str,
}

impl WorkspaceFiles {
    pub fn open(workspace: Workspace) -> Result<Self> {
        let root = Dir::open_ambient_dir(&workspace.real_root_path, ambient_authority())?;
        Ok(Self { workspace, root })
    }

    pub fn workspace(&self) -> &Workspace {
        &self.workspace
    }

    pub fn read(&self, request: FileRead) -> Result<TextRead> {
        let start = request.start_line.unwrap_or(1);
        if start == 0
            || start > MAX_LINE
            || request
                .end_line
                .is_some_and(|end| end < start || end > MAX_LINE)
        {
            return Err(RuntimeError::Input("Invalid line range".to_owned()));
        }

        let path = self.scoped_path(&request.path)?;
        let file = self.open_regular_file(path)?;
        let metadata = file.metadata()?;
        if metadata.len() > MAX_READ_BYTES {
            return Err(too_large());
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        file.take(MAX_READ_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_READ_BYTES {
            return Err(too_large());
        }
        let text = String::from_utf8(bytes)
            .map_err(|_| RuntimeError::Input("Expected a UTF-8 text file".to_owned()))?;
        let (content, end_line, total_lines) = selected_lines(&text, start, request.end_line)?;
        Ok(TextRead {
            path: path.to_path_buf(),
            content,
            start_line: start,
            end_line,
            total_lines,
            encoding: "utf8",
            mime_type: "text/plain",
        })
    }

    pub(crate) fn directory(&self) -> &Dir {
        &self.root
    }

    pub(crate) fn read_input_path(&self, path: &Path, allow_root: bool) -> Result<PathBuf> {
        let text = path
            .to_str()
            .filter(|text| {
                !text.is_empty() && !text.contains('\0') && text.encode_utf16().count() <= 4_096
            })
            .ok_or_else(|| RuntimeError::Input("Invalid workspace path".to_owned()))?;
        #[cfg(not(windows))]
        if text.contains('\\') {
            return Err(RuntimeError::Input(
                "The path uses foreign host syntax".to_owned(),
            ));
        }
        #[cfg(windows)]
        let _ = text;

        let relative = if path.is_absolute() {
            path.strip_prefix(&self.workspace.root_path)
                .or_else(|_| path.strip_prefix(&self.workspace.real_root_path))
                .map_err(|_| read_path_denied())?
        } else {
            path
        };
        let mut normalized = PathBuf::new();
        for component in relative.components() {
            match component {
                Component::CurDir => (),
                Component::Normal(name) if valid_name(name) => normalized.push(name),
                Component::ParentDir if normalized.pop() => (),
                _ => return Err(read_path_denied()),
            }
        }
        if normalized.as_os_str().is_empty() {
            if allow_root {
                return Ok(PathBuf::from("."));
            }
            return Err(RuntimeError::Input("Choose a workspace file".to_owned()));
        }
        Ok(normalized)
    }

    pub(crate) fn canonical_read_path(&self, relative: &Path) -> Result<PathBuf> {
        if secret_path(relative) {
            return Err(secret_access_denied());
        }
        let canonical = self.root.canonicalize(relative).map_err(read_io_error)?;
        if secret_path(&canonical) {
            return Err(secret_access_denied());
        }
        Ok(canonical)
    }

    pub(crate) fn open_guarded_read(&self, relative: &Path) -> Result<File> {
        let canonical = self.canonical_read_path(relative)?;
        let file = self
            .open_regular_file(&canonical)
            .map_err(|error| match error {
                RuntimeError::Io(error) => read_io_error(error),
                other => other,
            })?;
        if self.canonical_read_path(&canonical)? != canonical {
            return Err(read_path_denied());
        }
        Ok(file)
    }

    pub(crate) fn open_regular_file(&self, path: &Path) -> Result<File> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            // Opening a FIFO must not wait for a writer before the regular-file check.
            options.custom_flags(libc::O_NONBLOCK);
        }
        let file = self.root.open_with(path, &options)?;
        if !file.metadata()?.is_file() {
            return Err(RuntimeError::Input("Expected a regular file".to_owned()));
        }
        Ok(file)
    }

    pub(crate) fn scoped_path<'a>(&self, path: &'a Path) -> Result<&'a Path> {
        let relative = if path.is_absolute() {
            path.strip_prefix(&self.workspace.root_path)
                .or_else(|_| path.strip_prefix(&self.workspace.real_root_path))
                .map_err(|_| outside_workspace())?
        } else {
            path
        };
        if relative.as_os_str().is_empty()
            || !relative.components().all(|part| match part {
                Component::Normal(name) => valid_name(name),
                _ => false,
            })
        {
            return Err(outside_workspace());
        }
        Ok(relative)
    }

    pub(crate) fn scope_root<'a>(&self, path: Option<&'a Path>) -> Result<&'a Path> {
        match path {
            Some(path)
                if path != Path::new(".")
                    && path != self.workspace.root_path
                    && path != self.workspace.real_root_path =>
            {
                self.scoped_path(path)
            }
            _ => Ok(Path::new(".")),
        }
    }
}

pub(crate) fn selected_lines(
    text: &str,
    start: u32,
    end: Option<u32>,
) -> Result<(String, u32, u32)> {
    let end = end.unwrap_or(u32::MAX);
    let mut content = String::new();
    let mut total = 0;
    for line in text.split_inclusive('\n') {
        total += 1;
        if start <= total && total <= end {
            content.push_str(line);
        }
    }
    if start > total.max(1) {
        return Err(RuntimeError::Input(
            "Line range is outside the file".to_owned(),
        ));
    }
    Ok((content, end.min(total), total))
}

pub(crate) fn secret_path(path: &Path) -> bool {
    path.components().any(|part| {
        let Component::Normal(name) = part else {
            return false;
        };
        let name = name.to_string_lossy().to_ascii_lowercase();
        matches!(
            name.as_str(),
            ".env"
                | ".ssh"
                | ".aws"
                | ".git-credentials"
                | ".npmrc"
                | ".netrc"
                | "credentials.json"
                | "credentials"
                | "checkpoint-master.key"
        ) || (name.starts_with(".env.") && name != ".env.example")
            || name.starts_with("id_rsa")
            || name.starts_with("id_ed25519")
            || [".pem", ".key", ".p12", ".pfx"]
                .iter()
                .any(|suffix| name.ends_with(suffix))
    })
}

pub(crate) fn contains_credentials(bytes: &[u8]) -> bool {
    static PATTERNS: OnceLock<regex::bytes::RegexSet> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        regex::bytes::RegexSet::new([
            r"(?i)-----BEGIN (?:[A-Z ]+ )?PRIVATE KEY-----",
            r"\b(?:sk-(?:proj-|svcacct-)?[A-Za-z0-9_-]{24,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|xox[baprs]-[A-Za-z0-9-]{20,})\b",
            r"(?i)(?:authorization|proxy-authorization)[\x22\x27]?\s*[:=]\s*[\x22\x27]?Bearer\s+[A-Za-z0-9._~+/=-]{12,}",
            r"(?im)(?:^|[{,\s])[\x22\x27]?(?:api[_-]?key|access[_-]?token|aws_secret_access_key|client[_-]?secret|private[_-]?key|password)[\x22\x27]?\s*[:=]\s*[\x22\x27][A-Za-z0-9._~+/=!-]{8,}[\x22\x27]",
        ])
        .expect("valid credential patterns")
    }).is_match(bytes)
}

pub(crate) fn read_path_denied() -> RuntimeError {
    RuntimeError::WorkspaceRead {
        code: "PATH_OUTSIDE_WORKSPACE",
        message: "The path must stay within the authorized workspace",
    }
}

pub(crate) fn secret_access_denied() -> RuntimeError {
    RuntimeError::WorkspaceRead {
        code: "SECRET_ACCESS_DENIED",
        message: "Access to credential data is denied",
    }
}

pub(crate) fn read_io_error(error: io::Error) -> RuntimeError {
    match error.kind() {
        io::ErrorKind::NotFound => RuntimeError::WorkspaceRead {
            code: "FILE_NOT_FOUND",
            message: "The workspace path was not found",
        },
        io::ErrorKind::PermissionDenied => read_path_denied(),
        _ => error.into(),
    }
}

#[cfg(not(windows))]
fn valid_name(_name: &std::ffi::OsStr) -> bool {
    true
}

#[cfg(windows)]
fn valid_name(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    if name.contains(':') || name.ends_with(['.', ' ']) {
        return false;
    }
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let upper = stem.to_ascii_uppercase();
    !matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !["COM", "LPT"].into_iter().any(|prefix| {
        upper.strip_prefix(prefix).is_some_and(|suffix| {
            matches!(
                suffix,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}

fn outside_workspace() -> RuntimeError {
    RuntimeError::Denied("The file path must stay within the selected workspace".to_owned())
}

fn too_large() -> RuntimeError {
    RuntimeError::Limit("The file exceeds the text read limit".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    #[test]
    fn ranges_preserve_crlf_and_thai_text() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let workspace = Store::open(profile.path())?.register_workspace(project.path())?;
        let path = workspace.real_root_path.join("ข้อมูล.txt");
        std::fs::write(&path, "first\r\nภาษาไทย\r\nlast")?;
        let files = WorkspaceFiles::open(workspace)?;
        let read = files.read(FileRead {
            path,
            start_line: Some(2),
            end_line: Some(2),
        })?;

        assert_eq!(read.content, "ภาษาไทย\r\n");
        assert_eq!(read.total_lines, 3);
        Ok(())
    }

    #[test]
    fn the_read_scope_rejects_parent_traversal() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let workspace = Store::open(profile.path())?.register_workspace(project.path())?;
        let files = WorkspaceFiles::open(workspace)?;

        assert!(matches!(
            files.read(FileRead {
                path: PathBuf::from("../private.txt"),
                start_line: None,
                end_line: None,
            }),
            Err(RuntimeError::Denied(_))
        ));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_cannot_escape_the_open_workspace() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let outside = tempfile::NamedTempFile::new()?;
        std::os::unix::fs::symlink(outside.path(), project.path().join("link"))?;
        let workspace = Store::open(profile.path())?.register_workspace(project.path())?;
        let files = WorkspaceFiles::open(workspace)?;

        assert!(
            files
                .read(FileRead {
                    path: PathBuf::from("link"),
                    start_line: None,
                    end_line: None,
                })
                .is_err()
        );
        Ok(())
    }
}
