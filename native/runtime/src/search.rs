//! Bounded search anchored to the same workspace directory as text reads.

use std::{
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use cap_std::fs::Metadata;
use globset::{GlobBuilder, GlobMatcher};
use regex::RegexBuilder;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    Result, RuntimeError,
    files::{WorkspaceFiles, contains_credentials, read_io_error, secret_path},
};

const DEFAULT_RESULTS: usize = 200;
const MAX_RESULTS: usize = 500;
const MAX_ENTRIES: usize = 50_000;
const MAX_BYTES: u64 = 128 * 1024 * 1024;
const MAX_LINE: u64 = 1024 * 1024;
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_SEARCH_TIME: Duration = Duration::from_secs(10);
const AUTOMATICALLY_IGNORED_DIRECTORIES: &[&str] = &[
    "node_modules",
    ".git",
    "dist",
    "build",
    "artifacts",
    "coverage",
    ".next",
    ".turbo",
    ".cache",
    "cache",
    ".codegraph",
    ".local-artifacts",
    ".pnpm-store",
    ".serena",
    ".superpowers",
    ".worktrees",
    "playwright-report",
    "test-results",
    "vendor",
    "target",
    "bin",
    "obj",
    ".venv",
    "venv",
    "__pycache__",
];

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileSearch {
    pub workspace_id: Option<String>,
    pub(crate) path: Option<PathBuf>,
    pub(crate) glob: Option<String>,
    #[schemars(range(min = 1, max = 500))]
    pub(crate) max_results: Option<usize>,
    #[serde(default)]
    pub(crate) include_ignored: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TextSearch {
    pub workspace_id: Option<String>,
    pub(crate) path: Option<PathBuf>,
    pub(crate) glob: Option<String>,
    #[schemars(range(min = 1, max = 500))]
    pub(crate) max_results: Option<usize>,
    #[serde(default)]
    pub(crate) include_ignored: bool,
    #[schemars(length(min = 1, max = 32768))]
    pub(crate) query: String,
    #[serde(default)]
    pub(crate) regex: bool,
}

#[derive(Serialize)]
pub struct FoundFiles {
    pub(crate) paths: Vec<String>,
    pub(crate) truncated: bool,
}

#[derive(Serialize)]
pub struct FoundText {
    pub(crate) matches: Vec<Match>,
    pub(crate) truncated: bool,
}

#[derive(Serialize)]
pub(crate) struct Match {
    pub(crate) path: String,
    pub(crate) line: usize,
    pub(crate) text: String,
}

struct Selection {
    root: PathBuf,
    report_root: PathBuf,
    glob: Option<(GlobMatcher, bool)>,
    include_ignored: bool,
    limit: usize,
}

impl Selection {
    fn new(
        files: &WorkspaceFiles,
        path: Option<&Path>,
        glob: Option<&str>,
        max_results: Option<usize>,
        include_ignored: bool,
    ) -> Result<Self> {
        let limit = max_results.unwrap_or(DEFAULT_RESULTS);
        if !(1..=MAX_RESULTS).contains(&limit) {
            return Err(input("Search limit is outside the supported range"));
        }
        let path = path
            .and_then(Path::to_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let relative = files.read_input_path(Path::new(path.unwrap_or(".")), true)?;
        let root = files.canonical_read_path(&relative)?;
        let root = if root == Path::new(".") {
            PathBuf::new()
        } else {
            root
        };
        let report_root = if !root.as_os_str().is_empty()
            && files
                .directory()
                .symlink_metadata(&root)
                .map_err(read_io_error)?
                .is_file()
        {
            root.parent().unwrap_or(Path::new("")).to_owned()
        } else {
            root.clone()
        };
        let glob = glob
            .map(|glob| {
                if glob.is_empty() || glob.encode_utf16().count() > 1024 {
                    return Err(input("Invalid search glob"));
                }
                let (pattern, exclude) = glob
                    .strip_prefix('!')
                    .map_or((glob, false), |pattern| (pattern, true));
                let anchored = if pattern.contains('/') {
                    pattern.to_owned()
                } else {
                    format!("**/{pattern}")
                };
                let matcher = GlobBuilder::new(&anchored)
                    .literal_separator(true)
                    .build()
                    .map_err(|_| input("Invalid search glob"))?
                    .compile_matcher();
                Ok((matcher, exclude))
            })
            .transpose()?;
        Ok(Self {
            root,
            report_root,
            glob,
            include_ignored,
            limit,
        })
    }

    fn report_path<'a>(&self, path: &'a Path) -> &'a Path {
        path.strip_prefix(&self.report_root).unwrap_or(path)
    }

    fn walk(
        &self,
        files: &WorkspaceFiles,
        deadline: Instant,
        mut visit: impl FnMut(&Path, &Metadata) -> Result<bool>,
    ) -> Result<bool> {
        let mut paths = vec![self.root.clone()];
        let mut remaining = MAX_ENTRIES;
        let mut truncated = false;
        while let Some(path) = paths.pop() {
            if remaining == 0 || Instant::now() >= deadline {
                return Ok(true);
            }
            remaining -= 1;
            if secret_path(&path) {
                continue;
            }
            let relative = if path.as_os_str().is_empty() {
                Path::new(".")
            } else {
                &path
            };
            let metadata = match files.directory().symlink_metadata(relative) {
                Ok(metadata) => metadata,
                Err(error) if path != self.root && error.kind() == io::ErrorKind::NotFound => {
                    continue;
                }
                Err(error) => return Err(read_io_error(error)),
            };
            if metadata.is_dir() {
                if path != self.root && !self.include_ignored && ignored(&path, true) {
                    continue;
                }
                if path != self.root && !visit(&path, &metadata)? {
                    return Ok(true);
                }
                let capacity = remaining.saturating_sub(paths.len());
                let mut children = Vec::new();
                for child in files.directory().read_dir(relative)?.take(capacity + 1) {
                    if children.len() == capacity {
                        truncated = true;
                        break;
                    }
                    let child = child?;
                    children.push(path.join(child.file_name()));
                }
                children.sort_unstable();
                paths.extend(children.into_iter().rev());
                continue;
            }
            if !metadata.is_file() && !metadata.is_symlink() {
                continue;
            }
            if path != self.root && !self.include_ignored && ignored(&path, false) {
                continue;
            }
            if self.glob.as_ref().is_some_and(|(matcher, exclude)| {
                matcher.is_match(self.report_path(&path)) == *exclude
            }) {
                continue;
            }
            if !visit(&path, &metadata)? {
                return Ok(true);
            }
        }
        Ok(truncated)
    }
}

pub(crate) fn visit_inventory_within(
    files: &WorkspaceFiles,
    include_ignored: bool,
    budget: Duration,
    visit: impl FnMut(&Path, &Metadata) -> Result<bool>,
) -> Result<bool> {
    Selection::new(files, None, None, None, include_ignored)?.walk(
        files,
        Instant::now() + budget,
        visit,
    )
}

pub fn search_files(files: &WorkspaceFiles, request: FileSearch) -> Result<FoundFiles> {
    let search = Selection::new(
        files,
        request.path.as_deref(),
        request.glob.as_deref(),
        request.max_results,
        request.include_ignored,
    )?;
    let mut paths = Vec::new();
    let truncated = search.walk(files, Instant::now() + MAX_SEARCH_TIME, |path, metadata| {
        if !metadata.is_file() {
            return Ok(true);
        }
        if paths.len() == search.limit {
            return Ok(false);
        }
        paths.push(display_path(search.report_path(path)));
        Ok(true)
    })?;
    Ok(FoundFiles { paths, truncated })
}

pub fn search_text(files: &WorkspaceFiles, request: TextSearch) -> Result<FoundText> {
    let search = Selection::new(
        files,
        request.path.as_deref(),
        request.glob.as_deref(),
        request.max_results,
        request.include_ignored,
    )?;
    if request.query.is_empty() || request.query.encode_utf16().count() > 32_768 {
        return Err(input("Search text is empty or too long"));
    }
    let matcher = request
        .regex
        .then(|| {
            RegexBuilder::new(&request.query)
                .size_limit(2 * 1024 * 1024)
                .dfa_size_limit(2 * 1024 * 1024)
                .build()
                .map_err(|_| input("Invalid or oversized regular expression"))
        })
        .transpose()?;
    let deadline = Instant::now() + MAX_SEARCH_TIME;
    let mut remaining = MAX_BYTES;
    let mut response_bytes = 0;
    let mut matches = Vec::new();
    let mut buffer = Vec::new();
    let truncated = search.walk(files, deadline, |path, metadata| {
        if !metadata.is_file() {
            return Ok(true);
        }
        let file = match files.open_guarded_read(path) {
            Ok(file) => file,
            Err(RuntimeError::WorkspaceRead {
                code: "FILE_NOT_FOUND" | "SECRET_ACCESS_DENIED",
                ..
            }) => {
                return Ok(true);
            }
            Err(error) => return Err(error),
        };
        let mut reader = BufReader::new(file);
        let mut line = 0;
        let mut file_matches = Vec::new();
        let mut file_response_bytes = 0;
        let mut file_truncated = false;
        loop {
            if remaining == 0 || Instant::now() >= deadline {
                return Ok(false);
            }
            buffer.clear();
            let max = remaining.min(MAX_LINE);
            let bytes = (&mut reader).take(max + 1).read_until(b'\n', &mut buffer)? as u64;
            if bytes == 0 {
                break;
            }
            if bytes > max {
                return Ok(false);
            }
            remaining -= bytes;
            line += 1;
            let text = match std::str::from_utf8(&buffer) {
                _ if contains_credentials(&buffer) => return Ok(true),
                Ok(text) if !text.contains('\0') => text.trim_end_matches(['\r', '\n']),
                _ => return Ok(true),
            };
            if matcher.as_ref().map_or_else(
                || text.contains(&request.query),
                |regex| regex.is_match(text),
            ) {
                let path = display_path(search.report_path(path));
                let bytes = path.len() + text.len();
                if matches.len() + file_matches.len() == search.limit
                    || response_bytes + file_response_bytes + bytes > MAX_RESPONSE_BYTES
                {
                    file_truncated = true;
                    continue;
                }
                file_response_bytes += bytes;
                file_matches.push(Match {
                    path,
                    line,
                    text: text.to_owned(),
                });
            }
        }
        matches.extend(file_matches);
        response_bytes += file_response_bytes;
        Ok(!file_truncated)
    })?;
    Ok(FoundText { matches, truncated })
}

fn ignored(path: &Path, directory: bool) -> bool {
    let name = path
        .file_name()
        .map(|value| value.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if directory {
        return AUTOMATICALLY_IGNORED_DIRECTORIES.contains(&name.as_str());
    }
    name == ".ds_store"
        || [
            ".map",
            ".min.js",
            ".min.css",
            ".bundle.js",
            ".bundle.css",
            ".generated",
        ]
        .iter()
        .any(|suffix| name.ends_with(suffix))
        || name.contains(".generated.")
        || name.contains(".gen.")
}

fn display_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn input(message: &str) -> RuntimeError {
    RuntimeError::Input(message.to_owned())
}
