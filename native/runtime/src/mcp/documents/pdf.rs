use super::{
    CompareRequest, PdfRequest, Read, Result, Value, guard_text, invalid, json, limit,
    read_io_error,
};
use lopdf::{Document, LoadOptions};
use sha2::{Digest, Sha256};
use std::io::Read as _;

const MAX_FILE: u64 = 16 * 1024 * 1024;
const MAX_STREAM: usize = 2 * 1024 * 1024;
const MAX_PAGES: usize = 2048;

struct Pages {
    count: usize,
    first: u32,
    text: Vec<String>,
}

impl Pages {
    fn load(read: &Read<'_>, path: &str, start: Option<u32>, count: Option<u32>) -> Result<Self> {
        let first = start.unwrap_or(1);
        let count = count.unwrap_or(8);
        if !(1..=MAX_PAGES as u32).contains(&first) || !(1..=16).contains(&count) {
            return Err(invalid("Supply a one-based start_page and 1 to 16 pages"));
        }
        let mut bytes = Vec::new();
        read.open(path, &["pdf"], MAX_FILE)?
            .take(MAX_FILE + 1)
            .read_to_end(&mut bytes)
            .map_err(read_io_error)?;
        if bytes.len() as u64 > MAX_FILE {
            return Err(limit());
        }
        Self::decode(&bytes, first, count, || read.check())
    }

    fn decode(bytes: &[u8], first: u32, count: u32, check: impl Fn() -> Result<()>) -> Result<Self> {
        let malformed =
            || invalid("Expected a readable, unencrypted PDF with supported text encoding");
        if !bytes.starts_with(b"%PDF-") {
            return Err(malformed());
        }
        check()?;
        let options = LoadOptions {
            strict: true,
            max_decompressed_size: Some(MAX_STREAM),
            ..Default::default()
        };
        let doc = Document::load_mem_with_options(bytes, options).map_err(|_| malformed())?;
        if doc.is_encrypted() || doc.was_encrypted() {
            return Err(malformed());
        }
        if doc.objects.len() > 100_000 {
            return Err(limit());
        }
        check()?;
        let pages: Vec<_> = doc.page_iter().take(MAX_PAGES + 1).collect();
        if pages.len() > MAX_PAGES {
            return Err(limit());
        }
        if first as usize > pages.len() {
            return Err(invalid("Requested page is outside the PDF"));
        }
        let mut text = Vec::new();
        let mut total = 0;
        for (index, &id) in pages
            .iter()
            .enumerate()
            .skip(first as usize - 1)
            .take(count as usize)
        {
            check()?;
            if doc.get_page_fonts(id).map_err(|_| malformed())?.len() > 128 {
                return Err(limit());
            }
            let content = doc
                .extract_text_with_limit(&[index as u32 + 1], MAX_STREAM)
                .map_err(|_| malformed())?;
            total += content.len();
            if total > super::MAX_OUTPUT / 2 {
                return Err(limit());
            }
            guard_text(&content)?;
            text.push(content);
        }
        Ok(Self {
            count: pages.len(),
            first,
            text,
        })
    }

    fn complete(&self) -> bool {
        self.first == 1 && self.text.len() == self.count
    }
}

pub(super) fn preview(bytes:&[u8], check: impl Fn() -> Result<()>) -> Result<(Vec<String>,bool)> {
    let pages = Pages::decode(bytes, 1, 16, check)?;
    let more = !pages.complete();
    Ok((pages.text,more))
}

fn tables(text: &str, page: u32) -> Vec<Value> {
    static SEPARATOR: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let separator = SEPARATOR
        .get_or_init(|| regex::Regex::new(r" *\| *|\t+| {2,}").expect("valid PDF cell separator"));
    let mut found = Vec::new();
    let mut rows: Vec<Vec<&str>> = Vec::new();
    let mut start = 0;
    for (index, line) in text.lines().chain(std::iter::once("")).enumerate() {
        let cells: Vec<_> = separator
            .split(line.trim().trim_matches('|').trim())
            .map(str::trim)
            .take(33)
            .collect();
        let valid = (2..=32).contains(&cells.len()) && cells.iter().all(|s| !s.is_empty());
        if !valid || rows.first().is_some_and(|r| r.len() != cells.len()) || rows.len() >= 128 {
            if rows.len() >= 2 {
                found.push(
                    json!({"page":page,"startLine":start,"columns":rows[0].len(),"rows":rows}),
                );
            }
            rows.clear();
        }
        if valid {
            if rows.is_empty() {
                start = index + 1;
            }
            rows.push(cells);
        }
    }
    found
}

pub(super) fn inspect(read: &Read<'_>, req: PdfRequest, extract: bool) -> Result<Value> {
    let pdf = Pages::load(read, &req.file_path, req.start_page, req.max_pages)?;
    let mut result = json!({"pages":pdf.count,"firstPage":pdf.first,"pagesRead":pdf.text.len(),
        "truncated":!pdf.complete(),"textAvailable":pdf.text.iter().any(|s| !s.trim().is_empty()),
        "characters":pdf.text.iter().map(|s| s.chars().count()).sum::<usize>(),
        "provider":"native_pdf","ocr":false});
    if extract {
        let mut all = Vec::new();
        for (index, text) in pdf.text.iter().enumerate() {
            read.check()?;
            all.extend(tables(text, pdf.first + index as u32));
            if all.len() > 128 {
                return Err(limit());
            }
        }
        result["method"] = json!("delimited_text");
        result["tables"] = Value::Array(all);
    } else {
        result["preview"] = json!(
            pdf.text
                .iter()
                .flat_map(|s| s.chars())
                .take(4000)
                .collect::<String>()
        );
        result["pageText"] = json!(pdf.text);
    }
    Ok(result)
}

pub(super) fn compare(read: &Read<'_>, req: CompareRequest) -> Result<Value> {
    let left = Pages::load(read, &req.baseline_path, req.start_page, req.max_pages)?;
    let right = Pages::load(read, &req.actual_path, req.start_page, req.max_pages)?;
    let mut changes = Vec::new();
    let mut any_delta = false;
    for index in 0..left.text.len().max(right.text.len()) {
        let hash = |s: &String| hex::encode(Sha256::digest(s.as_bytes()));
        let a = left.text.get(index).map(hash);
        let b = right.text.get(index).map(hash);
        any_delta |= a != b;
        changes.push(json!({"page":left.first+index as u32,"baselineSha256":a,"actualSha256":b,"textEqual":a==b}));
    }
    // Never assert full equality from a partial preview or image-only page.
    let complete = left.complete() && right.complete();
    let readable = left
        .text
        .iter()
        .chain(&right.text)
        .all(|s| !s.trim().is_empty());
    let equal = if any_delta || left.count != right.count {
        Some(false)
    } else if complete && readable {
        Some(true)
    } else {
        None
    };
    Ok(
        json!({"baselinePages":left.count,"actualPages":right.count,"pageCountEqual":left.count==right.count,
        "comparison":"extracted_text","complete":complete,"equal":equal,"pages":changes}),
    )
}
