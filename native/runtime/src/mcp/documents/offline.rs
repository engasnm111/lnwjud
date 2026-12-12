//! Local-only Office interchange formats. The readers never open embedded
//! objects, dereference links, connect to an account, or publish invitations.
use super::*;
use std::io::Read as IoRead;

mod cards;
mod convert;
mod exports;
mod visio;

actions!(VisioAction, ListPages, ReadPage);
actions!(ContactAction, ListContacts);
actions!(EventAction, ListEvents);
actions!(TaskAction, ListTasks);
actions!(Format, Text, Markdown, Csv);
actions!(DatabaseAction, ListObjects, ReadRows);
actions!(MessageAction, ReadMessage);
document!(Database,action:DatabaseAction,table:Option<String>,start:Option<usize>,limit:Option<usize>);
document!(Message,action:MessageAction);
document!(Publication,action:PackageAction);
document!(VisioRequest,action:VisioAction,page:Option<usize>,start:Option<usize>,limit:Option<usize>);
document!(ContactRequest,action:ContactAction,start:Option<usize>,limit:Option<usize>);
document!(EventRequest,action:EventAction,start:Option<usize>,limit:Option<usize>);
document!(TaskRequest,action:TaskAction,start:Option<usize>,limit:Option<usize>);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ConvertRequest {
    #[serde(rename = "workspaceId")]
    workspace_id: Option<String>,
    source_path: String,
    #[serde(alias = "target_format")]
    format: Format,
    sheet: Option<String>,
    range: Option<String>,
}

pub(super) fn tools() -> [ToolContract; 9] {
    [
        read_tool::<Database>(
            "office_access",
            "List tables and row counts in a local Microsoft Access XML data export or read a page of rows by table. Values are text. No database connection, SQL or macros.",
        ),
        read_tool::<Message>(
            "office_outlook",
            "Read sender, subject, plain text and attachment count in a saved Unicode Outlook .msg file. No account access, HTML, attachment reads or mail delivery.",
        ),
        read_tool::<Publication>(
            "office_publisher",
            "Inspect a local Publisher .pub compound file. Report content size, SHA-256 and top-level storage manifest. Does not render or launch embedded objects.",
        ),
        read_tool::<ConvertRequest>(
            "office_convert",
            "Return DOCX paragraphs or PPTX slides as text/markdown, or a cached XLSX range as CSV. Data stays in memory. No file is written.",
        ),
        read_tool::<VisioRequest>(
            "office_visio",
            "Inspect a local VSDX diagram. List pages or supply a one-based page to read shapes, coordinates and connectors. start and limit page through results.",
        ),
        read_tool::<ContactRequest>(
            "office_contacts",
            "List names, organizations, emails and phone numbers from a workspace UTF-8 VCF file. Optional one-based start and limit up to 200.",
        ),
        read_tool::<EventRequest>(
            "office_calendar",
            "List VEVENT records in a workspace UTF-8 ICS file. Dates retain their source time zones and repeated events are not expanded. No online calendar access.",
        ),
        read_tool::<TaskRequest>(
            "office_tasks",
            "List VTODO task summaries, dates, priorities and completion in a local UTF-8 ICS file. Optional one-based start and limit up to 200.",
        ),
        read_tool::<TaskRequest>(
            "office_project",
            "Inspect tasks, milestones and dependencies in an exported Microsoft Project XML file. No MPP binary or automation is used.",
        ),
    ]
}

#[derive(Clone, Copy)]
struct Selection {
    offset: usize,
    count: usize,
}

impl Selection {
    fn new(start: Option<usize>, limit: Option<usize>) -> Result<Self> {
        let start = start.unwrap_or(1);
        let count = limit.unwrap_or(100);
        if !(1..=100_000).contains(&start) || !(1..=200).contains(&count) {
            return Err(invalid(
                "start must be one-based and limit must be between 1 and 200",
            ));
        }
        Ok(Self {
            offset: start - 1,
            count,
        })
    }
    fn includes(self, index: usize) -> bool {
        (self.offset..self.offset + self.count).contains(&index)
    }
    fn output(self, key: &str, total: usize, rows: Vec<Value>) -> Value {
        let end = self.offset + rows.len();
        let mut out = json!({"total":total,"start":self.offset+1,"truncated":end<total,"next":(end<total).then_some(end+1)});
        out[key] = Value::Array(rows);
        out
    }
}

fn project(read: &Read<'_>, text: &str, select: Selection) -> Result<Value> {
    let doc = openxml::parse(text, "Project")?;
    let tasks = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("Tasks"))
        .ok_or_else(|| invalid("Microsoft Project XML requires a Tasks collection"))?;
    let mut count = 0;
    let mut rows = Vec::new();
    for task in tasks.children().filter(|n| n.has_tag_name("Task")) {
        read.check()?;
        count += 1;
        if !select.includes(count - 1) {
            continue;
        }
        let mut row = json!({});
        for (field, key) in [
            ("UID", "uid"),
            ("ID", "id"),
            ("Name", "name"),
            ("Start", "start"),
            ("Finish", "finish"),
            ("Duration", "duration"),
            ("OutlineLevel", "outlineLevel"),
            ("PercentComplete", "percentComplete"),
            ("Deadline", "deadline"),
            ("Milestone", "milestone"),
            ("Summary", "summary"),
        ] {
            if let Some(value) = task
                .children()
                .find(|n| n.has_tag_name(field))
                .and_then(|n| n.text())
            {
                guard_text(value)?;
                row[key] = match field {
                    "Milestone" | "Summary" => match value {
                        "1" | "true" => json!(true),
                        "0" | "false" => json!(false),
                        _ => return Err(invalid("Invalid Project task flag")),
                    },
                    _ => json!(value),
                };
            }
        }
        let predecessors: Vec<_> = task
            .children()
            .filter(|n| n.has_tag_name("PredecessorLink"))
            .filter_map(|n| {
                n.children()
                    .find(|n| n.has_tag_name("PredecessorUID"))
                    .and_then(|n| n.text())
            })
            .collect();
        if predecessors.len() > 512 {
            return Err(limit());
        }
        row["predecessorUids"] = json!(predecessors);
        rows.push(row);
    }
    Ok(select.output("tasks", count, rows))
}

pub(super) fn invoke(read: &Read<'_>, name: &str, args: Args, preflight: bool) -> Result<Value> {
    macro_rules! source {
        ($ty:ty,$action:path,$ext:literal) => {{
            let req:$ty=decode_tool(name,args)?;
            let $action=req.action;
            read.host.check_workspace(req.workspace_id.as_deref())?;
            let select=Selection::new(req.start,req.limit)?;
            let max=2*1024*1024;
            let file=read.open(&req.file_path,&[$ext],max)?;
            if preflight { return Ok(json!({"admitted":true,"executed":false})); }
            let mut text=String::new();
            file.take(max+1).read_to_string(&mut text).map_err(read_io_error)?;
            if text.len() as u64>max { return Err(limit()); }
            guard_text(&text)?;
            (text,select)
        }};
    }
    let (source, select) = match name {
        "office_access" => return exports::database(read, decode_tool(name, args)?, preflight),
        "office_outlook" | "office_publisher" => {
            return exports::compound(read, name, args, preflight);
        }
        "office_convert" => return convert::run(read, decode_tool(name, args)?, preflight),
        "office_visio" => return visio::run(read, decode_tool(name, args)?, preflight),
        "office_contacts" => source!(ContactRequest, ContactAction::ListContacts, "vcf"),
        "office_calendar" => source!(EventRequest, EventAction::ListEvents, "ics"),
        "office_tasks" => source!(TaskRequest, TaskAction::ListTasks, "ics"),
        "office_project" => source!(TaskRequest, TaskAction::ListTasks, "xml"),
        _ => return Err(invalid("Unknown Office interchange reader")),
    };
    let text = source.strip_prefix('\u{feff}').unwrap_or(&source);
    if name == "office_project" {
        project(read, text, select)
    } else {
        cards::read_records(read, name, text, select)
    }
}
