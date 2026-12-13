//! Preview the file selected in the Desktop Git tree without changing public MCP diffs.
use super::*;
use crate::files::{contains_credentials, secret_access_denied, secret_path};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

pub(crate) fn desktop_project_summary(files: &WorkspaceFiles) -> Result<Value> {
    match desktop_summary(files) {
        // A normal folder is a valid project. Keep actual I/O and repository
        // failures visible, including a damaged or unavailable worktree link.
        Err(RuntimeError::NotFound(_))
            if matches!(
                files.workspace().real_root_path.join(".git").symlink_metadata(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound
            ) =>
        {
            Ok(json!({
                "isRepo": false, "branch": null, "changedFiles": 0, "stagedFiles": 0,
                "message": "Not a Git repository", "entries": []
            }))
        }
        result => result,
    }
}

enum Contents {
    Absent,
    Large,
    Data(Vec<u8>),
}

fn blob(repo: &Repository, id: Option<git2::Oid>) -> Result<Contents> {
    let Some(id) = id else {
        return Ok(Contents::Absent);
    };
    let (size, kind) = repo
        .odb()
        .and_then(|db| db.read_header(id))
        .map_err(map_git_error)?;
    if kind != git2::ObjectType::Blob {
        return Ok(Contents::Absent);
    }
    if size > MAX_BYTES {
        return Ok(Contents::Large);
    }
    Ok(Contents::Data(
        repo.find_blob(id)
            .map_err(map_git_error)?
            .content()
            .to_vec(),
    ))
}

fn head_blob(repo: &Repository, path: &Path) -> Result<Contents> {
    let tree = match repo.head().and_then(|h| h.peel_to_tree()) {
        Ok(tree) => tree,
        Err(e) if e.code() == ErrorCode::UnbornBranch => return Ok(Contents::Absent),
        Err(e) => return Err(map_git_error(e)),
    };
    match tree.get_path(path) {
        Ok(entry) => blob(repo, Some(entry.id())),
        Err(e) if e.code() == ErrorCode::NotFound => Ok(Contents::Absent),
        Err(e) => Err(map_git_error(e)),
    }
}

fn worktree(files: &WorkspaceFiles, path: &Path) -> Result<Contents> {
    if files.canonical_read_path(path)? != path {
        return Err(crate::files::read_path_denied());
    }
    let file = files.open_guarded_read(path)?;
    if file.metadata()?.len() > MAX_BYTES as u64 {
        return Ok(Contents::Large);
    }
    let mut buf = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut buf)?;
    if buf.len() > MAX_BYTES {
        return Ok(Contents::Large);
    }
    Ok(Contents::Data(buf))
}

fn mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else if bytes.starts_with(b"BM") {
        Some("image/bmp")
    } else if bytes.starts_with(&[0, 0, 1, 0]) {
        Some("image/x-icon")
    } else if bytes.get(4..12) == Some(b"ftypavif") {
        Some("image/avif")
    } else {
        None
    }
}

fn documents(old: Contents, new: Contents, extension: &str) -> Result<Value> {
    let mut result = json!({"patch":"","truncated":false});
    for (key, content) in [("oldDocument", old), ("newDocument", new)] {
        let decoded = match content {
            Contents::Absent => continue,
            Contents::Large => Err(RuntimeError::Limit("Document is too large".into())),
            Contents::Data(data) => crate::mcp::git_preview(extension, &data),
        };
        result[key] = match decoded {
            Ok(doc) => doc,
            Err(RuntimeError::Limit(_)) => json!({"error":"too_large"}),
            Err(RuntimeError::Input(_)) => json!({"error":"unreadable"}),
            Err(e) => return Err(e),
        };
    }
    Ok(result)
}

fn images(result: &mut Value, old: Contents, new: Contents, known_image: bool) -> Result<()> {
    if matches!(old, Contents::Large) || matches!(new, Contents::Large) {
        if known_image {
            result["imagePreviewError"] = json!("too_large");
        }
        return Ok(());
    }
    let mut previews = Vec::new();
    for (key, version) in [("oldImage", old), ("newImage", new)] {
        if let Contents::Data(data) = version
            && let Some(kind) = mime(&data)
        {
            if contains_credentials(&data) {
                return Err(secret_access_denied());
            }
            previews.push((key, kind, data));
        }
    }
    // The reply also contains the patch and metadata. Do not send a partial
    // comparison or exceed the host's bounded IPC frame after base64 encoding.
    let size: usize = previews
        .iter()
        .map(|(_, _, data)| data.len().div_ceil(3) * 4)
        .sum();
    if size > 0
        && size
            + serde_json::to_vec(&result)
                .map_err(|_| RuntimeError::Conflict("Cannot encode Git preview".into()))?
                .len()
            + 1024
            >= crate::host::MAX_DESKTOP_REPLY_BYTES
    {
        result["imagePreviewError"] = json!("too_large");
    } else if previews.is_empty() && known_image {
        result["imagePreviewError"] = json!("unsupported");
    } else {
        for (field, kind, data) in previews {
            result[field] =
                json!({"mimeType":kind,"byteLength":data.len(),"dataBase64":STANDARD.encode(data)});
        }
    }
    Ok(())
}

pub(crate) fn desktop_diff(files: &WorkspaceFiles, path: PathBuf, staged: bool) -> Result<Value> {
    let relative = files.scoped_path(&path)?;
    if secret_path(relative)
        || relative
            .components()
            .any(|c| c.as_os_str().eq_ignore_ascii_case(".git"))
    {
        return Err(secret_access_denied());
    }
    let repo = repository(files)?;
    let status = repo.status_file(relative).map_err(map_git_error)?;
    if status.contains(Status::IGNORED) {
        return Err(RuntimeError::Denied(
            "Ignored files do not have a Git preview".into(),
        ));
    }
    let extension = relative
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let image = matches!(
        extension.as_str(),
        "png" | "apng" | "jpg" | "jpeg" | "jpe" | "jfif" | "gif" | "webp" | "bmp" | "ico" | "avif"
    );
    let untracked = !staged && status.contains(Status::WT_NEW);
    let document = matches!(
        extension.as_str(),
        "docx" | "dotx" | "docm" | "xlsx" | "xlsm" | "xltx" | "pdf" | "pptx" | "pptm"
    );
    let mut result = if document || image || untracked {
        json!({"path":path,"patch":"","truncated":false})
    } else {
        let patch = diff(
            files,
            GitDiffArgs {
                workspace_id: files.workspace().id.clone(),
                path: Some(path.clone()),
                staged,
                max_bytes: None,
            },
        )?;
        json!({"path":path,"patch":patch.patch,"truncated":patch.truncated})
    };
    if !image
        && !untracked
        && !document
        && !result["patch"]
            .as_str()
            .is_some_and(|s| s.contains("Binary files "))
    {
        return Ok(result);
    }
    let index_id = repo
        .index()
        .map_err(map_git_error)?
        .get_path(relative, 0)
        .map(|e| e.id);
    let index = blob(&repo, index_id)?;
    let (old, new) = if staged {
        (head_blob(&repo, relative)?, index)
    } else if status.contains(Status::WT_DELETED) {
        (index, Contents::Absent)
    } else {
        (index, worktree(files, relative)?)
    };
    if document {
        let mut preview = documents(old, new, &extension)?;
        preview["path"] = json!(path);
        return Ok(preview);
    }
    if untracked && !image {
        let meta = |kind: &str, size: Option<usize>| json!({"kind":kind,"sizeBytes":size,"extension":extension,"mimeType":null});
        match &new {
            Contents::Large => result["preview"] = meta("too_large", None),
            Contents::Data(data) if mime(data).is_none() => {
                if data.len() > DEFAULT_BYTES {
                    result["preview"] = meta("too_large", Some(data.len()));
                } else if let Ok(text) = std::str::from_utf8(data)
                    && !text.contains('\0')
                {
                    if contains_credentials(data) {
                        return Err(secret_access_denied());
                    }
                    result["newContent"] = json!(text);
                } else {
                    result["preview"] = meta("binary", Some(data.len()));
                }
            }
            _ => (),
        }
    }
    images(&mut result, old, new, image)?;
    Ok(result)
}
