//! Native workflow inspection and preparation for the original Desktop UI.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use roxmltree::Document;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;
use zip::ZipArchive;

use crate::{Result, RuntimeError, store::Store};

const MAX_XML: u64 = 8 * 1024 * 1024;
const MAX_FILE: u64 = 25 * 1024 * 1024;
const MAX_SHEETS: usize = 64;
const MAX_COLUMNS: usize = 256;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct InspectArgs {
    pub workspace_id: String,
    pub file_path: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WorkspaceArgs {
    pub workspace_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct MappingArgs {
    pub workspace_id: String,
    pub template_path: String,
    pub sheet: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PrepareArgs {
    pub workspace_id: String,
    pub template_id: String,
    pub inputs: Map<String, Value>,
}

struct Template {
    id: &'static str,
    revision: u32,
    title_th: &'static str,
    title_en: &'static str,
    description_th: &'static str,
    description_en: &'static str,
    category: &'static str,
    fields: &'static [Field],
    output_kinds: &'static [&'static str],
    required_capabilities: &'static [&'static str],
    read_only: bool,
    effort: &'static str,
}

struct Field {
    key: &'static str,
    label_th: &'static str,
    label_en: &'static str,
    kind: &'static str,
    required: bool,
    options: &'static [&'static str],
}

const fn field(
    key: &'static str,
    label_th: &'static str,
    label_en: &'static str,
    kind: &'static str,
    required: bool,
    options: &'static [&'static str],
) -> Field {
    Field {
        key,
        label_th,
        label_en,
        kind,
        required,
        options,
    }
}

const PROJECT_CHECK_FIELDS: &[Field] = &[
    field(
        "projectPath",
        "โฟลเดอร์โปรเจกต์",
        "Project folder",
        "path",
        true,
        &[],
    ),
    field(
        "focus",
        "หัวข้อ",
        "Focus",
        "enum",
        true,
        &["general", "build", "tests"],
    ),
];
const CODE_REVIEW_FIELDS: &[Field] = &[
    field("repoPath", "โฟลเดอร์โค้ด", "Repository", "path", true, &[]),
    field(
        "baseRef",
        "เทียบกับ Branch / Commit",
        "Compare with branch / commit",
        "text",
        true,
        &[],
    ),
];
const RELEASE_FIELDS: &[Field] = &[
    field("repoPath", "โปรเจกต์", "Repository", "path", true, &[]),
    field(
        "targetVersion",
        "เวอร์ชันเป้าหมาย",
        "Target version",
        "text",
        true,
        &[],
    ),
];
const CONNECTION_FIELDS: &[Field] = &[field(
    "connection",
    "การเชื่อมต่อ",
    "Connection",
    "text",
    true,
    &[],
)];
const DATA_AUDIT_FIELDS: &[Field] = &[
    field("inputPath", "ไฟล์ข้อมูล", "Data file", "path", true, &[]),
    field("sheet", "แผ่นงาน", "Sheet", "text", false, &[]),
    field("range", "ช่วงข้อมูล", "Range", "text", false, &[]),
    field("keyColumns", "คอลัมน์คีย์", "Key columns", "text", true, &[]),
];
const TEMPLATE_REPORT_FIELDS: &[Field] = &[
    field("inputPath", "ไฟล์ข้อมูล", "Data file", "path", true, &[]),
    field(
        "templatePath",
        "ไฟล์ต้นแบบ",
        "Reference workbook",
        "path",
        true,
        &[],
    ),
    field(
        "mappingPath",
        "ไฟล์แมป",
        "Mapping JSON",
        "mapping_file",
        true,
        &[],
    ),
    field(
        "outputPath",
        "ไฟล์ปลายทางใหม่",
        "New output file",
        "path",
        true,
        &[],
    ),
];

const TEMPLATES: &[Template] = &[
    Template {
        id: "project-check",
        revision: 1,
        title_th: "ตรวจสอบโปรเจกต์",
        title_en: "Project Check",
        description_th: "ตรวจสถานะโปรเจกต์และผลตรวจจริง",
        description_en: "Inspect project stack and verified checks.",
        category: "coding",
        fields: PROJECT_CHECK_FIELDS,
        output_kinds: &["report", "diagnostics"],
        required_capabilities: &[],
        read_only: true,
        effort: "small",
    },
    Template {
        id: "code-review",
        revision: 1,
        title_th: "รีวิวโค้ด",
        title_en: "Code Review",
        description_th: "ตรวจความเสี่ยงจาก diff โดยไม่แก้ไฟล์",
        description_en: "Review scoped diff without editing files.",
        category: "coding",
        fields: CODE_REVIEW_FIELDS,
        output_kinds: &["report"],
        required_capabilities: &[],
        read_only: true,
        effort: "medium",
    },
    Template {
        id: "release-readiness",
        revision: 1,
        title_th: "ตรวจความพร้อมรีลีส",
        title_en: "Release Readiness",
        description_th: "ตรวจหลักฐานก่อนเผยแพร่ ไม่เผยแพร่เอง",
        description_en: "Check release evidence; never publish automatically.",
        category: "coding",
        fields: RELEASE_FIELDS,
        output_kinds: &["report", "diagnostics"],
        required_capabilities: &[],
        read_only: true,
        effort: "large",
    },
    Template {
        id: "connection-check",
        revision: 1,
        title_th: "ตรวจการเชื่อมต่อ",
        title_en: "Connection Check",
        description_th: "วินิจฉัยการเชื่อมต่อโดยไม่รีสตาร์ทบริการ",
        description_en: "Diagnose connection without restarting shared services.",
        category: "diagnostics",
        fields: CONNECTION_FIELDS,
        output_kinds: &["diagnostics"],
        required_capabilities: &[],
        read_only: true,
        effort: "small",
    },
    Template {
        id: "data-audit",
        revision: 1,
        title_th: "ตรวจข้อมูล Excel/CSV",
        title_en: "Data Audit",
        description_th: "ตรวจค่าว่างและข้อมูลซ้ำ โดยไม่เปลี่ยนต้นฉบับ",
        description_en: "Inspect missing and duplicate values without changing input.",
        category: "office",
        fields: DATA_AUDIT_FIELDS,
        output_kinds: &["report"],
        required_capabilities: &["office-data-file-provider"],
        read_only: true,
        effort: "medium",
    },
    Template {
        id: "template-report",
        revision: 1,
        title_th: "สร้างรายงานจากต้นแบบ",
        title_en: "Template Report",
        description_th: "สร้างไฟล์ใหม่โดยคงต้นฉบับและตรวจผลลัพธ์",
        description_en: "Create a new verified report without modifying source files.",
        category: "office",
        fields: TEMPLATE_REPORT_FIELDS,
        output_kinds: &["file", "report"],
        required_capabilities: &["office-data-file-provider"],
        read_only: false,
        effort: "large",
    },
];

pub(crate) fn list(store: &Store, args: WorkspaceArgs) -> Result<Value> {
    workspace_root(store, &args.workspace_id)?;
    Ok(Value::Array(
        TEMPLATES
            .iter()
            .map(|template| {
                json!({
                    "id": template.id,
                    "revision": template.revision,
                    "titleTh": template.title_th,
                    "titleEn": template.title_en,
                    "descriptionTh": template.description_th,
                    "descriptionEn": template.description_en,
                    "category": template.category,
                    "inputFields": template.fields.iter().map(|field| {
                        let mut value = json!({
                            "key": field.key,
                            "labelTh": field.label_th,
                            "labelEn": field.label_en,
                            "type": field.kind,
                            "required": field.required,
                        });
                        if !field.options.is_empty() {
                            value["options"] = json!(field.options);
                        }
                        value
                    }).collect::<Vec<_>>(),
                    "outputKinds": template.output_kinds,
                    "requiredCapabilities": template.required_capabilities,
                    "readOnly": template.read_only,
                    "estimatedEffort": template.effort,
                })
            })
            .collect(),
    ))
}

pub(crate) fn prepare(store: &Store, args: PrepareArgs) -> Result<Value> {
    let root = workspace_root(store, &args.workspace_id)?;
    let template = TEMPLATES
        .iter()
        .find(|template| template.id == args.template_id)
        .ok_or_else(|| RuntimeError::Input("Unknown workflow template".to_owned()))?;
    if args.inputs.len() > 16 {
        return Err(RuntimeError::Input(
            "Unknown or excessive workflow inputs".to_owned(),
        ));
    }
    let allowed: Vec<&str> = template.fields.iter().map(|field| field.key).collect();
    for key in args.inputs.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(RuntimeError::Input(
                "Unknown or excessive workflow inputs".to_owned(),
            ));
        }
    }
    let mut normalized = BTreeMap::new();
    for field in template.fields {
        let raw = args.inputs.get(field.key);
        let Some(raw) = raw else {
            if field.required {
                return Err(RuntimeError::Input(format!("Missing {}", field.key)));
            }
            continue;
        };
        if raw.is_null() {
            if field.required {
                return Err(RuntimeError::Input(format!("Missing {}", field.key)));
            }
            continue;
        }
        let Some(raw) = raw.as_str() else {
            return Err(RuntimeError::Input(format!("Invalid {}", field.key)));
        };
        if raw.is_empty() {
            if field.required {
                return Err(RuntimeError::Input(format!("Missing {}", field.key)));
            }
            continue;
        }
        if raw.len() > 1024 || raw.contains('\0') {
            return Err(RuntimeError::Input(format!("Invalid {}", field.key)));
        }
        let mut value = raw.trim().to_owned();
        if field.required && value.is_empty() {
            return Err(RuntimeError::Input(format!("Missing {}", field.key)));
        }
        if field.kind == "enum" && !field.options.contains(&value.as_str()) {
            return Err(RuntimeError::Input(format!("Unsupported {}", field.key)));
        }
        if matches!(field.kind, "path" | "mapping_file") {
            let resolved = resolve_inside(&root, &value)?;
            if field.key != "outputPath" {
                let canonical = dunce::canonicalize(&resolved).map_err(|_| {
                    RuntimeError::Input(format!("Input file unavailable: {}", field.key))
                })?;
                if !canonical.starts_with(&root) {
                    return Err(RuntimeError::Input(format!(
                        "Path escapes workspace: {}",
                        field.key
                    )));
                }
                value = canonical.to_string_lossy().into_owned();
            } else {
                value = resolved.to_string_lossy().into_owned();
            }
        }
        normalized.insert(field.key.to_owned(), value);
    }
    let inputs_json = serde_json::to_string(&normalized).map_err(|_| RuntimeError::Unavailable)?;
    if inputs_json.len() > 16 * 1024 {
        return Err(RuntimeError::Input(
            "Workflow inputs exceed 16 KiB".to_owned(),
        ));
    }
    let mut blockers = Vec::new();
    let mut readiness = "ready";
    for capability in template.required_capabilities {
        blockers.push(format!("{capability}: unknown"));
        if readiness == "ready" {
            readiness = "unknown";
        }
    }
    let digest_input = json!({
        "workspaceId": args.workspace_id,
        "templateId": template.id,
        "revision": template.revision,
        "inputs": normalized,
    });
    let digest = hex::encode(Sha256::digest(
        serde_json::to_vec(&digest_input).map_err(|_| RuntimeError::Unavailable)?,
    ));
    let objective = format!(
        "[{}] {} Inputs: {}. {} Do not schedule, commit, push, merge or publish without separate authorization.",
        template.id,
        template.description_en,
        inputs_json,
        if template.read_only {
            "Review only; do not change files."
        } else {
            "Guard originals and verify all new artifacts."
        }
    );
    if objective.len() > 2048 {
        return Err(RuntimeError::Input(
            "Workflow objective exceeds limit".to_owned(),
        ));
    }
    Ok(json!({
        "schemaVersion": 1,
        "workspaceId": args.workspace_id,
        "templateId": template.id,
        "templateRevision": template.revision,
        "inputs": normalized,
        "digest": digest,
        "objective": objective,
        "steps": [
            {"id":"inspect","title":format!("Inspect {} inputs and existing evidence", template.title_en)},
            {"id":"execute","title":if template.read_only { "Perform read-only verification" } else { "Produce guarded output and verify readback" }},
            {"id":"report","title":"Publish bounded observed evidence in Goal checkpoint"},
        ],
        "acceptance": [{"id":"verified","title":"Observed outputs and checks match selected workflow; no unapproved side effects"}],
        "readiness": readiness,
        "blockers": blockers,
        "preparedAt": now(),
    }))
}

pub(crate) fn inspect(store: &Store, args: InspectArgs) -> Result<Value> {
    let root = workspace_root(store, &args.workspace_id)?;
    let Some(file_path) = args.file_path else {
        let project_version = std::fs::read_to_string(root.join("package.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| value["version"].as_str().map(str::to_owned))
            .filter(|version| valid_version(version));
        let branches = git_branches(&root);
        return Ok(json!({
            "projectVersion": project_version,
            "branches": branches,
            "file": null,
        }));
    };
    let path = resolve_inside(&root, &file_path)?;
    let canonical = dunce::canonicalize(&path)
        .map_err(|_| RuntimeError::Input("Input file unavailable".to_owned()))?;
    if !canonical.starts_with(&root) {
        return Err(RuntimeError::Input("File is outside workspace".to_owned()));
    }
    let metadata = std::fs::metadata(&canonical)?;
    if !metadata.is_file() || metadata.len() > MAX_FILE {
        return Err(RuntimeError::Input("Select an XLSX or CSV file".to_owned()));
    }
    let extension = canonical
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let (file_type, sheets) = match extension.as_str() {
        "csv" => {
            let text = std::fs::read_to_string(&canonical)?;
            let columns = parse_csv_header(&text);
            ("csv", vec![json!({"name":"CSV","columns":columns})])
        }
        "xlsx" => ("xlsx", inspect_xlsx(&canonical)?),
        _ => return Err(RuntimeError::Input("Select an XLSX or CSV file".to_owned())),
    };
    Ok(json!({
        "projectVersion": null,
        "branches": [],
        "file": { "fileType": file_type, "sheets": sheets },
    }))
}

pub(crate) fn generate_mapping(store: &Store, args: MappingArgs) -> Result<Value> {
    if args.sheet.trim().is_empty() || args.sheet.len() > 31 {
        return Err(RuntimeError::Input("Select a report worksheet".to_owned()));
    }
    let root = workspace_root(store, &args.workspace_id)?;
    let path = resolve_inside(&root, &args.template_path)?;
    let canonical = dunce::canonicalize(&path)
        .map_err(|_| RuntimeError::Input("Input file unavailable".to_owned()))?;
    if canonical.extension().and_then(|value| value.to_str()) != Some("xlsx") {
        return Err(RuntimeError::Input(
            "A report template must be XLSX".to_owned(),
        ));
    }
    let workbook = read_workbook(&canonical)?;
    let sheet = workbook
        .sheets
        .iter()
        .find(|sheet| sheet.name == args.sheet)
        .ok_or_else(|| RuntimeError::Input("Report worksheet not found".to_owned()))?;
    if sheet.protected {
        return Err(RuntimeError::Input(
            "Cannot write to protected template sheet".to_owned(),
        ));
    }
    let append_row = (sheet.max_row + 2).max(2);
    if append_row > 1_048_570 {
        return Err(RuntimeError::Input(
            "Not enough rows available in template".to_owned(),
        ));
    }
    let output = root.join(format!(
        "lnwjud-report-mapping-{}.json",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    if output.exists() {
        return Err(RuntimeError::Input(
            "Output already exists; replacement recovery must be used for overwrite".to_owned(),
        ));
    }
    let mapping = json!({
        "schemaVersion": 1,
        "cells": [],
        "tables": [{
            "sheet": sheet.name,
            "startCell": format!("A{append_row}"),
            "columns": ["sheet", "address", "kind", "message"],
        }],
    });
    let mut text = serde_json::to_string_pretty(&mapping).map_err(|_| RuntimeError::Unavailable)?;
    text.push('\n');
    std::fs::write(&output, text)?;
    Ok(json!({ "filePath": output.to_string_lossy() }))
}

fn workspace_root(store: &Store, workspace_id: &str) -> Result<PathBuf> {
    let connection = store.connection()?;
    connection
        .query_row(
            "SELECT real_root_path FROM workspaces WHERE id = ?1",
            [workspace_id],
            |row| row.get::<_, String>(0),
        )
        .map(PathBuf::from)
        .map_err(|error| {
            if matches!(error, rusqlite::Error::QueryReturnedNoRows) {
                RuntimeError::NotFound("Workspace was not found".to_owned())
            } else {
                error.into()
            }
        })
}

fn resolve_inside(root: &Path, value: &str) -> Result<PathBuf> {
    if value.contains('\0') || value.len() > 4096 {
        return Err(RuntimeError::Input("Invalid workflow path".to_owned()));
    }
    let candidate = Path::new(value);
    let resolved = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    };
    if !resolved.starts_with(root)
        || resolved
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(RuntimeError::Input("Path outside workspace".to_owned()));
    }
    Ok(resolved)
}

fn valid_version(value: &str) -> bool {
    let bytes = value.as_bytes();
    !value.is_empty()
        && value.len() <= 64
        && bytes.iter().any(u8::is_ascii_digit)
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
}

fn git_branches(root: &Path) -> Vec<String> {
    let mut command = std::process::Command::new("git");
    command
        .arg("-C")
        .arg(root)
        .args(["branch", "--all", "--format=%(refname:short)"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let Ok(output) = command.output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let mut seen = std::collections::BTreeSet::new();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && line.len() <= 256)
        .filter(|line| seen.insert((*line).to_owned()))
        .take(80)
        .map(str::to_owned)
        .collect()
}

fn parse_csv_header(text: &str) -> Vec<String> {
    let first = text.lines().next().unwrap_or_default();
    let mut columns = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut chars = first.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '"' if quoted && chars.peek() == Some(&'"') => {
                current.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => {
                columns.push(std::mem::take(&mut current).trim().to_owned());
                if columns.len() == MAX_COLUMNS {
                    return columns;
                }
            }
            _ => current.push(character),
        }
    }
    columns.push(current.trim().to_owned());
    columns.truncate(MAX_COLUMNS);
    columns
}

struct SheetInfo {
    name: String,
    max_row: u32,
    protected: bool,
}

struct WorkbookInfo {
    sheets: Vec<SheetInfo>,
    columns: BTreeMap<String, Vec<String>>,
}

fn read_workbook(path: &Path) -> Result<WorkbookInfo> {
    let file = std::fs::File::open(path)?;
    if file.metadata()?.len() > MAX_FILE {
        return Err(RuntimeError::Input("Workbook is too large".to_owned()));
    }
    let mut archive = ZipArchive::new(file)
        .map_err(|_| RuntimeError::Input("OpenXML workbook is invalid".to_owned()))?;
    if archive.len() > 4096 {
        return Err(RuntimeError::Input(
            "Workbook has too many entries".to_owned(),
        ));
    }
    let shared = read_xml(&mut archive, "xl/sharedStrings.xml")
        .ok()
        .and_then(|text| shared_strings(&text))
        .unwrap_or_default();
    let workbook_xml = read_xml(&mut archive, "xl/workbook.xml")?;
    let rels_xml = read_xml(&mut archive, "xl/_rels/workbook.xml.rels")?;
    let relationships = parse_relationships(&rels_xml);
    let document = Document::parse(&workbook_xml)
        .map_err(|_| RuntimeError::Input("Workbook metadata is invalid".to_owned()))?;
    let mut sheets = Vec::new();
    let mut columns = BTreeMap::new();
    for sheet in document
        .descendants()
        .filter(|node| node.has_tag_name("sheet"))
        .take(MAX_SHEETS)
    {
        let name = sheet.attribute("name").unwrap_or_default().to_owned();
        let relation = sheet
            .attribute((
                "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
                "id",
            ))
            .or_else(|| sheet.attribute("id"))
            .unwrap_or_default();
        let Some(target) = relationships.get(relation) else {
            sheets.push(SheetInfo {
                name,
                max_row: 0,
                protected: false,
            });
            continue;
        };
        let member = if target.starts_with('/') {
            target.trim_start_matches('/').to_owned()
        } else if target.starts_with("xl/") {
            target.to_owned()
        } else {
            format!("xl/{}", target.trim_start_matches("./"))
        };
        let Ok(xml) = read_xml(&mut archive, &member) else {
            sheets.push(SheetInfo {
                name,
                max_row: 0,
                protected: false,
            });
            continue;
        };
        let (max_row, protected, header) = inspect_sheet(&xml, &shared);
        columns.insert(name.clone(), header);
        sheets.push(SheetInfo {
            name,
            max_row,
            protected,
        });
    }
    Ok(WorkbookInfo { sheets, columns })
}

fn inspect_xlsx(path: &Path) -> Result<Vec<Value>> {
    let workbook = read_workbook(path)?;
    Ok(workbook
        .sheets
        .iter()
        .map(|sheet| {
            json!({
                "name": sheet.name,
                "columns": workbook.columns.get(&sheet.name).cloned().unwrap_or_default(),
            })
        })
        .collect())
}

fn inspect_sheet(xml: &str, shared: &[String]) -> (u32, bool, Vec<String>) {
    let Ok(document) = Document::parse(xml) else {
        return (0, false, Vec::new());
    };
    let protected = document
        .descendants()
        .any(|node| node.has_tag_name("sheetProtection"));
    let mut max_row = 0u32;
    let mut first_row: Option<u32> = None;
    let mut header = Vec::new();
    for row in document
        .descendants()
        .filter(|node| node.has_tag_name("row"))
    {
        let number = row
            .attribute("r")
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(max_row + 1);
        max_row = max_row.max(number);
        if first_row.is_none() {
            first_row = Some(number);
        }
        if first_row == Some(number) && header.len() < MAX_COLUMNS {
            for cell in row.descendants().filter(|node| node.has_tag_name("c")) {
                if header.len() == MAX_COLUMNS {
                    break;
                }
                let kind = cell.attribute("t").unwrap_or_default();
                let value = match kind {
                    "s" => cell
                        .descendants()
                        .find(|node| node.has_tag_name("v"))
                        .and_then(|node| node.text())
                        .and_then(|value| value.parse::<usize>().ok())
                        .and_then(|index| shared.get(index))
                        .cloned()
                        .unwrap_or_default(),
                    "inlineStr" => cell
                        .descendants()
                        .filter(|node| node.has_tag_name("t"))
                        .filter_map(|node| node.text())
                        .collect::<String>(),
                    _ => cell
                        .descendants()
                        .find(|node| node.has_tag_name("v"))
                        .and_then(|node| node.text())
                        .unwrap_or_default()
                        .to_owned(),
                };
                if !value.trim().is_empty() {
                    header.push(value);
                }
            }
        }
        if first_row.is_some() && number > first_row.unwrap_or(1) && header.len() >= MAX_COLUMNS {
            break;
        }
    }
    (max_row, protected, header)
}

fn parse_relationships(xml: &str) -> BTreeMap<String, String> {
    let Ok(document) = Document::parse(xml) else {
        return BTreeMap::new();
    };
    document
        .descendants()
        .filter(|node| node.has_tag_name("Relationship"))
        .filter_map(|node| {
            Some((
                node.attribute("Id")?.to_owned(),
                node.attribute("Target")?.to_owned(),
            ))
        })
        .collect()
}

fn shared_strings(xml: &str) -> Option<Vec<String>> {
    let document = Document::parse(xml).ok()?;
    Some(
        document
            .descendants()
            .filter(|node| node.has_tag_name("si"))
            .map(|node| {
                node.descendants()
                    .filter(|child| child.has_tag_name("t"))
                    .filter_map(|child| child.text())
                    .collect::<String>()
            })
            .collect(),
    )
}

fn read_xml(archive: &mut ZipArchive<std::fs::File>, name: &str) -> Result<String> {
    let mut entry = archive
        .by_name(name)
        .map_err(|_| RuntimeError::Input("Workbook metadata is invalid".to_owned()))?;
    if entry.size() > MAX_XML {
        return Err(RuntimeError::Input(
            "Workbook metadata is too large".to_owned(),
        ));
    }
    let mut bytes = Vec::new();
    entry.read_to_end(&mut bytes)?;
    String::from_utf8(bytes)
        .map_err(|_| RuntimeError::Input("Workbook metadata is invalid".to_owned()))
}

fn now() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_default()
}
