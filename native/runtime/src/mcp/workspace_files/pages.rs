use crate::mcp::ToolContract;
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use cap_std::{fs::File, time::SystemTime};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{apply, checked_workspace, output, read_file, read_tool, too_large};
use crate::{
    Result, RuntimeError,
    files::{
        MAX_READ_BYTES, WorkspaceFiles, contains_credentials, read_io_error, secret_access_denied,
    },
    store::Store,
};

const DEFAULT_PAGE_SIZE: usize = 200;
const MAX_PAGE_SIZE: usize = 5_000;
const MAX_TARGET_BYTES: usize = 8 * 1024 * 1024;
const MAX_SCAN_BYTES: u64 = 128 * 1024 * 1024;
const SCAN_TIMEOUT: Duration = Duration::from_secs(10);
const EXPIRY: Duration = Duration::from_secs(10 * 60);
const MAX_CONTINUATIONS: usize = 32;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PageRequest {
    #[schemars(length(min = 1, max = 128))]
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 4096))]
    path: String,
    #[schemars(range(min = 1))]
    start_line: Option<u64>,
    #[schemars(range(min = 1, max = 5000))]
    page_size: Option<usize>,
    #[schemars(range(min = 1, max = 8388608))]
    response_target_bytes: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ContinueRequest {
    #[schemars(length(min = 1, max = 128))]
    continuation_token: String,
    #[schemars(range(min = 1, max = 5000))]
    page_size: Option<usize>,
}

struct Page {
    path: PathBuf,
    start_line: u64,
    page_size: usize,
    target_bytes: Option<usize>,
    offset: u64,
    version: Option<FileVersion>,
}

#[derive(PartialEq, Eq)]
struct FileVersion {
    len: u64,
    modified: Option<SystemTime>,
}

struct Cursor {
    token: Uuid,
    profile: PathBuf,
    workspace: String,
    session: String,
    expires: Instant,
    page: Page,
}

pub(super) fn tools() -> [ToolContract; 2] {
    [
        read_tool::<PageRequest>(
            "read_file_page",
            "Read a bounded file page with a continuation token.",
        ),
        read_tool::<ContinueRequest>(
            "read_file_page_continue",
            "Read the next page in the same MCP session.",
        ),
    ]
}

pub(super) fn invoke(
    name: &str,
    arguments: &Map<String, Value>,
    files: &WorkspaceFiles,
    store: &Store,
    session: &str,
) -> Option<Result<Value>> {
    match name {
        "read_file_page" => Some(apply::<PageRequest>(name, arguments, |request| {
            checked_workspace(files, request.workspace_id.as_deref())?;
            let start_line = request.start_line.unwrap_or(1);
            if start_line == 0 || request.path.trim().is_empty() {
                return Err(RuntimeError::Input("Invalid file page range".to_owned()));
            }
            let target_bytes = request.response_target_bytes;
            if target_bytes.is_some_and(|bytes| !(1..=MAX_TARGET_BYTES).contains(&bytes)) {
                return Err(RuntimeError::Input(
                    "Invalid file page byte target".to_owned(),
                ));
            }
            let path = files.read_input_path(Path::new(&request.path), false)?;
            let page = Page {
                path,
                start_line,
                page_size: checked_page_size(request.page_size.unwrap_or(DEFAULT_PAGE_SIZE))?,
                target_bytes,
                offset: 0,
                version: None,
            };
            read_at(files, store, session, page)
        })),
        "read_file_page_continue" => Some(apply::<ContinueRequest>(name, arguments, |request| {
            let token =
                Uuid::parse_str(request.continuation_token.trim()).map_err(|_| invalid_token())?;
            let mut page = consume(files, store, session, token)?;
            if let Some(page_size) = request.page_size {
                page.page_size = checked_page_size(page_size)?;
            }
            read_at(files, store, session, page)
        })),
        _ => None,
    }
}

fn read_at(files: &WorkspaceFiles, store: &Store, session: &str, page: Page) -> Result<Value> {
    let file = files.open_guarded_read(&page.path)?;
    let metadata = file.metadata().map_err(read_io_error)?;
    let version = FileVersion {
        len: metadata.len(),
        modified: metadata.modified().ok(),
    };
    if page.version.as_ref().is_some_and(|old| old != &version) {
        return Err(RuntimeError::Conflict(
            "The file changed between pages. Read the first page again.".to_owned(),
        ));
    }

    let mut scanner = PageScan::new(file);
    if page.offset > 0 {
        scanner
            .reader
            .seek(SeekFrom::Start(page.offset))
            .map_err(read_io_error)?;
    } else {
        let head = scanner.reader.fill_buf().map_err(read_io_error)?;
        if head.contains(&0)
            || std::str::from_utf8(head).is_err_and(|error| error.error_len().is_some())
        {
            let path = page.path.to_str().ok_or(RuntimeError::Unavailable)?;
            let mut value = output(read_file(files, path, None, None)?)?;
            value["hasMore"] = false.into();
            return Ok(value);
        }
        for _ in 1..page.start_line {
            if scanner.next_line()?.is_empty() {
                return Err(RuntimeError::Input(
                    "Line range is outside the file".to_owned(),
                ));
            }
        }
    }

    let mut selected = String::new();
    let mut offset = scanner.reader.stream_position().map_err(read_io_error)?;
    let mut line_ends = Vec::with_capacity(page.page_size);
    let mut pending_line = false;
    for _ in 0..page.page_size {
        let line = scanner.next_line()?;
        if line.is_empty() {
            break;
        }
        if selected.len() + line.len() > MAX_READ_BYTES as usize {
            pending_line = true;
            break;
        }
        if contains_credentials(line) {
            return Err(secret_access_denied());
        }
        if line.contains(&0) {
            return Err(binary_page());
        }
        selected.push_str(std::str::from_utf8(line).map_err(|_| binary_page())?);
        offset += line.len() as u64;
        line_ends.push(offset);
    }
    if line_ends.is_empty() && page.start_line > 1 {
        return Err(RuntimeError::Input(
            "Line range is outside the file".to_owned(),
        ));
    }
    let has_tail = pending_line || !scanner.reader.fill_buf().map_err(read_io_error)?.is_empty();
    if line_count(&selected) > page.page_size {
        selected = selected
            .split('\n')
            .take(page.page_size)
            .map(trim_line)
            .collect::<Vec<_>>()
            .join("\n");
    }
    let (content, returned) = match page.target_bytes.filter(|target| selected.len() > *target) {
        Some(target) => shorten_to_target(&selected, target),
        None => {
            let count = line_count(&selected);
            (selected, count)
        }
    };
    let end_line = page.start_line + returned.saturating_sub(1) as u64;
    let has_more = has_tail || returned.max(1) < line_ends.len();
    let mut result = json!({
        "path": page.path, "startLine": page.start_line, "endLine": end_line,
        "encoding": "utf8", "mimeType": "text/plain", "byteLength": content.len(),
        "content": content, "hasMore": has_more,
    });
    if has_more {
        let next_offset = line_ends
            .get(returned.max(1) - 1)
            .ok_or(RuntimeError::Unavailable)?;
        let next = Page {
            start_line: end_line + 1,
            offset: *next_offset,
            version: Some(version),
            ..page
        };
        result["continuationToken"] = remember(files, store, session, next)?.to_string().into();
    }
    Ok(result)
}

struct PageScan {
    reader: BufReader<File>,
    buffer: Vec<u8>,
    remaining: u64,
    deadline: Instant,
}

impl PageScan {
    fn new(file: File) -> Self {
        Self {
            reader: BufReader::new(file),
            buffer: Vec::new(),
            remaining: MAX_SCAN_BYTES,
            deadline: Instant::now() + SCAN_TIMEOUT,
        }
    }

    fn next_line(&mut self) -> Result<&[u8]> {
        if self.remaining == 0 || Instant::now() >= self.deadline {
            return Err(too_large());
        }
        self.buffer.clear();
        let max_line = self.remaining.min(MAX_READ_BYTES);
        let read = (&mut self.reader)
            .take(max_line + 1)
            .read_until(b'\n', &mut self.buffer)
            .map_err(read_io_error)? as u64;
        if read > max_line {
            return Err(too_large());
        }
        self.remaining -= read;
        Ok(&self.buffer)
    }
}

fn line_count(content: &str) -> usize {
    if content.is_empty() {
        0
    } else {
        content
            .strip_suffix('\n')
            .unwrap_or(content)
            .split('\n')
            .count()
    }
}

fn trim_line(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

fn shorten_to_target(content: &str, target: usize) -> (String, usize) {
    let mut selected = String::new();
    let mut count = 0;
    for line in content.split('\n').map(trim_line) {
        let separator = usize::from(!selected.is_empty());
        if count > 0 && selected.len() + separator + line.len() > target {
            break;
        }
        if separator > 0 {
            selected.push('\n');
        }
        selected.push_str(line);
        count += 1;
        if selected.len() >= target {
            break;
        }
    }
    (selected, count)
}

fn checked_page_size(value: usize) -> Result<usize> {
    if !(1..=MAX_PAGE_SIZE).contains(&value) {
        return Err(RuntimeError::Input("Invalid file page size".to_owned()));
    }
    Ok(value)
}

fn binary_page() -> RuntimeError {
    RuntimeError::WorkspaceRead {
        code: "BINARY_FILE",
        message: "Binary files cannot be read as text pages",
    }
}

fn invalid_token() -> RuntimeError {
    RuntimeError::Input("File continuation token is invalid or expired".to_owned())
}

fn continuations() -> &'static Mutex<VecDeque<Cursor>> {
    static CURSORS: OnceLock<Mutex<VecDeque<Cursor>>> = OnceLock::new();
    CURSORS.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn remember(files: &WorkspaceFiles, store: &Store, session: &str, page: Page) -> Result<Uuid> {
    let mut cursors = continuations()
        .lock()
        .map_err(|_| RuntimeError::Unavailable)?;
    let now = Instant::now();
    cursors.retain(|cursor| now < cursor.expires);
    if cursors.len() == MAX_CONTINUATIONS {
        cursors.pop_front();
    }
    let token = Uuid::new_v4();
    cursors.push_back(Cursor {
        token,
        profile: store.profile_dir().to_owned(),
        workspace: files.workspace().id.clone(),
        session: session.to_owned(),
        expires: now + EXPIRY,
        page,
    });
    Ok(token)
}

fn consume(files: &WorkspaceFiles, store: &Store, session: &str, token: Uuid) -> Result<Page> {
    let mut cursors = continuations()
        .lock()
        .map_err(|_| RuntimeError::Unavailable)?;
    let now = Instant::now();
    cursors.retain(|cursor| now < cursor.expires);
    let index = cursors
        .iter()
        .position(|cursor| {
            cursor.token == token
                && cursor.session == session
                && cursor.profile == store.profile_dir()
                && cursor.workspace == files.workspace().id
        })
        .ok_or_else(invalid_token)?;
    Ok(cursors.remove(index).ok_or_else(invalid_token)?.page)
}

pub(super) fn continuation_workspace(store: &Store, session: &str, token: &str) -> Result<String> {
    let token = Uuid::parse_str(token.trim()).map_err(|_| invalid_token())?;
    let cursors = continuations()
        .lock()
        .map_err(|_| RuntimeError::Unavailable)?;
    let now = Instant::now();
    cursors
        .iter()
        .find(|cursor| {
            now < cursor.expires
                && cursor.token == token
                && cursor.session == session
                && cursor.profile == store.profile_dir()
        })
        .map(|cursor| cursor.workspace.clone())
        .ok_or_else(invalid_token)
}
