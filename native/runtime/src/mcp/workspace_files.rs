use crate::mcp::ToolContract;
use std::{
    io::Read,
    path::{Path, PathBuf},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use rmcp::model::ToolAnnotations;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{Empty, decode, decode_tool, output, schema_tool};
use crate::{
    Result, RuntimeError,
    files::{
        MAX_LINE, MAX_READ_BYTES, WorkspaceFiles, contains_credentials, read_io_error,
        secret_access_denied, selected_lines,
    },
    search::{FileSearch, TextSearch, search_files, search_text},
    store::{Store, Workspace},
    workspace_tree::{TreeRequest, tree},
};

mod context;
mod graph;
pub(super) mod index;
mod navigation;
mod pages;
mod project;
#[cfg(test)]
mod tests;
mod workbooks;

const MAX_BATCH_BYTES: usize = 4 * 1024 * 1024;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WorkspaceRequest {
    #[schemars(length(min = 1, max = 128))]
    workspace_id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReadRequest {
    #[schemars(length(min = 1, max = 128))]
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 4096))]
    path: String,
    #[schemars(range(min = 1, max = 1000000))]
    start_line: Option<u32>,
    #[schemars(range(min = 1, max = 1000000))]
    end_line: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FilePart {
    #[schemars(length(min = 1, max = 4096))]
    path: String,
    #[schemars(range(min = 1, max = 1000000))]
    start_line: Option<u32>,
    #[schemars(range(min = 1, max = 1000000))]
    end_line: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReadBatch {
    #[schemars(length(min = 1, max = 128))]
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 20))]
    files: Vec<FilePart>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PartialBatch {
    #[schemars(length(min = 1, max = 128))]
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 500))]
    files: Vec<FilePart>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FileData {
    path: PathBuf,
    content: String,
    start_line: u32,
    end_line: u32,
    encoding: &'static str,
    mime_type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    byte_length: Option<usize>,
}

pub(super) fn tools() -> Vec<ToolContract> {
    let mut catalog = vec![
        read_tool::<Empty>(
            "workspace_list",
            "List the workspace authorized for this connection.",
        ),
        read_tool::<WorkspaceRequest>("workspace_info", "Read the workspace registration."),
        read_tool::<TreeRequest>("workspace_tree", "List a bounded workspace tree."),
        read_tool::<ReadRequest>(
            "read_file",
            "Read a bounded text, image or binary file inside the workspace.",
        ),
        read_tool::<ReadBatch>("read_files", "Read up to twenty guarded workspace files."),
        read_tool::<PartialBatch>(
            "read_many_files",
            "Read up to 500 paths within the shared byte budget, preserving partial results and per-file errors.",
        ),
        read_tool::<FileSearch>("search_files", "Search workspace file paths."),
        read_tool::<TextSearch>(
            "search_text",
            "Search workspace text literally by default, or by regular expression.",
        ),
    ];
    catalog.extend(pages::tools());
    catalog.extend(index::tools());
    catalog.extend(navigation::tools());
    catalog.extend(graph::tools());
    catalog.extend(context::tools());
    catalog
}

pub(super) fn office_tools() -> Vec<ToolContract> {
    workbooks::tools().into()
}

pub(super) fn read_tool<T: JsonSchema + serde::de::DeserializeOwned + 'static>(
    name: &'static str,
    description: &'static str,
) -> ToolContract {
    schema_tool::<T>(name, description)
        .with_annotations(ToolAnnotations::new().read_only(true).destructive(false))
}

pub(super) fn invoke(
    name: &str,
    arguments: &Map<String, Value>,
    files: &WorkspaceFiles,
    store: &Store,
    session_id: &str,
) -> Option<Result<Value>> {
    let result = match name {
        "workspace_list" => apply::<Empty>(name, arguments, |_| {
            Ok(json!([workspace_info(files.workspace())?]))
        }),
        "workspace_info" => apply::<WorkspaceRequest>(name, arguments, |request| {
            checked_workspace(files, Some(&request.workspace_id))?;
            workspace_info(files.workspace())
        }),
        "workspace_tree" => apply::<TreeRequest>(name, arguments, |request| {
            checked_workspace(files, request.workspace_id.as_deref())?;
            output(tree(files, request)?)
        }),
        "read_file" => apply::<ReadRequest>(name, arguments, |request| {
            checked_workspace(files, request.workspace_id.as_deref())?;
            output(read_file(
                files,
                &request.path,
                request.start_line,
                request.end_line,
            )?)
        }),
        "read_files" => apply::<ReadBatch>(name, arguments, |request| {
            checked_workspace(files, request.workspace_id.as_deref())?;
            read_files(files, request.files, false)
        }),
        "read_many_files" => apply::<PartialBatch>(name, arguments, |request| {
            checked_workspace(files, request.workspace_id.as_deref())?;
            read_files(files, request.files, true)
        }),
        "search_files" => apply::<FileSearch>(name, arguments, |request| {
            checked_workspace(files, request.workspace_id.as_deref())?;
            output(search_files(files, request)?)
        }),
        "search_text" => apply::<TextSearch>(name, arguments, |request| {
            checked_workspace(files, request.workspace_id.as_deref())?;
            output(search_text(files, request)?)
        }),
        "read_file_page" | "read_file_page_continue" => {
            return pages::invoke(name, arguments, files, store, session_id);
        }
        "workspace_index" | "workspace_index_status" => {
            return index::invoke(name, arguments, files, store);
        }
        "inspect_workbook" | "render_excel_preview" | "compare_workbook_layout" => {
            return workbooks::invoke(name, arguments, files);
        }
        "workspace_context"
        | "workspace_context_continue"
        | "workspace_full_scan"
        | "workspace_full_scan_continue"
        | "workspace_snapshot" => {
            return context::invoke(name, arguments, files, store, session_id);
        }
        _ => {
            return navigation::invoke(name, arguments, files, store)
                .or_else(|| graph::invoke(name, arguments, files, store));
        }
    };
    Some(result)
}

fn apply<T: serde::de::DeserializeOwned + 'static>(
    name: &str,
    arguments: &Map<String, Value>,
    run: impl FnOnce(T) -> Result<Value>,
) -> Result<Value> {
    let input = decode_tool(name, arguments.clone())?;
    run(input)
}

pub(super) fn workspace_info(workspace: &Workspace) -> Result<Value> {
    let mut info = output(workspace)?;
    info["kind"] = json!(if workspace.real_root_path.parent().is_none() {
        "machine_root"
    } else {
        "project"
    });
    Ok(info)
}

pub(super) fn continuation_workspace(store: &Store, session: &str, token: &str) -> Result<String> {
    pages::continuation_workspace(store, session, token)
        .or_else(|_| context::continuation_workspace(store, session, token))
}

fn checked_workspace(files: &WorkspaceFiles, requested: Option<&str>) -> Result<()> {
    if let Some(requested) = requested {
        let id = requested.trim();
        if id.is_empty() || id.encode_utf16().count() > 128 {
            return Err(RuntimeError::Input("Invalid workspace ID".to_owned()));
        }
        if id != files.workspace().id {
            return Err(RuntimeError::WorkspaceRead {
                code: "WORKSPACE_NOT_FOUND",
                message: "This connection does not have access to the requested workspace",
            });
        }
    }
    Ok(())
}

fn read_file(
    files: &WorkspaceFiles,
    requested: &str,
    start_line: Option<u32>,
    end_line: Option<u32>,
) -> Result<FileData> {
    let start = start_line.unwrap_or(1);
    if start == 0 || start > MAX_LINE || end_line.is_some_and(|end| end < start || end > MAX_LINE) {
        return Err(RuntimeError::Input("Invalid line range".to_owned()));
    }
    let path = files.read_input_path(Path::new(requested), false)?;
    let file = files.open_guarded_read(&path)?;
    let size = file.metadata().map_err(read_io_error)?.len();
    if size > MAX_READ_BYTES {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(MAX_READ_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(read_io_error)?;
    if bytes.len() as u64 > MAX_READ_BYTES {
        return Err(too_large());
    }
    if contains_credentials(&bytes) {
        return Err(secret_access_denied());
    }
    let mime = content_type(&path);
    let text = std::str::from_utf8(&bytes)
        .ok()
        .filter(|text| !text.contains('\0'));
    if let Some(text) = text
        && (start_line.is_some() || end_line.is_some())
    {
        let (content, end_line, _) = selected_lines(text, start, end_line)?;
        return Ok(FileData {
            path,
            content,
            start_line: start,
            end_line,
            encoding: "utf8",
            mime_type: "text/plain",
            byte_length: None,
        });
    }
    let byte_length = Some(bytes.len());
    if mime.starts_with("image/") && !valid_image(mime, &bytes) {
        return Err(RuntimeError::WorkspaceRead {
            code: "BINARY_FILE",
            message: "The image bytes do not match the image format",
        });
    }
    if let Some(text) = text
        && !mime.starts_with("image/")
    {
        let end_line = u32::try_from(text.split('\n').count()).map_err(|_| too_large())?;
        Ok(FileData {
            path,
            content: text.to_owned(),
            start_line: 1,
            end_line,
            encoding: "utf8",
            mime_type: if mime == "application/json" {
                mime
            } else {
                "text/plain"
            },
            byte_length,
        })
    } else {
        Ok(FileData {
            path,
            content: STANDARD.encode(bytes),
            start_line: 1,
            end_line: 1,
            encoding: "base64",
            mime_type: mime,
            byte_length,
        })
    }
}

fn read_files(files: &WorkspaceFiles, requests: Vec<FilePart>, partial: bool) -> Result<Value> {
    let maximum = if partial { 500 } else { 20 };
    if !(1..=maximum).contains(&requests.len()) {
        return Err(RuntimeError::Input(format!(
            "Select between one and {maximum} files"
        )));
    }
    let workspace = &files.workspace().id;
    let mut results = Vec::with_capacity(requests.len());
    let mut observations = Vec::new();
    let mut remaining = MAX_BATCH_BYTES;
    let mut failed = 0;
    for request in requests {
        let result = read_file(files, &request.path, request.start_line, request.end_line)
            .and_then(|read| {
                let size = read.byte_length.unwrap_or(read.content.len());
                remaining = remaining.checked_sub(size).ok_or_else(too_large)?;
                Ok(read)
            });
        if !partial {
            results.push(output(result?)?);
            continue;
        }
        let path = match files.read_input_path(Path::new(&request.path), false) {
            Ok(path) => json!(path),
            Err(_) => Value::Null,
        };
        match result {
            Ok(read) => {
                results.push(json!({ "workspaceId": workspace, "path": path, "result": read }));
                observations.push(json!({
                    "workspaceId": workspace, "path": path, "source": "file_read",
                    "state": "complete", "observedItems": 1,
                }));
            }
            Err(error) => {
                failed += 1;
                let code = error.code();
                results.push(json!({
                    "workspaceId": workspace, "path": path,
                    "error": { "code": code, "message": "File read failed" },
                }));
                observations.push(json!({
                    "workspaceId": workspace, "path": path, "source": "file_read",
                    "state": "unavailable", "error": { "code": code },
                }));
            }
        }
    }
    if !partial {
        return Ok(json!({ "files": results }));
    }
    let total = results.len();
    let completeness = if failed == 0 {
        "complete"
    } else if failed == total {
        "unavailable"
    } else {
        "partial"
    };
    Ok(json!({
        "files": results, "totalFiles": total, "failedFiles": failed,
        "completeness": completeness, "observations": observations,
    }))
}

fn too_large() -> RuntimeError {
    RuntimeError::WorkspaceRead {
        code: "FILE_TOO_LARGE",
        message: "The file content exceeds the read limit",
    }
}

fn content_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("tif" | "tiff") => "image/tiff",
        Some("heic") => "image/heic",
        Some("heif") => "image/heif",
        Some("avif") => "image/avif",
        Some("pdf") => "application/pdf",
        Some("json") => "application/json",
        Some("txt" | "md" | "csv") => "text/plain",
        _ => "application/octet-stream",
    }
}

fn valid_image(mime: &str, bytes: &[u8]) -> bool {
    match mime {
        "image/png" => {
            bytes.starts_with(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR")
                && bytes.ends_with(b"\x00\x00\x00\x00IEND\xaeB\x60\x82")
        }
        "image/jpeg" => bytes.starts_with(b"\xff\xd8\xff") && bytes.ends_with(b"\xff\xd9"),
        "image/gif" => {
            (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"))
                && bytes.ends_with(b";")
                && bytes.len() >= 14
        }
        "image/webp" => {
            bytes.starts_with(b"RIFF")
                && bytes.get(8..12) == Some(b"WEBP")
                && bytes
                    .get(4..8)
                    .unwrap()
                    .try_into()
                    .ok()
                    .map(u32::from_le_bytes)
                    .is_some_and(|length| length as usize + 8 == bytes.len())
        }
        "image/bmp" => {
            bytes.starts_with(b"BM")
                && bytes.len() >= 14
                && bytes
                    .get(2..6)
                    .unwrap()
                    .try_into()
                    .ok()
                    .map(u32::from_le_bytes)
                    .is_some_and(|length| length as usize == bytes.len())
        }
        "image/svg+xml" => valid_svg(bytes),
        "image/x-icon" => bytes.starts_with(b"\x00\x00\x01\x00") && bytes.len() >= 22,
        "image/tiff" => {
            (bytes.starts_with(b"II*\x00") || bytes.starts_with(b"MM\x00*")) && bytes.len() >= 8
        }
        "image/heic" | "image/heif" | "image/avif" => valid_image_container(mime, bytes),
        _ => false,
    }
}

fn valid_image_container(mime: &str, bytes: &[u8]) -> bool {
    let Some(size) = bytes
        .get(0..4)
        .and_then(|bytes| bytes.try_into().ok())
        .map(u32::from_be_bytes)
    else {
        return false;
    };
    if bytes.get(4..8) != Some(b"ftyp") || size < 16 || size as usize > bytes.len() {
        return false;
    }
    let supports = |brand: &[u8]| match mime {
        "image/avif" => matches!(brand, b"avif" | b"avis"),
        "image/heic" => matches!(brand, b"heic" | b"heix" | b"hevc" | b"hevx"),
        "image/heif" => matches!(brand, b"mif1" | b"msf1" | b"heif"),
        _ => false,
    };
    supports(&bytes[8..12]) || bytes[16..size as usize].windows(4).any(supports)
}

fn valid_svg(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let Ok(svg) = roxmltree::Document::parse(text) else {
        return false;
    };
    svg.root_element().has_tag_name("svg")
        && svg
            .descendants()
            .filter(|node| node.is_element())
            .all(|node| {
                !matches!(
                    node.tag_name().name(),
                    "script" | "style" | "foreignObject" | "animate" | "set"
                ) && node.attributes().all(|attribute| {
                    let name = attribute.name().to_ascii_lowercase();
                    !name.starts_with("on")
                        && (name != "href" || attribute.value().starts_with('#'))
                        && !attribute.value().to_ascii_lowercase().contains("url(")
                })
            })
}
