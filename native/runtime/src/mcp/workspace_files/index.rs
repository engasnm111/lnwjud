#![allow(clippy::items_after_test_module)]

use crate::mcp::ToolContract;
use std::{
    collections::HashSet,
    io::Read,
    path::Path,
    sync::{Mutex, OnceLock},
    time::{Duration, UNIX_EPOCH},
};

use cap_std::fs::Metadata;
use regex::Regex;
use rmcp::model::ToolAnnotations;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use super::{WorkspaceRequest, apply, checked_workspace, output, read_tool, schema_tool};
use crate::{
    Result, RuntimeError,
    files::{MAX_READ_BYTES, WorkspaceFiles, contains_credentials, read_io_error},
    search::visit_inventory_within,
    store::{Store, workspace_registration, write_setting},
};

const MAX_INDEX_BYTES: usize = 32 * 1024 * 1024;
const MAX_INDEX_PATHS: usize = 40_000;
const MAX_SCAN_BYTES: u64 = 512 * 1024 * 1024;
const INDEX_BUDGET: Duration = Duration::from_secs(300);

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct IndexRequest {
    #[schemars(length(min = 1, max = 128))]
    workspace_id: String,
    #[serde(default)]
    include_ignored: bool,
    #[serde(default, rename = "rebuild")]
    _rebuild: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Snapshot {
    version: u8,
    discovery_policy_revision: u8,
    workspace_id: String,
    root_path: String,
    indexed_at: String,
    pub(super) entries: Vec<Entry>,
    #[serde(default)]
    pub(super) truncated: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Entry {
    pub(super) relative_path: String,
    pub(super) kind: EntryKind,
    size: u64,
    mtime_ms: f64,
    content_hash: Option<String>,
    git_blob_sha: Option<String>,
    pub(super) language: Option<String>,
    pub(super) is_test: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    package_metadata: Option<Map<String, Value>>,
    #[serde(flatten)]
    pub(super) source: SourceSymbols,
    indexed_at: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum EntryKind {
    File,
    Directory,
    Symlink,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct SourceSymbols {
    pub(super) symbols: Vec<String>,
    pub(super) imports: Vec<String>,
    pub(super) exports: Vec<String>,
    pub(super) functions: Vec<String>,
    pub(super) classes: Vec<String>,
    pub(super) interfaces: Vec<String>,
}

pub(super) fn tools() -> [ToolContract; 2] {
    [
        schema_tool::<IndexRequest>(
            "workspace_index",
            "Build a persistent workspace index with file hashes and source symbols.",
        )
        .with_annotations(ToolAnnotations::new().read_only(false).destructive(false)),
        read_tool::<WorkspaceRequest>(
            "workspace_index_status",
            "Inspect the current persistent workspace index.",
        ),
    ]
}

pub(super) fn invoke(
    name: &str,
    arguments: &Map<String, Value>,
    files: &WorkspaceFiles,
    store: &Store,
) -> Option<Result<Value>> {
    match name {
        "workspace_index" => Some(apply::<IndexRequest>(name, arguments, |request| {
            checked_workspace(files, Some(&request.workspace_id))?;
            output(build(files, store, request.include_ignored)?)
        })),
        "workspace_index_status" => Some(apply::<WorkspaceRequest>(name, arguments, |request| {
            checked_workspace(files, Some(&request.workspace_id))?;
            status(files, store)
        })),
        _ => None,
    }
}

fn build(files: &WorkspaceFiles, store: &Store, include_ignored: bool) -> Result<Snapshot> {
    static BUILD: Mutex<()> = Mutex::new(());
    let _build = BUILD
        .try_lock()
        .map_err(|_| RuntimeError::Conflict("Another workspace index is building".to_owned()))?;

    let indexed_at = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(|_| RuntimeError::Unavailable)?;
    let mut entries = Vec::new();
    let mut scan_bytes = MAX_SCAN_BYTES;
    let mut index_bytes = 0;
    let truncated =
        visit_inventory_within(files, include_ignored, INDEX_BUDGET, |path, metadata| {
            if entries.len() >= MAX_INDEX_PATHS {
                return Ok(false);
            }
            if let Some(entry) = describe(files, path, metadata, &indexed_at, &mut scan_bytes)? {
                index_bytes += serde_json::to_vec(&entry)
                    .map_err(|_| RuntimeError::Unavailable)?
                    .len();
                if index_bytes > MAX_INDEX_BYTES {
                    return Ok(false);
                }
                entries.push(entry);
            }
            Ok(true)
        })?;

    entries.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    let workspace = files.workspace();
    let snapshot = Snapshot {
        version: 1,
        discovery_policy_revision: 2,
        workspace_id: workspace.id.clone(),
        root_path: workspace.real_root_path.to_string_lossy().into_owned(),
        indexed_at,
        entries,
        truncated,
    };
    let encoded = serde_json::to_string(&snapshot).map_err(|_| RuntimeError::Unavailable)?;
    let database = store.connection()?;
    let registration = workspace_registration(&database, &workspace.id)?;
    if registration.archived_at.is_some()
        || registration.workspace.real_root_path != workspace.real_root_path
    {
        return Err(RuntimeError::Conflict(
            "The workspace registration changed during indexing".to_owned(),
        ));
    }
    write_setting(&database, &setting_key(files), &encoded)?;
    Ok(snapshot)
}

pub(in crate::mcp) fn health(files: &WorkspaceFiles, store: &Store) -> Result<Option<String>> {
    Ok(load(files, store)?.map(|snapshot| snapshot.indexed_at))
}

fn status(files: &WorkspaceFiles, store: &Store) -> Result<Value> {
    let Some(snapshot) = load(files, store)? else {
        return Ok(json!({
            "indexed": false, "snapshot": Value::Null, "watcher": Value::Null, "generation": Value::Null,
            "freshness": "missing", "stale": Value::Null, "watcherError": Value::Null,
        }));
    };
    let identities: Vec<_> = snapshot
        .entries
        .iter()
        .map(|entry| {
            (
                &entry.relative_path,
                &entry.kind,
                entry.mtime_ms,
                entry.size,
                &entry.content_hash,
            )
        })
        .collect();
    let identity = serde_json::to_vec(&(snapshot.discovery_policy_revision, identities))
        .map_err(|_| RuntimeError::Unavailable)?;
    let generation = hex::encode(Sha256::digest(&identity));
    Ok(json!({
        "indexed": true, "snapshot": snapshot, "watcher": Value::Null, "generation": generation,
        "freshness": "unverified", "stale": Value::Null, "watcherError": Value::Null,
    }))
}

pub(super) fn load(files: &WorkspaceFiles, store: &Store) -> Result<Option<Snapshot>> {
    let Some(stored) = store.setting(&setting_key(files))? else {
        return Ok(None);
    };
    if stored.len() > MAX_INDEX_BYTES + 64 * 1024 || contains_credentials(stored.as_bytes()) {
        return Err(RuntimeError::Conflict(
            "The stored index must be rebuilt".to_owned(),
        ));
    }
    let snapshot =
        serde_json::from_str::<Snapshot>(&stored).map_err(|_| RuntimeError::Unavailable)?;
    if snapshot.version == 1 && snapshot.discovery_policy_revision == 1 {
        // Older indexes lack Rust metadata; treat them as missing until explicitly rebuilt.
        return Ok(None);
    }
    if snapshot.version != 1
        || snapshot.discovery_policy_revision != 2
        || snapshot.workspace_id != files.workspace().id
        || Path::new(&snapshot.root_path) != files.workspace().real_root_path
        || snapshot.entries.len() > MAX_INDEX_PATHS
        || snapshot.entries.iter().any(|entry| {
            let path = Path::new(&entry.relative_path);
            path.is_absolute()
                || crate::files::secret_path(path)
                || files.read_input_path(path, false).is_err()
        })
    {
        return Err(RuntimeError::Conflict(
            "The stored index must be rebuilt".to_owned(),
        ));
    }
    Ok(Some(snapshot))
}

pub(in crate::mcp) fn setting_key(files: &WorkspaceFiles) -> String {
    format!("native_workspace_index_v1:{}", files.workspace().id)
}

fn describe(
    files: &WorkspaceFiles,
    path: &Path,
    metadata: &Metadata,
    indexed_at: &str,
    remaining: &mut u64,
) -> Result<Option<Entry>> {
    let directory = metadata.is_dir();
    let relative_path = path.to_string_lossy().replace('\\', "/");
    let mut entry = Entry {
        language: (!directory)
            .then(|| language(path))
            .flatten()
            .map(str::to_owned),
        is_test: !directory && is_test_path(&relative_path),
        relative_path,
        kind: if directory {
            EntryKind::Directory
        } else if metadata.is_symlink() {
            EntryKind::Symlink
        } else {
            EntryKind::File
        },
        size: if directory { 0 } else { metadata.len() },
        mtime_ms: metadata.modified().map_or(0.0, |time| {
            match time.into_std().duration_since(UNIX_EPOCH) {
                Ok(elapsed) => elapsed.as_secs_f64() * 1_000.0,
                Err(error) => -error.duration().as_secs_f64() * 1_000.0,
            }
        }),
        content_hash: None,
        git_blob_sha: None,
        package_metadata: None,
        source: SourceSymbols::default(),
        indexed_at: indexed_at.to_owned(),
    };
    if directory {
        return Ok(Some(entry));
    }
    if metadata.is_symlink() {
        return Ok(files.canonical_read_path(path).is_ok().then_some(entry));
    }
    let file = match files.open_guarded_read(path) {
        Ok(file) => file,
        Err(RuntimeError::WorkspaceRead {
            code: "FILE_NOT_FOUND" | "SECRET_ACCESS_DENIED",
            ..
        }) => return Ok(None),
        Err(error) => return Err(error),
    };
    // Oversized entries still retain their observed path metadata.
    let max_read = MAX_READ_BYTES.min(*remaining);
    if metadata.len() > max_read {
        return Ok(Some(entry));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(max_read + 1)
        .read_to_end(&mut bytes)
        .map_err(read_io_error)?;
    if bytes.len() as u64 > max_read {
        return Err(index_limit());
    }
    *remaining -= bytes.len() as u64;
    if contains_credentials(&bytes) {
        return Ok(None);
    }
    entry.size = bytes.len() as u64;
    entry.content_hash = Some(hex::encode(Sha256::digest(&bytes)));
    entry.git_blob_sha = Some(
        git2::Oid::hash_object(git2::ObjectType::Blob, &bytes)
            .map_err(|_| RuntimeError::Unavailable)?
            .to_string(),
    );
    if !bytes.contains(&0) {
        let text = String::from_utf8_lossy(&bytes);
        entry.source = source_symbols(path, &text);
        if path
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("package.json"))
        {
            entry.package_metadata = package_metadata(&text);
        }
    }
    Ok(Some(entry))
}

pub(super) fn source_symbols(path: &Path, text: &str) -> SourceSymbols {
    static PATTERNS: OnceLock<[Regex; 12]> = OnceLock::new();
    let [symbols, functions, arrows, classes, interfaces, imports, requires, exports, rust_functions, rust_types, rust_imports, rust_exports] =
        PATTERNS.get_or_init(|| [
            r"\b(?:function|class|interface|type|const|let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)",
            r"\bfunction\s+([A-Za-z_$][A-Za-z0-9_$]*)",
            r"\b([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*(?:async\s*)?\([^)]*\)\s*=>",
            r"\bclass\s+([A-Za-z_$][A-Za-z0-9_$]*)",
            r"\binterface\s+([A-Za-z_$][A-Za-z0-9_$]*)",
            r#"\bimport[^'"\n]*from\s*['"]([^'"]+)['"]"#,
            r#"\brequire\s*\(\s*['"]([^'"]+)['"]\s*\)"#,
            r"\bexport\s+(?:default\s+)?(?:function|class|const|let|var|interface|type)?\s*([A-Za-z_$][A-Za-z0-9_$]*)?",
            r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)",
            r"\b(?:struct|enum|trait|mod|type)\s+([A-Za-z_][A-Za-z0-9_]*)",
            r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?use\s+([^;\n]+)",
            r"\bpub(?:\([^)]*\))?\s+(?:async\s+)?(?:fn|struct|enum|trait|mod|type|const|static)\s+([A-Za-z_][A-Za-z0-9_]*)",
        ].map(|pattern| Regex::new(pattern).expect("valid index pattern")));
    if language(path) == Some("rust") {
        return SourceSymbols {
            symbols: captures(text, &[rust_functions, rust_types]),
            functions: captures(text, &[rust_functions]),
            classes: captures(text, &[rust_types]),
            interfaces: Vec::new(),
            imports: captures(text, &[rust_imports]),
            exports: captures(text, &[rust_exports]),
        };
    }
    SourceSymbols {
        symbols: captures(text, &[symbols]),
        functions: captures(text, &[functions, arrows]),
        classes: captures(text, &[classes]),
        interfaces: captures(text, &[interfaces]),
        imports: captures(text, &[imports, requires]),
        exports: captures(text, &[exports]),
    }
}

#[cfg(test)]
mod rust_index_tests {
    use super::*;

    #[test]
    fn rust_source_is_indexed_as_rust_and_exports_searchable_symbols() {
        let path = Path::new("host.rs");
        let source = source_symbols(
            path,
            "use crate::store;\npub struct ProfileHost;\nimpl ProfileHost { pub fn open() {} }",
        );
        assert_eq!(language(path), Some("rust"));
        assert!(source.symbols.iter().any(|value| value == "ProfileHost"));
        assert!(source.functions.iter().any(|value| value == "open"));
        assert!(source.imports.iter().any(|value| value == "crate::store"));
        assert!(source.exports.iter().any(|value| value == "ProfileHost"));
    }
}

fn captures(text: &str, regexes: &[&Regex]) -> Vec<String> {
    let mut seen = HashSet::new();
    regexes
        .iter()
        .flat_map(|regex| regex.captures_iter(text))
        .filter_map(|matched| matched.get(1).map(|value| value.as_str()))
        .filter(|candidate| candidate.len() <= 1024 && seen.insert(*candidate))
        .take(1024)
        .map(str::to_owned)
        .collect()
}

fn package_metadata(text: &str) -> Option<Map<String, Value>> {
    let mut fields = serde_json::from_str::<Map<String, Value>>(text).ok()?;
    fields.retain(|key, value| match key.as_str() {
        "name" | "version" => value.is_string(),
        "scripts" | "dependencies" | "devDependencies" => value.is_object() || value.is_array(),
        _ => false,
    });
    Some(fields)
}

fn language(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "ts" => Some("typescript"),
        "tsx" => Some("tsx"),
        "js" | "mjs" | "cjs" => Some("javascript"),
        "jsx" => Some("jsx"),
        "py" => Some("python"),
        "rs" => Some("rust"),
        "toml" => Some("toml"),
        "json" => Some("json"),
        "md" => Some("markdown"),
        "yaml" | "yml" => Some("yaml"),
        _ => None,
    }
}

pub(super) fn is_test_path(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    path.split('/')
        .any(|part| matches!(part, "__tests__" | "tests" | "test"))
        || path
            .rsplit_once('.')
            .is_some_and(|(stem, _)| stem.ends_with(".test") || stem.ends_with(".spec"))
}

fn index_limit() -> RuntimeError {
    RuntimeError::Limit("The workspace index exceeds the bounded scan size".to_owned())
}
