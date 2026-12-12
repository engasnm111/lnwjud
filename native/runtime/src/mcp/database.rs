//! Bounded reads of standalone SQLite workspace files. SQLite only receives
//! an immutable byte snapshot. Query syntax and all identifiers are host-owned.

use rusqlite::{
    Connection, MAIN_DB,
    config::DbConfig,
    limits::Limit,
    params_from_iter,
    types::{Value as Parameter, ValueRef},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use super::{McpHost, ToolContract, decode_tool, policy::Permission, workspace_files::read_tool};
use crate::{
    Result, RuntimeError,
    desktop_ext::sensitive_diagnostic,
    files::{self, secret_access_denied},
};

const MAX_DATABASE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_RESULT_BYTES: usize = 256 * 1024;
const MAX_COLUMNS: usize = 128;
const MAX_SCHEMA_ROWS: usize = 256;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Inspect {
    workspace_id: Option<String>,
    /// A standalone .db, .sqlite or .sqlite3 file inside this project.
    #[serde(alias = "path", alias = "database")]
    target: PathBuf,
    #[schemars(range(min = 1, max = 32))]
    limit: Option<usize>,
    offset: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(untagged)]
enum Scalar {
    Integer(i64),
    Real(f64),
    Boolean(bool),
    Text(String),
    Null(()),
}

impl Scalar {
    fn parameter(&self) -> Result<Parameter> {
        match self {
            Self::Integer(value) => Ok(Parameter::Integer(*value)),
            Self::Real(value) if value.is_finite() => Ok(Parameter::Real(*value)),
            Self::Boolean(value) => Ok(Parameter::Integer(i64::from(*value))),
            Self::Text(value) if value.len() <= 1024 && !value.contains('\0') => {
                if sensitive_diagnostic(value) {
                    return Err(secret_access_denied());
                }
                Ok(Parameter::Text(value.clone()))
            }
            Self::Null(()) => Ok(Parameter::Null),
            _ => Err(invalid("Use finite numbers or short text filters")),
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Query {
    workspace_id: Option<String>,
    #[serde(alias = "path", alias = "database")]
    target: PathBuf,
    table: String,
    /// Choose named columns from db_inspect. No wildcard or expressions.
    #[schemars(length(min = 1, max = 32))]
    columns: Vec<String>,
    /// Exact matches combined with AND. Null tests for SQL NULL.
    #[serde(default)]
    filters: BTreeMap<String, Scalar>,
    #[serde(alias = "max_rows", alias = "maxRows")]
    #[schemars(range(min = 1, max = 100))]
    limit: Option<usize>,
    #[schemars(range(max = 10000))]
    offset: Option<usize>,
    /// Optional digest returned by db_inspect or a previous page.
    snapshot_sha256: Option<String>,
}

pub(super) fn tools() -> Vec<ToolContract> {
    vec![
        read_tool::<Inspect>(
            "db_inspect",
            "List ordinary SQLite tables and safe column names in a standalone workspace file up to 16 MiB. No SQL definitions or stored values are returned.",
        ),
        read_tool::<Query>(
            "db_query",
            "Read named columns of an inspected SQLite table using typed equality filters and bounded pages. Use snapshotSha256 to detect changes. SQL text, hidden fields and binary data are rejected.",
        ),
    ]
}

pub(super) fn permission(name: &str) -> Option<Permission> {
    matches!(name, "db_inspect" | "db_query").then_some(Permission::Read)
}

pub(super) fn invoke(host: &McpHost, name: &str, arguments: Map<String, Value>) -> Result<Value> {
    let result = match name {
        "db_inspect" => {
            let input: Inspect = decode_tool(name, arguments)?;
            host.check_workspace(input.workspace_id.as_deref())?;
            inspect(host, input)
        }
        "db_query" => {
            let input: Query = decode_tool(name, arguments)?;
            host.check_workspace(input.workspace_id.as_deref())?;
            query(host, input)
        }
        _ => Err(RuntimeError::NotFound("Unknown database tool".into())),
    };
    // SQLite diagnostics can include attacker-controlled schema text and raw
    // identifiers. Keep them out of both the response and the activity log.
    result.map_err(|error| match error {
        RuntimeError::Database(_) => {
            invalid("SQLite snapshot is invalid, unsupported or exceeds the query budget")
        }
        error => error,
    })
}

fn invalid(message: &str) -> RuntimeError {
    RuntimeError::Input(message.to_owned())
}
fn too_large() -> RuntimeError {
    RuntimeError::Limit("Database, schema or result exceeds the read limit".into())
}
fn busy() -> RuntimeError {
    RuntimeError::Conflict(
        "Use a closed, standalone SQLite copy with no pending journal or WAL".into(),
    )
}

fn check_path(path: &Path) -> Result<()> {
    if !path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "sqlite" | "sqlite3" | "db"))
    {
        return Err(invalid("Choose a .sqlite, .sqlite3 or .db workspace file"));
    }
    for part in path.iter() {
        let name = part.to_string_lossy().to_ascii_lowercase();
        if name.starts_with('.')
            || sensitive_diagnostic(&name)
            || matches!(
                name.as_str(),
                "lnwjud.sqlite" | "key4.db" | "key3.db" | "web data" | "login data"
            )
            || [
                "logins",
                "oauth",
                "auth_sessions",
                "sessionstore",
                "auth.db",
                "auth.sqlite",
                "keychain",
                "vault",
            ]
            .iter()
            .any(|needle| name.contains(needle))
        {
            return Err(secret_access_denied());
        }
    }
    Ok(())
}

fn check_journal(host: &McpHost, path: &Path) -> Result<()> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        match host.files.directory().symlink_metadata(&sidecar) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err(busy()),
        }
    }
    Ok(())
}

struct Snapshot {
    db: Connection,
    digest: String,
    target: PathBuf,
}

fn snapshot(host: &McpHost, path: &Path) -> Result<Snapshot> {
    let target = host.files.read_input_path(path, false)?;
    check_path(&target)?;
    let canonical = host.files.canonical_read_path(&target)?;
    check_path(&canonical)?;
    if canonical != target {
        return Err(files::read_path_denied());
    }
    check_journal(host, &canonical)?;
    let mut file = host.files.open_guarded_read(&canonical)?;
    let before = file.metadata()?;
    if before.len() > MAX_DATABASE_BYTES {
        return Err(too_large());
    }
    if before.len() < 512 {
        return Err(invalid("Expected a SQLite 3 database"));
    }
    let mut bytes = Vec::with_capacity(before.len() as usize);
    (&mut file)
        .take(MAX_DATABASE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != before.len() {
        return Err(busy());
    }
    if !bytes.starts_with(b"SQLite format 3\0") {
        return Err(invalid("Expected a SQLite 3 database"));
    }
    if bytes[18] != 1 || bytes[19] != 1 {
        return Err(busy());
    }
    let page_size = match u16::from_be_bytes([bytes[16], bytes[17]]) {
        1 => 65536usize,
        value if value >= 512 && value.is_power_of_two() => usize::from(value),
        _ => return Err(invalid("Invalid SQLite page size")),
    };
    if !bytes.len().is_multiple_of(page_size) {
        return Err(invalid("Incomplete SQLite page"));
    }
    let mut header = [0_u8; 100];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut header)?;
    let after = file.metadata()?;
    if header != bytes[..100]
        || after.len() != before.len()
        || before.modified()? != after.modified()?
    {
        return Err(busy());
    }
    check_journal(host, &canonical)?;
    if files::contains_credentials(&bytes) {
        return Err(secret_access_denied());
    }
    let digest = hex::encode(Sha256::digest(&bytes));
    let mut db = Connection::open_in_memory()?;
    db.deserialize_read_exact(MAIN_DB, &bytes[..], bytes.len(), true)?;
    drop(bytes);
    for (setting, enabled) in [
        (DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true),
        (DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false),
        (DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false),
        (DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW, false),
        (DbConfig::SQLITE_DBCONFIG_DQS_DML, false),
    ] {
        db.set_db_config(setting, enabled)?;
    }
    for (setting, value) in [
        (Limit::SQLITE_LIMIT_ATTACHED, 0),
        (Limit::SQLITE_LIMIT_LENGTH, 1024 * 1024),
        (Limit::SQLITE_LIMIT_SQL_LENGTH, 32 * 1024),
        (Limit::SQLITE_LIMIT_COLUMN, MAX_COLUMNS as i32),
        (Limit::SQLITE_LIMIT_EXPR_DEPTH, 48),
        (Limit::SQLITE_LIMIT_VDBE_OP, 20000),
    ] {
        db.set_limit(setting, value)?;
    }
    let cancelled = host.cancelled.clone();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut steps = 0;
    db.progress_handler(
        1000,
        Some(move || {
            steps += 1;
            steps > 10_000 || cancelled.load(Ordering::Acquire) || Instant::now() >= deadline
        }),
    )?;
    db.execute_batch("PRAGMA temp_store=MEMORY; PRAGMA query_only=ON;")?;
    Ok(Snapshot { db, digest, target })
}

fn visible(name: &str) -> bool {
    let normalized = name.to_ascii_lowercase();
    !name.is_empty()
        && name.len() <= 128
        && name.chars().all(|c| c == '_' || c.is_alphanumeric())
        && !normalized.starts_with("sqlite_")
        && !normalized.starts_with("pragma_")
        && ![
            "login",
            "oauth",
            "auth",
            "session",
            "bearer",
            "secret",
            "jwt",
            "passhash",
            "password",
            "passwd",
            "privatekey",
            "apikey",
            "accesskey",
            "keychain",
            "salt",
            "credential",
            "cookie",
            "token",
        ]
        .iter()
        .any(|part| normalized.replace('_', "").contains(part))
        && !sensitive_diagnostic(name)
}

fn table_names(db: &Connection) -> Result<Vec<String>> {
    let mut statement = db.prepare("PRAGMA main.table_list")?;
    let mut rows = statement.query([])?;
    let mut tables = Vec::new();
    let mut count = 0;
    while let Some(row) = rows.next()? {
        count += 1;
        if count > MAX_SCHEMA_ROWS {
            return Err(too_large());
        }
        if row.get_ref(2)?.as_str().ok() != Some("table") {
            continue;
        }
        let name: String = row.get(1)?;
        if visible(&name) {
            tables.push(name);
        }
    }
    tables.sort_unstable();
    Ok(tables)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Column {
    name: String,
    affinity: &'static str,
    primary_key: bool,
    nullable: bool,
}

// Identifiers are read from SQLite metadata and validated by visible().
// Schema declarations, default expressions and generated columns never leave this process.
fn columns(db: &Connection, table: &str) -> Result<Vec<Column>> {
    if !visible(table) {
        return Err(invalid("Choose an ordinary table returned by db_inspect"));
    }
    let mut stmt = db.prepare(&format!("PRAGMA main.table_xinfo(\"{table}\")"))?;
    let mut rows = stmt.query([])?;
    let mut fields = Vec::new();
    while let Some(r) = rows.next()? {
        let name: String = r.get(1)?;
        if r.get::<_, i64>(6)? != 0 || !visible(&name) {
            continue;
        }
        let declared = r.get::<_, String>(2)?.to_ascii_uppercase();
        let affinity = if declared.contains("INT") {
            "integer"
        } else if ["CHAR", "CLOB", "TEXT"]
            .iter()
            .any(|t| declared.contains(t))
        {
            "text"
        } else if declared.contains("BLOB") {
            continue;
        } else if declared.is_empty() {
            "untyped"
        } else if ["REAL", "FLOA", "DOUB"]
            .iter()
            .any(|t| declared.contains(t))
        {
            "real"
        } else {
            "numeric"
        };
        fields.push(Column {
            name,
            affinity,
            primary_key: r.get::<_, i64>(5)? > 0,
            nullable: r.get::<_, i64>(3)? == 0,
        });
    }
    Ok(fields)
}

fn inspect(host: &McpHost, input: Inspect) -> Result<Value> {
    let count = input.limit.unwrap_or(16);
    let offset = input.offset.unwrap_or(0);
    if !(1..=32).contains(&count) || offset > MAX_SCHEMA_ROWS {
        return Err(invalid("Choose a page of 1 to 32 tables"));
    }
    let snapshot = snapshot(host, &input.target)?;
    let names = table_names(&snapshot.db)?;
    let mut tables = Vec::new();
    let mut bytes = 0;
    for name in names.iter().skip(offset).take(count) {
        let row = json!({"name":name,"columns":columns(&snapshot.db,name)?});
        bytes += row.to_string().len();
        if bytes > MAX_RESULT_BYTES {
            break;
        }
        tables.push(row);
    }
    let end = offset + tables.len();
    Ok(
        json!({"tool":"db_inspect","target":snapshot.target,"snapshotSha256":snapshot.digest,
        "tables":tables,"nextOffset":(end<names.len()).then_some(end),"readOnly":true}),
    )
}

fn field<'a>(fields: &'a [Column], name: &str) -> Result<&'a str> {
    fields
        .iter()
        .find(|c| c.name == name)
        .map(|c| c.name.as_str())
        .ok_or_else(|| invalid("Choose a visible column returned by db_inspect"))
}

fn cell(raw: ValueRef<'_>) -> Result<Value> {
    match raw {
        ValueRef::Null => Ok(Value::Null),
        ValueRef::Integer(n) if n.unsigned_abs() > 9_007_199_254_740_991 => {
            Ok(json!(n.to_string()))
        }
        ValueRef::Integer(n) => Ok(json!(n)),
        ValueRef::Real(n) if n.is_finite() => Ok(json!(n)),
        ValueRef::Text(bytes) => {
            if bytes.len() > 8192 {
                return Err(too_large());
            }
            let value = std::str::from_utf8(bytes).map_err(|_| invalid("Expected UTF-8 text"))?;
            if sensitive_diagnostic(value) {
                return Err(secret_access_denied());
            }
            Ok(json!(value))
        }
        _ => Err(invalid("Choose columns with scalar SQLite values")),
    }
}

fn query(host: &McpHost, input: Query) -> Result<Value> {
    let count = input.limit.unwrap_or(25);
    let offset = input.offset.unwrap_or(0);
    if !(1..=100).contains(&count)
        || offset > 10_000
        || input.filters.len() > 8
        || !(1..=32).contains(&input.columns.len())
        || input.columns.iter().collect::<HashSet<_>>().len() != input.columns.len()
    {
        return Err(invalid(
            "Choose 1 to 32 distinct columns, up to eight filters and 1 to 100 rows",
        ));
    }
    let snapshot = snapshot(host, &input.target)?;
    if input
        .snapshot_sha256
        .as_deref()
        .is_some_and(|d| d != snapshot.digest)
    {
        return Err(RuntimeError::Conflict(
            "Database changed. Inspect it again before continuing".into(),
        ));
    }
    let names = table_names(&snapshot.db)?;
    let table = names
        .iter()
        .find(|name| **name == input.table)
        .ok_or_else(|| invalid("Choose an ordinary table returned by db_inspect"))?;
    let fields = columns(&snapshot.db, table)?;
    let projection = input
        .columns
        .iter()
        .map(|name| field(&fields, name).map(|id| format!("\"{id}\"")))
        .collect::<Result<Vec<_>>>()?
        .join(",");
    let mut sql = format!("SELECT {projection} FROM main.\"{table}\" NOT INDEXED");
    let mut params = Vec::new();
    for (name, value) in &input.filters {
        let field = field(&fields, name)?;
        sql.push_str(if params.is_empty() {
            " WHERE "
        } else {
            " AND "
        });
        sql.push_str(&format!("\"{field}\" IS ?"));
        params.push(value.parameter()?);
    }
    sql.push_str(" LIMIT ? OFFSET ?");
    params.push(Parameter::Integer(count as i64 + 1));
    params.push(Parameter::Integer(offset as i64));
    let mut statement = snapshot.db.prepare(&sql)?;
    if !statement.readonly() {
        return Err(invalid("Expected a read-only query"));
    }
    let mut rows = statement.query(params_from_iter(params))?;
    let mut result = Vec::new();
    let mut truncated = false;
    let mut bytes = 0;
    while let Some(row) = rows.next()? {
        if result.len() == count {
            truncated = true;
            break;
        }
        let mut item = Map::new();
        for (index, name) in input.columns.iter().enumerate() {
            item.insert(name.clone(), cell(row.get_ref(index)?)?);
        }
        bytes += Value::Object(item.clone()).to_string().len();
        if bytes > MAX_RESULT_BYTES {
            if result.is_empty() {
                return Err(too_large());
            }
            truncated = true;
            break;
        }
        result.push(item);
    }
    let next = offset + result.len();
    Ok(
        json!({"tool":"db_query","target":snapshot.target,"snapshotSha256":snapshot.digest,"readOnly":true,
        "columns":input.columns,"rows":result.len(),"truncated":truncated,"result":result,
        "nextOffset":(truncated && next<=10_000).then_some(next)}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{files::WorkspaceFiles, store::Store};

    #[test]
    fn metadata_controls_projection_and_values_are_bound() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let root = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let path = root.path().join("fixture.sqlite");
        {
            let db = Connection::open(&path)?;
            db.execute_batch(
                "CREATE TABLE inventory(id INTEGER PRIMARY KEY,title TEXT,api_key TEXT);
                INSERT INTO inventory VALUES(1,'one','private'),(2,'two','private');
                CREATE VIEW report AS SELECT * FROM inventory;
                CREATE TABLE sessions(name TEXT);",
            )?;
        }
        let workspace = store.register_workspace(root.path())?;
        let host = McpHost::new(WorkspaceFiles::open(workspace)?, store, "desktop-mcp-http");
        let run =
            |name: &str, input: Value| invoke(&host, name, input.as_object().unwrap().clone());
        let original = std::fs::read(&path)?;
        let meta = run("db_inspect", json!({"target":"fixture.sqlite"}))?;
        assert_eq!(meta["tables"].as_array().unwrap().len(), 1);
        assert_eq!(meta["tables"][0]["columns"].as_array().unwrap().len(), 2);
        let request = json!({"target":"fixture.sqlite","table":"inventory","columns":["title"],"filters":{"id":2}});
        assert_eq!(
            run("db_query", request.clone())?["result"],
            json!([{"title":"two"}])
        );
        let mut modified = request.clone();
        modified["filters"] = json!({"title":"' OR 1=1"});
        assert_eq!(run("db_query", modified)?["rows"], 0);
        for (key, value) in [
            ("columns", json!(["api_key"])),
            ("table", json!("report")),
            ("sql", json!("SELECT 1")),
            ("snapshotSha256", json!("old")),
            ("filters", json!({"api_key":"private"})),
            ("workspaceId", json!("other")),
        ] {
            let mut input = request.clone();
            input[key] = value;
            assert!(run("db_query", input).is_err());
        }
        std::fs::write(root.path().join("fixture.sqlite-wal"), b"busy")?;
        assert!(matches!(
            run("db_query", request),
            Err(RuntimeError::Conflict(_))
        ));
        assert_eq!(std::fs::read(path)?, original);
        Ok(())
    }
}
