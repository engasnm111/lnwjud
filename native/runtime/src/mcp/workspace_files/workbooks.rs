use crate::mcp::ToolContract;
use std::{
    io::{Read, Seek},
    path::{Component, Path, PathBuf},
};

use roxmltree::{Document, Node};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use zip::ZipArchive;

use super::{apply, checked_workspace, read_tool, too_large};
use crate::{
    Result, RuntimeError,
    files::{WorkspaceFiles, contains_credentials, read_io_error, secret_access_denied},
};

const MAX_WORKBOOK_BYTES: u64 = 64 * 1024 * 1024;
const MAX_XML_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CELL_BYTES: usize = 64 * 1024;
const SAMPLE_RANGE: &str = "A1:C8";

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DocumentRequest {
    #[schemars(length(min = 1, max = 128))]
    workspace_id: String,
    #[serde(rename = "file_path")]
    file_path: Option<String>,
    path: Option<String>,
    file: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CompareRequest {
    #[schemars(length(min = 1, max = 128))]
    workspace_id: String,
    #[serde(rename = "baseline_path")]
    baseline_path: Option<String>,
    #[serde(rename = "actual_path")]
    actual_path: Option<String>,
    baseline: Option<String>,
    actual: Option<String>,
    #[serde(rename = "left_path")]
    left_path: Option<String>,
    #[serde(rename = "right_path")]
    right_path: Option<String>,
    left: Option<String>,
    right: Option<String>,
}

struct Workbook {
    path: PathBuf,
    sheets: Vec<String>,
    sample: Option<Vec<Vec<Value>>>,
}

pub(super) fn tools() -> [ToolContract; 3] {
    [
        read_tool::<DocumentRequest>(
            "inspect_workbook",
            "Read worksheet names and a bounded cached cell sample from an OpenXML workbook.",
        ),
        read_tool::<DocumentRequest>(
            "render_excel_preview",
            "Read the first worksheet's cached A1:C8 cell preview.",
        ),
        read_tool::<CompareRequest>(
            "compare_workbook_layout",
            "Compare worksheet names and cached A1:C8 samples from two OpenXML workbooks.",
        ),
    ]
}

pub(super) fn invoke(
    name: &str,
    arguments: &Map<String, Value>,
    files: &WorkspaceFiles,
) -> Option<Result<Value>> {
    match name {
        "inspect_workbook" | "render_excel_preview" => {
            Some(apply::<DocumentRequest>(name, arguments, |request| {
                checked_workspace(files, Some(&request.workspace_id))?;
                let path = request
                    .file_path
                    .or(request.path)
                    .or(request.file)
                    .ok_or_else(required_path)?;
                let Workbook {
                    path,
                    sheets,
                    sample,
                } = read_workbook(files, &path)?;
                let workspace = &files.workspace().id;
                if name == "inspect_workbook" {
                    let mut response = json!({
                        "tool": name, "status": "ready", "available": true,
                        "workspaceId": workspace, "file": path, "sheets": sheets, "sampleRange": SAMPLE_RANGE,
                    });
                    if let Some(sample) = sample {
                        response["sample"] = json!(sample);
                    }
                    Ok(response)
                } else {
                    let mut preview = json!({"range": SAMPLE_RANGE});
                    if let Some(sample) = sample {
                        preview["values"] = json!(sample);
                    }
                    Ok(json!({
                        "tool": name, "status": "ready", "available": true, "ready": true, "executed": true,
                        "workspaceId": workspace, "file": path, "sheets": sheets,
                        "preview": preview, "format": "structured_cell_preview", "bounded": true,
                    }))
                }
            }))
        }
        "compare_workbook_layout" => Some(apply::<CompareRequest>(name, arguments, |request| {
            checked_workspace(files, Some(&request.workspace_id))?;
            let baseline = request
                .baseline_path
                .or(request.baseline)
                .or(request.left_path)
                .or(request.left)
                .ok_or_else(required_path)?;
            let actual = request
                .actual_path
                .or(request.actual)
                .or(request.right_path)
                .or(request.right)
                .ok_or_else(required_path)?;
            let baseline = read_workbook(files, &baseline)?;
            let actual = read_workbook(files, &actual)?;
            let equal_sheets = baseline.sheets == actual.sheets;
            let equal_sample = baseline.sample == actual.sample;
            Ok(json!({
                "tool": name, "status": "ready", "available": true,
                "workspaceId": files.workspace().id, "baseline": baseline.path, "actual": actual.path,
                "equal": equal_sheets && equal_sample, "sheetNamesEqual": equal_sheets,
                "baselineSheets": baseline.sheets, "actualSheets": actual.sheets,
                "sampledRange": SAMPLE_RANGE, "sampledValuesEqual": equal_sample, "bounded": true,
            }))
        })),
        _ => None,
    }
}

fn read_workbook(files: &WorkspaceFiles, path: &str) -> Result<Workbook> {
    let path = files.read_input_path(Path::new(path.trim()), false)?;
    let canonical = files.canonical_read_path(&path)?;
    let file = files.open_guarded_read(&canonical)?;
    if file.metadata().map_err(read_io_error)?.len() > MAX_WORKBOOK_BYTES {
        return Err(too_large());
    }
    let mut archive = ZipArchive::new(file).map_err(|_| invalid_workbook())?;
    if archive.len() > 4096 {
        return Err(too_large());
    }
    let workbook = xml_member(&mut archive, "xl/workbook.xml")?.ok_or_else(invalid_workbook)?;
    let description = parse_xml(&workbook)?;
    if !description.root_element().has_tag_name("workbook") {
        return Err(invalid_workbook());
    }
    let sheet_nodes: Vec<_> = description
        .descendants()
        .filter(|node| node.has_tag_name("sheet"))
        .collect();
    let sheets: Vec<_> = sheet_nodes
        .iter()
        .filter_map(|sheet| sheet.attribute("name").map(str::to_owned))
        .collect();
    if sheets.len() != sheet_nodes.len() || sheets.is_empty() {
        return Err(invalid_workbook());
    }

    let relationships =
        xml_member(&mut archive, "xl/_rels/workbook.xml.rels")?.ok_or_else(invalid_workbook)?;
    let relationships = parse_xml(&relationships)?;
    let worksheet = sheet_nodes.iter().find_map(|sheet| {
        let id = sheet
            .attributes()
            .find(|attribute| attribute.name() == "id")?
            .value();
        worksheet_member(&relationships, id)
    });
    let sample = if let Some(worksheet) = worksheet {
        let shared = xml_member(&mut archive, "xl/sharedStrings.xml")?;
        let shared = shared.as_deref().map(parse_xml).transpose()?;
        let strings = shared.as_ref().map(shared_strings).unwrap_or_default();
        let first = xml_member(&mut archive, &worksheet)?.ok_or_else(invalid_workbook)?;
        Some(sample_cells(&parse_xml(&first)?, &strings)?)
    } else {
        None
    };

    Ok(Workbook {
        path: files.workspace().real_root_path.join(canonical),
        sheets,
        sample,
    })
}

fn worksheet_member(relationships: &Document<'_>, id: &str) -> Option<String> {
    let relationship = relationships.descendants().find(|node| {
        node.has_tag_name("Relationship")
            && node.attribute("Id") == Some(id)
            && node.attribute("TargetMode") != Some("External")
            && node
                .attribute("Type")
                .is_some_and(|kind| kind.ends_with("/worksheet"))
    })?;
    let target = relationship.attribute("Target")?;
    let name = match target.strip_prefix('/') {
        Some(name) => name.to_owned(),
        None => format!("xl/{target}"),
    };
    if !name.starts_with("xl/")
        || name.contains(['\\', ':', '\0'])
        || !Path::new(&name)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return None;
    }
    Some(name)
}

fn xml_member(archive: &mut ZipArchive<impl Read + Seek>, name: &str) -> Result<Option<String>> {
    let entry = match archive.by_name(name) {
        Ok(entry) => entry,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(_) => return Err(invalid_workbook()),
    };
    if entry.size() > MAX_XML_BYTES {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity(entry.size() as usize);
    entry
        .take(MAX_XML_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid_workbook())?;
    if bytes.len() as u64 > MAX_XML_BYTES {
        return Err(too_large());
    }
    if contains_credentials(&bytes) {
        return Err(secret_access_denied());
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| invalid_workbook())
}

fn parse_xml(text: &str) -> Result<Document<'_>> {
    Document::parse(text).map_err(|_| invalid_workbook())
}

fn shared_strings(doc: &Document<'_>) -> Vec<String> {
    doc.descendants()
        .filter(|node| node.has_tag_name("si"))
        .map(string_text)
        .collect()
}

fn string_text(node: Node<'_, '_>) -> String {
    node.descendants()
        .filter(|part| part.has_tag_name("t"))
        .filter_map(|part| part.text())
        .collect()
}

fn sample_cells(sheet: &Document<'_>, shared: &[String]) -> Result<Vec<Vec<Value>>> {
    if !sheet.root_element().has_tag_name("worksheet") {
        return Err(invalid_workbook());
    }
    let mut values = vec![vec![Value::Null; 3]; 8];
    for cell in sheet.descendants().filter(|node| node.has_tag_name("c")) {
        let Some((row, column)) = cell.attribute("r").and_then(sample_slot) else {
            continue;
        };
        let contents = cell
            .children()
            .find(|node| node.has_tag_name("v"))
            .and_then(|node| node.text());
        let value = match (cell.attribute("t"), contents) {
            (Some("inlineStr"), _) => Value::String(string_text(cell)),
            (Some("s"), Some(index)) => shared
                .get(index.parse::<usize>().map_err(|_| invalid_workbook())?)
                .cloned()
                .map(Value::String)
                .ok_or_else(invalid_workbook)?,
            (Some("b"), Some("1")) => Value::Bool(true),
            (Some("b"), Some("0")) => Value::Bool(false),
            (Some("str" | "e" | "d"), Some(text)) => Value::String(text.to_owned()),
            (_, Some(text)) => text
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map(Value::Number)
                .ok_or_else(invalid_workbook)?,
            (_, None) => Value::Null,
        };
        if let Some(text) = value.as_str() {
            if text.len() > MAX_CELL_BYTES {
                return Err(too_large());
            }
            if contains_credentials(text.as_bytes()) {
                return Err(secret_access_denied());
            }
        }
        values[row][column] = value;
    }
    for row in &values {
        if row.windows(2).any(|cells| {
            cells[0].as_str().is_some_and(|label| {
                matches!(
                    label.trim().to_ascii_lowercase().as_str(),
                    "api key"
                        | "api_key"
                        | "access token"
                        | "access_token"
                        | "client secret"
                        | "client_secret"
                        | "password"
                )
            }) && !cells[1].is_null()
        }) {
            return Err(secret_access_denied());
        }
    }
    Ok(values)
}

fn sample_slot(reference: &str) -> Option<(usize, usize)> {
    let (column, row) = reference.as_bytes().split_first()?;
    let column = column.checked_sub(b'A')? as usize;
    let row = std::str::from_utf8(row)
        .ok()?
        .parse::<usize>()
        .ok()?
        .checked_sub(1)?;
    (row < 8 && column < 3).then_some((row, column))
}

fn required_path() -> RuntimeError {
    RuntimeError::Input("Choose a workbook path".to_owned())
}

fn invalid_workbook() -> RuntimeError {
    RuntimeError::Input("Expected a readable OpenXML workbook".to_owned())
}
