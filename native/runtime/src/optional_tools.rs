//! Providers activated from Desktop Settings and dispatched through the native MCP host.

use std::{
    io::Read,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{
    Result, RuntimeError,
    files::WorkspaceFiles,
    mcp::{ToolContract, decode_tool, schema_tool},
    store::{Store, parse_flag, setting_from, write_setting},
};

const SETTING_PREFIX: &str = "native_provider_enabled_";
const OUTPUT_LIMIT: u64 = 64 * 1024;

pub(crate) mod browser_inspect;
mod delegation;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Provider {
    Browser,
    Office,
    Wsl,
    Codex,
}

impl Provider {
    pub const ALL: [Self; 4] = [Self::Browser, Self::Office, Self::Wsl, Self::Codex];

    pub fn key(self) -> &'static str {
        match self {
            Self::Browser => "browser",
            Self::Office => "office",
            Self::Wsl => "wsl",
            Self::Codex => "codex",
        }
    }

    fn setting(self) -> String {
        format!("{SETTING_PREFIX}{}", self.key())
    }

    pub fn supported(self) -> bool {
        self != Self::Wsl || cfg!(windows)
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Preference {
    pub provider: Provider,
    pub enabled: bool,
    pub supported: bool,
}

pub(crate) fn preferences(store: &Store) -> Result<Vec<Preference>> {
    let database = store.connection()?;
    preferences_from(&database)
}

fn preferences_from(database: &rusqlite::Connection) -> Result<Vec<Preference>> {
    Provider::ALL
        .into_iter()
        .map(|provider| {
            Ok(Preference {
                provider,
                enabled: enabled_from(database, provider)?,
                supported: provider.supported(),
            })
        })
        .collect()
}

pub(crate) fn enabled_from(database: &rusqlite::Connection, provider: Provider) -> Result<bool> {
    if !provider.supported() {
        return Ok(false);
    }
    if let Some(value) = setting_from(database, &provider.setting())? {
        return Ok(value == "on");
    }
    Ok(provider == Provider::Codex
        && setting_from(database, "codex_tools_enabled")?
            .as_deref()
            .and_then(parse_flag)
            == Some(true))
}

pub(crate) fn set_enabled(store: &Store, provider: Provider, enabled: bool) -> Result<()> {
    let database = store.connection()?;
    set_enabled_from(&database, provider, enabled)?;
    drop(database);
    store.mcp_catalog.notify_tools_changed();
    Ok(())
}

pub(crate) fn set_enabled_from(
    database: &rusqlite::Connection,
    provider: Provider,
    enabled: bool,
) -> Result<()> {
    if enabled && !provider.supported() {
        return Err(RuntimeError::Conflict(
            "This provider requires a supported host platform".to_owned(),
        ));
    }
    let flag = if enabled { "on" } else { "off" };
    if provider == Provider::Codex {
        database.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2), ('codex_tools_enabled', ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            (provider.setting(), flag, enabled.to_string()),
        )?;
        Ok(())
    } else {
        write_setting(database, &provider.setting(), flag)
    }
}

pub(crate) fn tools() -> Vec<ToolContract> {
    let mut tools = vec![
        schema_tool::<BrowserRequest>(
            "browser_open_url",
            "Open an HTTP or HTTPS address in the user's default browser.",
        ),
        schema_tool::<OfficeRequest>(
            "office_list_worksheets",
            "List worksheets in a workspace Excel workbook using its Open XML metadata.",
        ),
        schema_tool::<WorkspaceRequest>(
            "wsl_status",
            "List the registered WSL distributions on the Windows host.",
        ),
        schema_tool::<WorkspaceRequest>(
            "codex_status",
            "Check the locally installed Codex CLI version.",
        ),
        schema_tool::<CodexRequest>(
            "codex_run",
            "Delegate a read-only task to the installed Codex CLI after Desktop approval.",
        ),
    ];
    tools.extend(delegation::tools());
    tools.extend(browser_inspect::tools());
    tools
}

pub(crate) fn provider(name: &str) -> Option<Provider> {
    match name {
        "browser_open_url" => Some(Provider::Browser),
        _ if browser_inspect::handles(name) => Some(Provider::Browser),
        "office_list_worksheets"
        | "docx_merge"
        | "office_status"
        | "office"
        | "office_excel"
        | "office_word"
        | "office_ppt"
        | "office_powerpoint"
        | "office_batch"
        | "office_convert"
        | "office_visio"
        | "office_contacts"
        | "office_calendar"
        | "office_tasks"
        | "office_project"
        | "office_access"
        | "office_outlook"
        | "office_publisher"
        | "inspect_workbook"
        | "render_excel_preview"
        | "compare_workbook_layout" => Some(Provider::Office),
        "wsl_status" | "wsl_exec" | "wsl_fs" => Some(Provider::Wsl),
        "codex_status" | "codex_run" => Some(Provider::Codex),
        _ if delegation::handles(name) => Some(Provider::Codex),
        _ => None,
    }
}

pub(crate) fn async_provider(name: &str) -> Option<Provider> {
    provider(name).filter(|provider| match provider {
        Provider::Office => name == "office_list_worksheets",
        Provider::Wsl => name == "wsl_status",
        _ => true,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WorkspaceRequest {
    workspace_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BrowserRequest {
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 2048))]
    url: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OfficeRequest {
    workspace_id: Option<String>,
    path: PathBuf,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CodexRequest {
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 1024))]
    instruction: String,
    approval_id: Option<String>,
    #[serde(default, rename = "userConfirmed")]
    _user_confirmed: bool,
}

pub(crate) async fn invoke(
    store: &Arc<Store>,
    files: &WorkspaceFiles,
    actor: &str,
    route: Provider,
    name: &str,
    arguments: Map<String, Value>,
    session: &Arc<str>,
) -> Result<Value> {
    crate::mcp::tool_allowed(store, name)?;
    let workspace = &files.workspace().id;
    match route {
        Provider::Office => {
            let request: OfficeRequest = decode_tool(name, arguments)?;
            require_workspace(workspace, request.workspace_id.as_deref())?;
            office(files, request.path)
        }
        Provider::Browser if browser_inspect::handles(name) => {
            browser_inspect::invoke(store, workspace, actor, name, arguments).await
        }
        Provider::Browser => {
            let request: BrowserRequest = decode_tool(name, arguments)?;
            require_workspace(workspace, request.workspace_id.as_deref())?;
            let url = browser_url(&request.url)?;
            tokio::task::spawn_blocking(move || {
                webbrowser::open(url.as_str())?;
                Ok(json!({"opened": true}))
            })
            .await
            .map_err(|_| RuntimeError::Unavailable)?
        }
        Provider::Codex if name == "codex_run" => {
            let request: CodexRequest = decode_tool(name, arguments)?;
            require_workspace(workspace, request.workspace_id.as_deref())?;
            run_codex(store, files, actor, request).await
        }
        Provider::Codex if delegation::handles(name) => {
            delegation::invoke(store, files, actor, session, name, arguments).await
        }
        Provider::Codex | Provider::Wsl => {
            let request: WorkspaceRequest = decode_tool(name, arguments)?;
            require_workspace(workspace, request.workspace_id.as_deref())?;
            let (name, arguments) = match route {
                Provider::Wsl => ("wsl", &["--list", "--quiet"][..]),
                Provider::Codex => ("codex", &["--version"][..]),
                _ => unreachable!(),
            };
            let executable = discover(name).ok_or_else(|| {
                RuntimeError::NotFound(format!("The {name} executable could not be found"))
            })?;
            let output =
                run_command(&executable, arguments, None, None, Duration::from_secs(7)).await?;
            if route == Provider::Wsl {
                let rows: Vec<_> = output
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .take(100)
                    .collect();
                Ok(json!({"available": true, "distributions": rows}))
            } else {
                Ok(json!({"available": true, "version": output.trim()}))
            }
        }
    }
}

const CODEX_EXEC_ARGS: &[&str] = &[
    "exec",
    "--sandbox",
    "read-only",
    "--ignore-user-config",
    "--ephemeral",
    "-",
];

fn checked_instruction(instruction: &str) -> Result<&str> {
    if instruction.trim().is_empty()
        || instruction.len() > 1024
        || instruction
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err(RuntimeError::Input(
            "Choose a short, readable Codex instruction".to_owned(),
        ));
    }
    Ok(instruction.trim())
}

async fn run_codex(
    store: &Store,
    files: &WorkspaceFiles,
    actor: &str,
    request: CodexRequest,
) -> Result<Value> {
    let instruction = checked_instruction(&request.instruction)?;
    let executable = discover("codex").ok_or_else(|| {
        RuntimeError::NotFound("The Codex executable could not be found".to_owned())
    })?;
    let cwd = &files.workspace().real_root_path;
    let target = format!("{}\n{instruction}", cwd.display());
    let digest = Sha256::digest(format!(
        "codex_read_only:{}\0{target}",
        executable.display()
    ));
    crate::file_edit::authorize_action(
        store,
        &files.workspace().id,
        actor,
        "codex_run",
        &target,
        &hex::encode(digest),
        request.approval_id.as_deref(),
    )?;
    let result = run_command(
        &executable,
        CODEX_EXEC_ARGS,
        Some(cwd),
        Some(instruction),
        Duration::from_secs(40),
    )
    .await?;
    Ok(json!({ "state": "completed", "sandboxMode": "read-only", "output": result.trim() }))
}

fn require_workspace(workspace: &str, requested: Option<&str>) -> Result<()> {
    if requested.is_some_and(|requested| requested != workspace) {
        return Err(RuntimeError::Denied(
            "Choose the active workspace".to_owned(),
        ));
    }
    Ok(())
}

fn browser_url(input: &str) -> Result<reqwest::Url> {
    let invalid = || {
        RuntimeError::Input("Choose an HTTP or HTTPS URL without embedded credentials".to_owned())
    };
    if input.len() > 2048 || input.chars().any(char::is_control) {
        return Err(invalid());
    }
    let url = reqwest::Url::parse(input).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid());
    }
    Ok(url)
}

fn office(files: &WorkspaceFiles, input: PathBuf) -> Result<Value> {
    const MAX_WORKBOOK: u64 = 64 * 1024 * 1024;
    const MAX_METADATA: u64 = 512 * 1024;
    let relative = files.scoped_path(&input)?;
    if !relative
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("xlsx"))
    {
        return Err(RuntimeError::Input(
            "Choose an Excel .xlsx workbook".to_owned(),
        ));
    }
    let source = files.open_regular_file(relative)?;
    if source.metadata()?.len() > MAX_WORKBOOK {
        return Err(RuntimeError::Limit(
            "The workbook exceeds the metadata inspection limit".to_owned(),
        ));
    }
    let mut archive = zip::ZipArchive::new(source)
        .map_err(|_| RuntimeError::Input("The workbook archive could not be opened".to_owned()))?;
    let metadata = archive
        .by_name("xl/workbook.xml")
        .map_err(|_| RuntimeError::Input("The workbook metadata is missing".to_owned()))?;
    if metadata.size() > MAX_METADATA {
        return Err(RuntimeError::Limit(
            "The workbook metadata is too large".to_owned(),
        ));
    }
    let mut xml = String::new();
    metadata.take(MAX_METADATA + 1).read_to_string(&mut xml)?;
    if xml.len() as u64 > MAX_METADATA {
        return Err(RuntimeError::Limit(
            "The workbook metadata is too large".to_owned(),
        ));
    }
    let options = roxmltree::ParsingOptions {
        nodes_limit: 16_384,
        ..Default::default()
    };
    let document = roxmltree::Document::parse_with_options(&xml, options)
        .map_err(|_| RuntimeError::Input("The workbook metadata is invalid".to_owned()))?;
    let root = document.root_element();
    let namespace = root.tag_name().namespace();
    if root.tag_name().name() != "workbook"
        || !matches!(
            namespace,
            Some(
                "http://schemas.openxmlformats.org/spreadsheetml/2006/main"
                    | "http://purl.oclc.org/ooxml/spreadsheetml/main"
            )
        )
    {
        return Err(RuntimeError::Input(
            "The workbook does not use the Excel Open XML format".to_owned(),
        ));
    }
    let worksheets: Vec<_> = root
        .children()
        .find(|node| node.has_tag_name((namespace.unwrap_or_default(), "sheets")))
        .into_iter()
        .flat_map(|sheets| sheets.children())
        .filter(|node| node.has_tag_name((namespace.unwrap_or_default(), "sheet")))
        .filter_map(|node| node.attribute("name"))
        .take(257)
        .collect();
    let truncated = worksheets.len() > 256;
    Ok(
        json!({ "path": relative, "sheets": worksheets.into_iter().take(256).collect::<Vec<_>>(), "truncated": truncated }),
    )
}

pub(crate) fn discover(name: &str) -> Option<PathBuf> {
    let filename = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    if cfg!(windows) && name == "wsl" {
        let path = PathBuf::from(std::env::var_os("SystemRoot")?)
            .join("System32")
            .join(&filename);
        return path.is_file().then_some(path);
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|path| path.is_absolute())
        .filter_map(|path| dunce::canonicalize(path.join(&filename)).ok())
        .find(|path| path.is_file())
}

async fn run_command(
    executable: &Path,
    arguments: &[&str],
    cwd: Option<&Path>,
    input: Option<&str>,
    deadline: Duration,
) -> Result<String> {
    let mut command = tokio::process::Command::new(executable);
    command
        .args(arguments)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let mut child = command.spawn()?;
    let mut output = child
        .stdout
        .take()
        .ok_or(RuntimeError::Unavailable)?
        .take(OUTPUT_LIMIT + 1);
    let data = tokio::time::timeout(deadline, async {
        if let Some(input) = input {
            let mut stream = child.stdin.take().ok_or(RuntimeError::Unavailable)?;
            stream.write_all(input.as_bytes()).await?;
            stream.shutdown().await?;
        }
        let mut body = Vec::new();
        output.read_to_end(&mut body).await?;
        if body.len() as u64 > OUTPUT_LIMIT {
            return Err(RuntimeError::Limit(
                "The provider response is too large".to_owned(),
            ));
        }
        if !child.wait().await?.success() {
            return Err(RuntimeError::Conflict(
                "The provider did not respond successfully".to_owned(),
            ));
        }
        Ok(body)
    })
    .await
    .map_err(|_| {
        RuntimeError::Conflict("The provider did not respond before the deadline".to_owned())
    })??;
    if data.starts_with(&[0xff, 0xfe]) || data.get(1) == Some(&0) {
        let bytes = data.strip_prefix(&[0xff, 0xfe]).unwrap_or(&data);
        let (units, trailing) = bytes.as_chunks::<2>();
        if !trailing.is_empty() {
            return Err(RuntimeError::Input(
                "Provider returned invalid UTF-16".to_owned(),
            ));
        }
        let wide = units
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect::<Vec<_>>();
        return String::from_utf16(&wide)
            .map_err(|_| RuntimeError::Input("Provider returned invalid text".to_owned()));
    }
    String::from_utf8(data)
        .map_err(|_| RuntimeError::Input("Provider returned invalid text".to_owned()))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn the_optional_workbook_reader_returns_names_without_opening_office() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let files = WorkspaceFiles::open(store.register_workspace(project.path())?)?;
        assert!(preferences(&store)?.iter().all(|entry| !entry.enabled));
        set_enabled(&store, Provider::Office, true)?;
        assert!(
            preferences(&store)?
                .iter()
                .any(|entry| entry.provider == Provider::Office && entry.enabled)
        );

        let destination = std::fs::File::create(project.path().join("book.xlsx"))?;
        let mut archive = zip::ZipWriter::new(destination);
        archive
            .start_file("xl/workbook.xml", zip::write::SimpleFileOptions::default())
            .map_err(std::io::Error::other)?;
        archive.write_all(
            concat!(
                "<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">",
                "<sheets><sheet name=\"บัญชี &amp; สรุป\"/></sheets></workbook>"
            )
            .as_bytes(),
        )?;
        archive.finish().map_err(std::io::Error::other)?;
        assert_eq!(
            office(&files, "book.xlsx".into())?["sheets"],
            json!(["บัญชี & สรุป"])
        );
        assert!(office(&files, "../book.xlsx".into()).is_err());
        assert!(browser_url("file:///C:/Windows").is_err());
        assert!(browser_url("https://name:password@example.org/").is_err());
        assert_eq!(
            browser_url("https://example.org/")?.host_str(),
            Some("example.org")
        );
        Ok(())
    }
}
