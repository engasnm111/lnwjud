use super::{
    Args, ExcelRequest, OutlineAction, OutlineRequest, PackageAction, PackageRequest, Read, Result,
    SlidesAction, SlidesRequest, Value, WordAction, WordRequest, decode_tool, excel, guard_text,
    invalid, json, limit,
};
use crate::RuntimeError;
use roxmltree::{Document, Node};
use std::{io::Read as _, path::Path};
use zip::ZipArchive;

pub(super) const MAX_FILE: u64 = 64 * 1024 * 1024;
const MAX_PART: u64 = 4 * 1024 * 1024;

pub(super) fn malformed() -> RuntimeError {
    invalid("Expected a readable, unencrypted OOXML document")
}

pub(super) struct Package<R = cap_std::fs::File> {
    archive: ZipArchive<R>,
    remaining: u64,
}

impl<R: std::io::Read + std::io::Seek> Package<R> {
    pub(super) fn new(file: R) -> Result<Self> {
        let mut archive = ZipArchive::new(file).map_err(|_| malformed())?;
        if archive.len() > 4096 {
            return Err(limit());
        }
        // Refuse duplicate parts, overlapping entries and mismatched local
        // versus central directory records before resolving any relationships.
        archive
            .validate_header_consistency()
            .map_err(|_| malformed())?;
        Ok(Self {
            archive,
            remaining: 16 * 1024 * 1024,
        })
    }

    pub(super) fn xml(&mut self, name: &str) -> Result<String> {
        let part = self.archive.by_name(name).map_err(|_| malformed())?;
        let max = MAX_PART.min(self.remaining);
        let declared = part.size();
        if declared > max {
            return Err(limit());
        }
        let mut text = String::new();
        part.take(max + 1)
            .read_to_string(&mut text)
            .map_err(|_| malformed())?;
        if text.len() as u64 > max {
            return Err(limit());
        }
        if text.len() as u64 != declared {
            return Err(malformed());
        }
        self.remaining -= text.len() as u64;
        guard_text(&text)?;
        Ok(text)
    }

    pub(super) fn names(&self) -> Result<Vec<String>> {
        self.archive
            .file_names()
            .map(|item| item.map(|name| name.into_owned()).map_err(|_| malformed()))
            .collect()
    }
}

pub(super) fn parse<'a>(text: &'a str, root: &str) -> Result<Document<'a>> {
    let options = roxmltree::ParsingOptions {
        nodes_limit: 150_000,
        allow_dtd: false,
        ..Default::default()
    };
    let document = Document::parse_with_options(text, options).map_err(|_| malformed())?;
    if !document.root_element().has_tag_name(root) {
        return Err(malformed());
    }
    Ok(document)
}

/// Resolve an exact relationship inside the expected OOXML folder. Reading
/// package members never extracts files, follows URLs, or traverses directories.
pub(super) fn related(
    rels: &Document<'_>,
    node: Node<'_, '_>,
    root: &str,
    folder: &str,
) -> Result<String> {
    let id = node
        .attributes()
        .find(|a| a.name() == "id" && a.namespace().is_some())
        .ok_or_else(malformed)?
        .value();
    let mut candidates = rels
        .root_element()
        .children()
        .filter(|n| n.has_tag_name("Relationship") && n.attribute("Id") == Some(id));
    let item = candidates.next().ok_or_else(malformed)?;
    if candidates.next().is_some()
        || item
            .attribute("TargetMode")
            .is_some_and(|m| m != "Internal")
    {
        return Err(malformed());
    }
    let target = item.attribute("Target").ok_or_else(malformed)?;
    let path = if let Some(absolute) = target.strip_prefix('/') {
        absolute.to_owned()
    } else {
        format!("{root}/{target}")
    };
    let prefix = if folder.is_empty() {
        format!("{root}/")
    } else {
        format!("{root}/{folder}/")
    };
    let tail = path.strip_prefix(&prefix).ok_or_else(malformed)?;
    if !tail.ends_with(".xml") || tail.contains(['/', '\\', ':', '%']) || tail.contains("..") {
        return Err(malformed());
    }
    Ok(path)
}

pub(super) fn runs(node: Node<'_, '_>) -> Result<String> {
    let mut text = String::new();
    for part in node.descendants().filter(Node::is_element) {
        match part.tag_name().name() {
            "t" => text.push_str(part.text().unwrap_or("")),
            "tab" => text.push('\t'),
            "br" | "cr" => text.push('\n'),
            _ => {}
        }
        if text.len() > 64 * 1024 {
            return Err(limit());
        }
    }
    guard_text(&text)?;
    Ok(text)
}

fn segment(start: Option<usize>, count: Option<usize>, max: usize) -> Result<(usize, usize)> {
    let start = start.unwrap_or(1);
    let count = count.unwrap_or(max);
    if !(1..=150_000).contains(&start) || !(1..=max).contains(&count) {
        return Err(invalid("Invalid document selection interval"));
    }
    Ok((start - 1, count))
}

pub(super) fn leaf(read: &Read<'_>, name: &str, args: Args, preflight: bool) -> Result<Value> {
    macro_rules! package {
        ($req:ident, $($extension:literal),+) => {{
            read.host.check_workspace($req.workspace_id.as_deref())?;
            let file = read.open(&$req.file_path,&[$($extension),+],MAX_FILE)?;
            if preflight { return Ok(json!({"admitted":true,"executed":false})); }
            Package::new(file)?
        }};
    }
    match name {
        "office" => {
            let req: PackageRequest = decode_tool(name, args)?;
            let PackageAction::Inspect = req.action.unwrap_or(PackageAction::Inspect);
            let mut package = package!(req, "docx", "xlsx", "pptx");
            inventory(read, &mut package, &req.file_path)
        }
        "office_word" => {
            let req: WordRequest = decode_tool(name, args)?;
            let (start, count) = segment(req.start_paragraph, req.limit, 500)?;
            let mut package = package!(req, "docx");
            word(read, &mut package, req.action, start, count)
        }
        "office_excel" => {
            let req: ExcelRequest = decode_tool(name, args)?;
            let selection = excel::selection(&req)?;
            let mut package = package!(req, "xlsx");
            excel::inspect(read, &mut package, req, selection)
        }
        "office_powerpoint" => {
            let req: SlidesRequest = decode_tool(name, args)?;
            let selected = match (req.action, req.slide) {
                (SlidesAction::ListSlides, None) => None,
                (SlidesAction::ReadSlide, Some(number @ 1..=512)) => Some(number - 1),
                _ => return Err(invalid("Supply a one-based slide only for read_slide")),
            };
            let mut package = package!(req, "pptx");
            slides(
                read,
                &mut package,
                selected.unwrap_or(0),
                if selected.is_some() { 1 } else { 32 },
                selected.is_none(),
            )
        }
        "office_ppt" => {
            let req: OutlineRequest = decode_tool(name, args)?;
            let OutlineAction::Read = req.action;
            let (start, count) = segment(req.start_slide, req.limit, 32)?;
            let mut package = package!(req, "pptx");
            slides(read, &mut package, start, count, false)
        }
        _ => Err(invalid("Unsupported Office reader")),
    }
}

fn inventory(read: &Read<'_>, package: &mut Package, path: &str) -> Result<Value> {
    let extension = Path::new(path)
        .extension()
        .and_then(|v| v.to_str())
        .ok_or_else(malformed)?
        .to_ascii_lowercase();
    let (main, root) = match extension.as_str() {
        "docx" => ("word/document.xml", "document"),
        "xlsx" => ("xl/workbook.xml", "workbook"),
        "pptx" => ("ppt/presentation.xml", "presentation"),
        _ => return Err(malformed()),
    };
    parse(&package.xml(main)?, root)?;
    let names = package.names()?;
    let mut external = 0;
    for member in names.iter().filter(|p| p.ends_with(".rels")) {
        read.check()?;
        let text = package.xml(member)?;
        let rels = parse(&text, "Relationships")?;
        external += rels
            .root_element()
            .children()
            .filter(|node| {
                node.has_tag_name("Relationship")
                    && node.attribute("TargetMode") == Some("External")
            })
            .count();
    }
    Ok(json!({"format":extension,"parts":names.len(),
        "media":names.iter().filter(|p| p.contains("/media/")&&!p.ends_with('/')).count(),
        "embeddedObjects":names.iter().filter(|p| p.contains("/embeddings/")&&!p.ends_with('/')).count(),
        "externalRelationships":external,"vbaProjectPresent":names.iter().any(|p| p.to_ascii_lowercase().ends_with("/vbaproject.bin"))}))
}

fn word(
    read: &Read<'_>,
    package: &mut Package,
    action: WordAction,
    start: usize,
    count: usize,
) -> Result<Value> {
    let xml = package.xml("word/document.xml")?;
    let doc = parse(&xml, "document")?;
    let body = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("body"))
        .ok_or_else(malformed)?;
    let mut paragraphs = Vec::new();
    let mut total = 0usize;
    let mut headings = 0;
    let mut matched = 0;
    let mut bytes = 0;
    for node in body.descendants().filter(|n| n.has_tag_name("p")) {
        read.check()?;
        let index = total;
        total += 1;
        let style = node
            .children()
            .find(|n| n.has_tag_name("pPr"))
            .and_then(|n| n.children().find(|c| c.has_tag_name("pStyle")))
            .and_then(|n| n.attributes().find(|a| a.name() == "val"))
            .map(|a| a.value())
            .unwrap_or("");
        let heading = style.to_ascii_lowercase().starts_with("heading");
        if heading {
            headings += 1;
        }
        if action == WordAction::Inspect
            || index < start
            || (action == WordAction::ListHeadings && !heading)
        {
            continue;
        }
        matched += 1;
        if paragraphs.len() == count {
            continue;
        }
        let text = runs(node)?;
        bytes += text.len() + style.len();
        if bytes > super::MAX_OUTPUT {
            return Err(limit());
        }
        paragraphs.push(json!({"paragraph":index+1,"style":style,"text":text}));
    }
    let mut result = json!({"paragraphCount":total, "headingCount":headings,
        "tableCount":body.descendants().filter(|n| n.has_tag_name("tbl")).count()});
    if action != WordAction::Inspect {
        if start >= total && start != 0 {
            return Err(invalid("Paragraph is outside the document"));
        }
        result["truncated"] = json!(matched > paragraphs.len());
        result["paragraphs"] = Value::Array(paragraphs);
    }
    Ok(result)
}

fn slides(
    read: &Read<'_>,
    package: &mut Package,
    start: usize,
    count: usize,
    titles: bool,
) -> Result<Value> {
    let source = package.xml("ppt/presentation.xml")?;
    let rels = package.xml("ppt/_rels/presentation.xml.rels")?;
    let doc = parse(&source, "presentation")?;
    let rels = parse(&rels, "Relationships")?;
    let ids: Vec<_> = doc
        .descendants()
        .filter(|n| n.has_tag_name("sldId"))
        .collect();
    if ids.len() > 512 {
        return Err(limit());
    }
    if start >= ids.len() {
        return Err(invalid("Slide is outside the presentation"));
    }
    let mut slides = Vec::new();
    let mut bytes = 0;
    for (index, node) in ids.iter().enumerate().skip(start).take(count) {
        read.check()?;
        let member = related(&rels, *node, "ppt", "slides")?;
        let source = package.xml(&member)?;
        let slide = parse(&source, "sld")?;
        let mut lines = Vec::new();
        for node in slide.descendants().filter(|n| n.has_tag_name("p")) {
            let text = runs(node)?;
            if text.trim().is_empty() {
                continue;
            }
            bytes += text.len();
            if bytes > super::MAX_OUTPUT {
                return Err(limit());
            }
            lines.push(text);
            if titles {
                break;
            }
        }
        let mut item = json!({"slide":index+1,"title":lines.first(),
            "hidden":matches!(slide.root_element().attribute("show"),Some("0"|"false"))});
        if !titles {
            item["text"] = json!(lines.join("\n"));
        }
        slides.push(item);
    }
    Ok(json!({"slideCount":ids.len(),"truncated":start+slides.len()<ids.len(),"slides":slides}))
}
