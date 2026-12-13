use super::{
    ExcelAction, ExcelRequest, Read, Result, Value, guard_text, invalid, json, limit,
    openxml::{Package, malformed, parse, related, runs},
    secret_access_denied,
};
use roxmltree::Node;

#[derive(Clone, Copy)]
pub(super) struct Range {
    top: usize,
    left: usize,
    rows: usize,
    columns: usize,
}

fn position(reference: &str) -> Option<(usize, usize)> {
    let split = reference.find(|c: char| c.is_ascii_digit())?;
    let (letters, digits) = reference.split_at(split);
    if !(1..=3).contains(&letters.len())
        || digits.starts_with('0')
        || !letters.bytes().all(|c| c.is_ascii_alphabetic())
    {
        return None;
    }
    let column = letters.bytes().fold(0usize, |v, c| {
        v * 26 + usize::from(c.to_ascii_uppercase() - b'A' + 1)
    });
    let row = digits.parse::<usize>().ok()?;
    (row <= 1_048_576 && column <= 16_384).then_some((row, column))
}

pub(super) fn selection(req: &ExcelRequest) -> Result<Option<Range>> {
    if req
        .sheet
        .as_ref()
        .is_some_and(|s| s.trim().is_empty() || s.len() > 256)
        || (req.action == ExcelAction::ListSheets && req.sheet.is_some())
    {
        return Err(invalid("Choose a valid worksheet name"));
    }
    let Some(range) = &req.range else {
        return if req.action == ExcelAction::ReadRange {
            Err(invalid("read_range requires an A1 range"))
        } else {
            Ok(None)
        };
    };
    if req.action != ExcelAction::ReadRange {
        return Err(invalid("Only read_range accepts a range"));
    }
    let (first, last) = range.split_once(':').unwrap_or((range, range));
    let bad = || invalid("Invalid or oversized A1 range");
    let (top, left) = position(first).ok_or_else(bad)?;
    let (bottom, right) = position(last).ok_or_else(bad)?;
    let rows = bottom.checked_sub(top).ok_or_else(bad)? + 1;
    let columns = right.checked_sub(left).ok_or_else(bad)? + 1;
    if rows > 128 || columns > 32 || rows * columns > 512 {
        return Err(bad());
    }
    Ok(Some(Range {
        top,
        left,
        rows,
        columns,
    }))
}

fn literal(cell: Node<'_, '_>, shared: &[String]) -> Result<Value> {
    let source = cell
        .children()
        .find(|n| n.has_tag_name("v"))
        .and_then(|n| n.text());
    let value = match (cell.attribute("t"), source) {
        (Some("inlineStr"), _) => Value::String(runs(cell)?),
        (_, None) => Value::Null,
        (Some("s"), Some(index)) => Value::String(
            shared
                .get(index.parse::<usize>().map_err(|_| malformed())?)
                .ok_or_else(malformed)?
                .clone(),
        ),
        (Some("b"), Some("1")) => Value::Bool(true),
        (Some("b"), Some("0")) => Value::Bool(false),
        (Some("str" | "e" | "d"), Some(text)) => Value::String(text.to_owned()),
        (_, Some(text)) => Value::Number(
            text.parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .ok_or_else(malformed)?,
        ),
    };
    if let Some(text) = value.as_str() {
        if text.len() > 64 * 1024 {
            return Err(limit());
        }
        guard_text(text)?;
    }
    Ok(value)
}

fn read_range(
    check: impl Fn() -> Result<()>,
    sheet: &roxmltree::Document<'_>,
    shared: &[String],
    range: Range,
) -> Result<Value> {
    let mut values = vec![vec![Value::Null; range.columns]; range.rows];
    let mut bytes = 0;
    for cell in sheet.descendants().filter(|n| n.has_tag_name("c")) {
        check()?;
        let (row, column) = cell
            .attribute("r")
            .and_then(position)
            .ok_or_else(malformed)?;
        let inside = (range.top..range.top + range.rows).contains(&row)
            && (range.left..range.left + range.columns).contains(&column);
        // Include header positions in the check even when the requested
        // rectangle begins one column or several rows after a sensitive label.
        let header = (row <= range.top
            && (range.left..range.left + range.columns).contains(&column))
            || (column <= range.left && (range.top..range.top + range.rows).contains(&row));
        if !inside && !header {
            continue;
        }
        let value = literal(cell, shared)?;
        if let Some(text) = value.as_str() {
            bytes += text.len();
            if bytes > super::MAX_OUTPUT {
                return Err(limit());
            }
            if matches!(
                text.trim()
                    .trim_end_matches(':')
                    .to_ascii_lowercase()
                    .as_str(),
                "api key"
                    | "api_key"
                    | "access token"
                    | "access_token"
                    | "password"
                    | "client secret"
                    | "client_secret"
                    | "private key"
                    | "private_key"
            ) {
                return Err(secret_access_denied());
            }
        }
        if inside {
            values[row - range.top][column - range.left] = value;
        }
    }
    Ok(json!(values))
}

pub(super) fn inspect(
    read: &Read<'_>,
    package: &mut Package,
    req: ExcelRequest,
    range: Option<Range>,
) -> Result<Value> {
    let xml = package.xml("xl/workbook.xml")?;
    let doc = parse(&xml, "workbook")?;
    let sheets: Vec<_> = doc
        .descendants()
        .filter(|n| n.has_tag_name("sheet"))
        .collect();
    if sheets.is_empty() {
        return Err(malformed());
    }
    if sheets.len() > 1024 {
        return Err(limit());
    }
    let mut names = Vec::new();
    for sheet in &sheets {
        let name = sheet.attribute("name").ok_or_else(malformed)?;
        guard_text(name)?;
        names.push(json!({"name":name,"state":sheet.attribute("state").unwrap_or("visible")}));
    }
    if req.action == ExcelAction::ListSheets {
        return Ok(json!({"sheets":names}));
    }
    let selected = match req.sheet {
        None => sheets[0],
        Some(ref name) => *sheets
            .iter()
            .find(|n| n.attribute("name") == Some(name.as_str()))
            .ok_or_else(|| invalid("Requested worksheet was not found"))?,
    };
    let links = package.xml("xl/_rels/workbook.xml.rels")?;
    let target = related(
        &parse(&links, "Relationships")?,
        selected,
        "xl",
        "worksheets",
    )?;
    let xml = package.xml(&target)?;
    let sheet = parse(&xml, "worksheet")?;
    let mut result = json!({
        "sheet":selected.attribute("name"),
        "dimension":sheet.descendants().find(|n| n.has_tag_name("dimension")).and_then(|n| n.attribute("ref")),
        "rowCount":sheet.descendants().filter(|n| n.has_tag_name("row")).count(),
        "formulaCount":sheet.descendants().filter(|n| n.has_tag_name("f")).count(),
        "mergedRanges":sheet.descendants().filter(|n| n.has_tag_name("mergeCell")).filter_map(|n| n.attribute("ref")).take(128).collect::<Vec<_>>(),
    });
    if let Some(range) = range {
        let strings = shared_strings(package)?;
        result["values"] = read_range(|| read.check(), &sheet, &strings, range)?;
        result["range"] = json!(req.range);
        result["cachedValuesOnly"] = json!(true);
    }
    Ok(result)
}

pub(super) fn shared_strings<R: std::io::Read + std::io::Seek>(package: &mut Package<R>) -> Result<Vec<String>>{
  Ok(if package
            .names()?
            .iter()
            .any(|name| name == "xl/sharedStrings.xml")
        {
            let source = package.xml("xl/sharedStrings.xml")?;
            let table = parse(&source, "sst")?;
            table
                .root_element()
                .children()
                .filter(|n| n.has_tag_name("si"))
                .map(runs)
                .collect::<Result<Vec<_>>>()?
        } else {
            vec![]
        })
}

pub(super) fn preview(sheet:&roxmltree::Document<'_>, shared:&[String], check:impl Fn()->Result<()>) -> Result<(Value,bool)> {
    let mut rows = 0;
    let mut columns = 0;
    for cell in sheet.descendants().filter(|n|n.has_tag_name("c")){
        if !cell.children().any(|n|n.has_tag_name("v")||n.has_tag_name("is")||n.has_tag_name("f")) { continue }
        let (row,col)=cell.attribute("r").and_then(position).ok_or_else(malformed)?;
        rows=rows.max(row);
        columns=columns.max(col);
    }
    let range=Range{top:1,left:1,rows:rows.min(200),columns:columns.min(32)};
    let more=rows>range.rows||columns>range.columns;
    Ok((read_range(check,sheet,shared,range)?,more))
}
