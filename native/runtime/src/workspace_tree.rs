//! Bounded directory inventory for the registered project capability.

use std::{
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    Result, RuntimeError,
    files::{WorkspaceFiles, read_io_error, secret_path},
};

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TreeRequest {
    pub workspace_id: Option<String>,
    path: Option<PathBuf>,
    #[schemars(range(min = 1, max = 8))]
    max_depth: Option<u8>,
    #[schemars(range(min = 1, max = 5000))]
    max_entries: Option<usize>,
}

#[derive(Serialize)]
pub(crate) struct Tree {
    entries: Vec<Entry>,
    truncated: bool,
}

#[derive(Serialize)]
struct Entry {
    path: PathBuf,
    #[serde(rename = "type")]
    kind: &'static str,
}

pub(crate) fn tree(files: &WorkspaceFiles, request: TreeRequest) -> Result<Tree> {
    let depth = request.max_depth.unwrap_or(4);
    let limit = request.max_entries.unwrap_or(2000);
    if !(1..=8).contains(&depth) || !(1..=5000).contains(&limit) {
        return Err(RuntimeError::Input(
            "Tree bounds are outside the supported range".to_owned(),
        ));
    }
    let root = files.read_input_path(request.path.as_deref().unwrap_or(Path::new(".")), true)?;
    let root = files.canonical_read_path(&root)?;
    if !files
        .directory()
        .symlink_metadata(&root)
        .map_err(read_io_error)?
        .is_dir()
    {
        return Err(RuntimeError::Input(
            "The tree root must be a regular directory".to_owned(),
        ));
    }
    let mut result = Tree {
        entries: Vec::new(),
        truncated: false,
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    visit(
        files,
        &root,
        Path::new(""),
        depth,
        limit,
        deadline,
        &mut result,
    )?;
    Ok(result)
}

fn visit(
    files: &WorkspaceFiles,
    root: &Path,
    relative: &Path,
    depth: u8,
    limit: usize,
    deadline: Instant,
    result: &mut Tree,
) -> Result<()> {
    let mut children = Vec::new();
    for child in files.directory().read_dir(root.join(relative))? {
        if Instant::now() >= deadline || children.len() >= 16_384 {
            result.truncated = true;
            break;
        }
        let child = child?;
        let kind = match child.file_type() {
            Ok(metadata) if metadata.is_dir() => "directory",
            Ok(metadata) if metadata.is_file() => "file",
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        let name = child.file_name();
        children.push((name.to_string_lossy().to_lowercase(), name, kind));
    }
    children.sort_unstable();
    for (_, name, kind) in children {
        if result.entries.len() == limit || Instant::now() >= deadline {
            result.truncated = true;
            return Ok(());
        }
        let path = relative.join(name);
        if secret_path(&root.join(&path)) {
            continue;
        }
        result.entries.push(Entry {
            path: path.clone(),
            kind,
        });
        if depth > 1 && kind == "directory" {
            match visit(files, root, &path, depth - 1, limit, deadline, result) {
                Ok(()) => (),
                Err(RuntimeError::Io(error))
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                    ) => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(())
}
