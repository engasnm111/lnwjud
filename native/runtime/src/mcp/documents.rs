//! In-process reads of guarded workspace files. No Office automation, macro
//! evaluation, external relationship resolution, or executable discovery.
use super::{McpHost, ToolContract, decode_tool, policy::Permission, workspace_files::read_tool};
use crate::{
    Result, RuntimeError,
    files::{contains_credentials, read_io_error, secret_access_denied},
    optional_tools::{self, Provider},
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    path::Path,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

mod excel;
mod preview;
pub(crate) use preview::git_preview;
mod merge;
mod openxml;
mod pdf;
#[cfg(test)]
mod tests;

type Args = Map<String, Value>;
const MAX_OUTPUT: usize = 512 * 1024;
const OFFICE_LEAVES: &[&str] = &[
    "office",
    "office_word",
    "office_excel",
    "office_powerpoint",
    "office_ppt",
    "office_convert",
    "office_visio",
    "office_contacts",
    "office_calendar",
    "office_tasks",
    "office_project",
    "office_outlook",
    "office_access",
    "office_publisher",
];

fn invalid(message: &str) -> RuntimeError {
    RuntimeError::Input(message.to_owned())
}

fn limit() -> RuntimeError {
    RuntimeError::Limit("Document exceeds the bounded inspection limits".into())
}

fn guard_text(text: &str) -> Result<()> {
    if contains_credentials(text.as_bytes()) {
        return Err(secret_access_denied());
    }
    Ok(())
}

fn bounded(output: Value) -> Result<Value> {
    let bytes = serde_json::to_vec(&output).map_err(|_| RuntimeError::Unavailable)?;
    if bytes.len() > MAX_OUTPUT {
        return Err(limit());
    }
    if contains_credentials(&bytes) {
        return Err(secret_access_denied());
    }
    Ok(output)
}

struct Read<'a> {
    host: &'a McpHost,
    deadline: Instant,
}

impl Read<'_> {
    fn check(&self) -> Result<()> {
        if self.host.cancelled.load(Ordering::Acquire) {
            return Err(RuntimeError::Unavailable);
        }
        if Instant::now() >= self.deadline {
            return Err(RuntimeError::Limit("Document inspection timed out".into()));
        }
        Ok(())
    }

    fn open(&self, path: &str, allowed: &[&str], max_bytes: u64) -> Result<cap_std::fs::File> {
        self.check()?;
        let files = &self.host.files;
        let relative = files.read_input_path(Path::new(path), false)?;
        let canonical = files.canonical_read_path(&relative)?;
        for p in [&relative, &canonical] {
            if !p
                .extension()
                .is_some_and(|ext| allowed.iter().any(|a| ext.eq_ignore_ascii_case(a)))
            {
                return Err(invalid("Document extension does not match this reader"));
            }
        }
        let file = files.open_guarded_read(&canonical)?;
        if file.metadata().map_err(read_io_error)?.len() > max_bytes {
            return Err(limit());
        }
        Ok(file)
    }
}

macro_rules! actions {
    ($name:ident, $($variant:ident),+) => {
        #[derive(Deserialize, JsonSchema, Clone, Copy, PartialEq)]
        #[serde(rename_all="snake_case")]
        enum $name { $($variant),+ }
    };
}
actions!(PackageAction, Inspect);
actions!(WordAction, ReadText, Inspect, ListHeadings);
actions!(ExcelAction, ListSheets, Inspect, ReadRange);
actions!(SlidesAction, ListSlides, ReadSlide);
actions!(OutlineAction, Read);

macro_rules! document {
    ($name:ident, $($field:ident: $ty:ty),+) => {
        #[derive(Deserialize, JsonSchema)]
        #[serde(deny_unknown_fields)]
        struct $name {
            #[serde(rename="workspaceId")]
            workspace_id: Option<String>,
            #[serde(alias="file", alias="path")]
            #[schemars(length(min=1,max=4096))]
            file_path: String,
            $($field: $ty),+
        }
    };
}
document!(PackageRequest, action: Option<PackageAction>);
document!(WordRequest, action: WordAction, start_paragraph: Option<usize>, limit: Option<usize>);
document!(ExcelRequest, action: ExcelAction, sheet: Option<String>, range: Option<String>);
document!(SlidesRequest, action: SlidesAction, slide: Option<usize>);
document!(OutlineRequest, action: OutlineAction, start_slide: Option<usize>, limit: Option<usize>);
document!(PdfRequest, start_page: Option<u32>, max_pages: Option<u32>);

mod offline;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CompareRequest {
    #[serde(rename = "workspaceId")]
    workspace_id: Option<String>,
    #[serde(alias = "baseline", alias = "left_path", alias = "left")]
    baseline_path: String,
    #[serde(alias = "actual", alias = "right_path", alias = "right")]
    actual_path: String,
    start_page: Option<u32>,
    max_pages: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StatusRequest {
    #[serde(rename = "workspaceId")]
    workspace_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Operation {
    tool: String,
    input: Args,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BatchRequest {
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 8))]
    operations: Vec<Operation>,
    #[serde(alias = "dry_run")]
    dry_run: Option<bool>,
}

pub(super) fn tools() -> Vec<ToolContract> {
    let mut list = vec![
        read_tool::<StatusRequest>(
            "office_status",
            "Report enabled native Office readers, supported workspace file formats and limits. No online services are contacted.",
        ),
        read_tool::<PackageRequest>(
            "office",
            "Inspect a workspace DOCX, XLSX or PPTX package, including media, embedded objects and linked resources, without opening them.",
        ),
        read_tool::<WordRequest>(
            "office_word",
            "Inspect a DOCX, read bounded paragraphs or list styled headings. start_paragraph is one-based and limit is at most 500.",
        ),
        read_tool::<ExcelRequest>(
            "office_excel",
            "List XLSX sheets, inspect the selected sheet or read a cached A1 range of up to 512 cells. Never recalculates formulas.",
        ),
        read_tool::<SlidesRequest>(
            "office_powerpoint",
            "List PPTX slide titles in presentation order or read one slide by its one-based slide number.",
        ),
        read_tool::<OutlineRequest>(
            "office_ppt",
            "Read a PPTX text outline across slides in presentation order. Supply start_slide and limit to page through up to 32 slides at a time.",
        ),
        read_tool::<BatchRequest>(
            "office_batch",
            "Preflight up to eight Office file reads. By default dryRun checks access and inputs only. Set dryRun=false to return document results.",
        ),
        read_tool::<PdfRequest>(
            "inspect_pdf",
            "Read PDF page count and bounded page text locally. start_page is one-based. max_pages defaults to 8 and is at most 16. No OCR.",
        ),
        read_tool::<PdfRequest>(
            "pdf_extract_tables",
            "Detect repeated table rows in PDF text separated by tabs, pipes or runs of spaces. Returns page numbers and cells. No OCR.",
        ),
        read_tool::<CompareRequest>(
            "compare_pdf_pages",
            "Compare two workspace PDFs by total page count and per-page extracted text hashes. Supply start_page and max_pages for a bounded page interval.",
        ),
    ];
    list.extend(offline::tools());
    list.push(super::schema_tool::<merge::Merge>("docx_merge","Merge 2–8 DOCX files into a new text-only DOCX. Formatting, images and links are omitted. Review the default plan before dryRun=false with confirmation and approval."));
    list
}

pub(super) fn permission(name: &str) -> Option<Permission> {
    if name == "docx_merge" {
        return Some(Permission::Write);
    }
    (OFFICE_LEAVES.contains(&name)
        || matches!(
            name,
            "office_status"
                | "office_batch"
                | "inspect_pdf"
                | "pdf_extract_tables"
                | "compare_pdf_pages"
        ))
    .then_some(Permission::Read)
}

pub(super) fn invoke(host: &McpHost, name: &str, arguments: Args) -> Result<Value> {
    let read = Read {
        host,
        deadline: Instant::now() + Duration::from_secs(20),
    };
    read.check()?;
    if (name.starts_with("office") || name == "docx_merge")
        && !optional_tools::enabled_from(&*host.store.connection()?, Provider::Office)?
    {
        return Err(RuntimeError::Denied(
            "Enable the Office provider before reading Office files".into(),
        ));
    }
    let result = match name {
        "docx_merge" => merge::run(&read, decode_tool(name, arguments)?)?,
        "office_status" => {
            let request: StatusRequest = decode_tool(name, arguments)?;
            host.check_workspace(request.workspace_id.as_deref())?;
            let visible = host.visible_tools();
            let readers: Vec<_> = OFFICE_LEAVES
                .iter()
                .copied()
                .filter(|key| visible.iter().any(|t| t.name == *key))
                .collect();
            json!({"provider":"native_ooxml","readOnly":true,"readers":readers,
                "formats":["docx","xlsx","pptx","vsdx","vcf","ics","xml","msg","pub"],"macrosExecuted":false,"formulaEvaluation":false,
                "maxFileBytes":openxml::MAX_FILE,"maxBatchOperations":8})
        }
        "office_batch" => {
            let request: BatchRequest = decode_tool(name, arguments)?;
            host.check_workspace(request.workspace_id.as_deref())?;
            batch(&read, request)?
        }
        "inspect_pdf" | "pdf_extract_tables" => {
            let request: PdfRequest = decode_tool(name, arguments)?;
            host.check_workspace(request.workspace_id.as_deref())?;
            pdf::inspect(&read, request, name == "pdf_extract_tables")?
        }
        "compare_pdf_pages" => {
            let request: CompareRequest = decode_tool(name, arguments)?;
            host.check_workspace(request.workspace_id.as_deref())?;
            pdf::compare(&read, request)?
        }
        _ if OFFICE_LEAVES.contains(&name) => leaf(&read, name, arguments, false)?,
        _ => return Err(invalid("Unknown document reader")),
    };
    read.check()?;
    bounded(result)
}

fn leaf(read: &Read<'_>, name: &str, args: Args, preflight: bool) -> Result<Value> {
    if matches!(
        name,
        "office" | "office_excel" | "office_word" | "office_ppt" | "office_powerpoint"
    ) {
        openxml::leaf(read, name, args, preflight)
    } else {
        offline::invoke(read, name, args, preflight)
    }
}

fn batch(read: &Read<'_>, request: BatchRequest) -> Result<Value> {
    if !(1..=8).contains(&request.operations.len()) {
        return Err(invalid("Supply 1 to 8 Office file reads"));
    }
    let dry = request.dry_run.unwrap_or(true);
    let mut results = Vec::new();
    // All operations must be typed, scoped and admitted before reading a single
    // XML part. Recheck each leaf at dispatch, including individual tool toggles.
    for preflight in [true, false] {
        if dry && !preflight {
            break;
        }
        results.clear();
        let mut bytes = 0usize;
        for op in &request.operations {
            read.check()?;
            if !OFFICE_LEAVES.contains(&op.tool.as_str()) {
                return Err(invalid(
                    "Only individual Office document readers can be batched",
                ));
            }
            let mut input = op.input.clone();
            input
                .entry("workspaceId")
                .or_insert_with(|| json!(read.host.files.workspace().id));
            let (child, _) = read.host.admit(&op.tool, &input)?;
            if child.files.workspace() != read.host.files.workspace() {
                return Err(RuntimeError::Denied(
                    "Office reads must stay in the same project".into(),
                ));
            }
            let output = leaf(read, &op.tool, input, preflight)?;
            bytes += serde_json::to_vec(&output)
                .map_err(|_| RuntimeError::Unavailable)?
                .len();
            if bytes > MAX_OUTPUT {
                return Err(limit());
            }
            results.push(json!({"tool":op.tool,"result":output}));
        }
    }
    Ok(json!({"dryRun":dry,"executed":!dry,"operationCount":results.len(),"results":results}))
}
