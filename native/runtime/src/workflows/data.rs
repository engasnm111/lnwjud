use super::*;
use roxmltree::Node;
use std::collections::BTreeSet;
use std::io::Write;

type Cells = BTreeMap<u32, Option<String>>;
type Rows = BTreeMap<u32, Cells>;
const ROWS: u32 = 1_048_576;
const COLS: u32 = 16_384;

fn invalid(message: &str) -> RuntimeError {
    RuntimeError::Input(message.into())
}

pub(super) fn extension(path: &Path, ext: &str) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case(ext))
}

fn fingerprint(path: &Path) -> Result<String> {
    if !std::fs::symlink_metadata(path)?.is_file() || dunce::canonicalize(path)? != path {
        return Err(invalid("Choose a regular data file without links"));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(invalid("Input exceeds the 25 MiB limit"));
    }
    Ok(hex::encode(Sha256::digest(bytes)))
}

fn csv(text: &str) -> Result<csv::Reader<&[u8]>> {
    let text = text.trim_start_matches('\u{feff}');
    let mut quoted = false;
    let mut start = true;
    let mut closed = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\0' {
            return Err(invalid("CSV must be UTF-8 text"));
        }
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                } else {
                    quoted = false;
                    closed = true;
                }
            }
        } else if matches!(c, ',' | '\r' | '\n') {
            start = true;
            closed = false;
        } else if c == '"' && start {
            quoted = true;
            start = false;
        } else if c == '"' || closed {
            return Err(invalid("Malformed CSV quoting"));
        } else {
            start = false;
        }
    }
    if quoted {
        return Err(invalid("Unclosed CSV field"));
    }
    Ok(csv::ReaderBuilder::new()
        .has_headers(false)
        .from_reader(text.as_bytes()))
}

pub(super) fn csv_header(text: &str) -> Result<Vec<String>> {
    let row = csv(text)?
        .records()
        .next()
        .ok_or_else(|| invalid("Empty CSV"))?
        .map_err(|_| invalid("Invalid CSV header"))?;
    Ok(row.iter().take(MAX_COLUMNS).map(str::to_owned).collect())
}

fn coordinate(ref_text: &str) -> Result<(u32, u32)> {
    let text = ref_text.trim().to_ascii_uppercase();
    let count = text.bytes().take_while(u8::is_ascii_uppercase).count();
    if !(1..=3).contains(&count) || !text[count..].bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid("Expected a cell such as A1"));
    }
    let col = text[..count]
        .bytes()
        .fold(0, |n, b| n * 26 + u32::from(b - b'A') + 1);
    let row = text[count..]
        .parse::<u32>()
        .map_err(|_| invalid("Invalid row number"))?;
    if row == 0 || row > ROWS || col > COLS {
        return Err(invalid("Cell is outside the worksheet"));
    }
    Ok((row, col))
}

fn column(mut n: u32) -> String {
    let mut name = String::new();
    while n > 0 {
        n -= 1;
        name.insert(0, (b'A' + (n % 26) as u8) as char);
        n /= 26;
    }
    name
}

fn value(cell: Node<'_, '_>, shared: &[String]) -> Result<Option<String>> {
    let content = cell
        .children()
        .find(|n| n.has_tag_name("v"))
        .and_then(|n| n.text());
    if cell.children().any(|n| n.has_tag_name("f")) && content.is_none() {
        return Ok(None);
    }
    match cell.attribute("t") {
        Some("s") => content
            .and_then(|s| s.parse::<usize>().ok())
            .and_then(|n| shared.get(n))
            .cloned()
            .map(Some)
            .ok_or_else(|| invalid("Invalid shared string index")),
        Some("inlineStr") => Ok(Some(
            cell.descendants()
                .filter(|n| n.has_tag_name("t"))
                .filter_map(|n| n.text())
                .collect(),
        )),
        Some("e") => Ok(None),
        _ => Ok(Some(content.unwrap_or_default().to_owned())),
    }
}

fn read_sheet(xml: &str, shared: &[String]) -> Result<(Rows, bool)> {
    let doc = Document::parse(xml).map_err(|_| invalid("Damaged worksheet XML"))?;
    if !doc.root_element().has_tag_name("worksheet") {
        return Err(invalid("Missing worksheet"));
    }
    let protected = doc.descendants().any(|n| n.has_tag_name("sheetProtection"));
    let data = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("sheetData"))
        .ok_or_else(|| invalid("Missing worksheet data"))?;
    let mut rows = Rows::new();
    let mut last = 0;
    for row in data.children().filter(|n| n.has_tag_name("row")) {
        let r = row
            .attribute("r")
            .map(|v| v.parse::<u32>())
            .transpose()
            .map_err(|_| invalid("Invalid worksheet row"))?
            .unwrap_or(last + 1);
        if r <= last || r > ROWS {
            return Err(invalid("Invalid worksheet row order"));
        }
        last = r;
        let mut cells = Cells::new();
        let mut col = 0;
        for cell in row.children().filter(|n| n.has_tag_name("c")) {
            let (y, x) = cell
                .attribute("r")
                .map(coordinate)
                .transpose()?
                .unwrap_or((r, col + 1));
            if y != r || x <= col || x > COLS {
                return Err(invalid("Inconsistent cell address"));
            }
            col = x;
            cells.insert(col, value(cell, shared)?);
        }
        rows.insert(r, cells);
    }
    Ok((rows, protected))
}

pub(super) fn inspect_sheet(xml: &str, shared: &[String]) -> Result<(u32, bool, Vec<String>)> {
    let (rows, protected) = read_sheet(xml, shared)?;
    let max_row = rows.keys().next_back().copied().unwrap_or_default();
    let columns = rows
        .values()
        .next()
        .into_iter()
        .flat_map(|r| r.values())
        .flatten()
        .filter(|v| !v.trim().is_empty())
        .take(MAX_COLUMNS)
        .cloned()
        .collect();
    Ok((max_row, protected, columns))
}

fn input_rows(path: &Path, sheet: Option<&str>) -> Result<(String, Rows)> {
    if extension(path, "csv") {
        if sheet.is_some_and(|s| s != "CSV") {
            return Err(invalid("A CSV file has only one sheet named CSV"));
        }
        let text = std::fs::read_to_string(path)?;
        let mut rows = Rows::new();
        let mut count = 0;
        for row in csv(&text)?.records() {
            let row = row.map_err(|_| invalid("Check the CSV quoting and column count"))?;
            count += row.len();
            if count > 500_000 || row.len() > COLS as usize {
                return Err(invalid("CSV exceeds the supported size"));
            }
            // Spreadsheet ranges count logical records. A parser byte/line
            // position may precede the LF of a CRLF or span quoted newlines.
            let n = rows.len() as u32 + 1;
            rows.insert(
                n,
                row.into_iter()
                    .enumerate()
                    .map(|(i, s)| (i as u32 + 1, Some(s.into())))
                    .collect(),
            );
        }
        Ok(("CSV".into(), rows))
    } else if extension(path, "xlsx") {
        let info = read_workbook(path)?;
        let tab = info
            .sheets
            .iter()
            .find(|s| sheet.is_none_or(|v| s.name == v))
            .ok_or_else(|| invalid("Worksheet not found"))?;
        let mut archive =
            ZipArchive::new(std::fs::File::open(path)?).map_err(|_| invalid("Invalid workbook"))?;
        let shared = if archive
            .file_names()
            .any(|n| n.is_ok_and(|name| name == "xl/sharedStrings.xml"))
        {
            shared_strings(&read_xml(&mut archive, "xl/sharedStrings.xml")?)
                .ok_or_else(|| invalid("Invalid string table"))?
        } else {
            Vec::new()
        };
        let (rows, _) = read_sheet(&read_xml(&mut archive, &tab.member)?, &shared)?;
        Ok((tab.name.clone(), rows))
    } else {
        Err(invalid("Select a CSV or XLSX input"))
    }
}

struct Table {
    name: String,
    headers: BTreeMap<String, u32>,
    rows: Rows,
}

fn table(inputs: &BTreeMap<String, String>) -> Result<Table> {
    let (name, mut rows) = input_rows(
        Path::new(&inputs["inputPath"]),
        inputs.get("sheet").map(String::as_str),
    )?;
    let ((r1, c1), (r2, c2)) = if let Some(range) = inputs.get("range") {
        let (a, b) = range
            .split_once(':')
            .ok_or_else(|| invalid("Include the header row in a range such as A1:C20"))?;
        (coordinate(a)?, coordinate(b)?)
    } else {
        (
            (
                *rows
                    .keys()
                    .next()
                    .ok_or_else(|| invalid("Input is empty"))?,
                1,
            ),
            (ROWS, COLS),
        )
    };
    if r2 < r1 || c2 < c1 {
        return Err(invalid("Range ends before its start"));
    }
    let header = rows
        .remove(&r1)
        .ok_or_else(|| invalid("The first selected row must contain headers"))?;
    let mut headers = BTreeMap::new();
    for (index, key) in header.range(c1..=c2) {
        let text = key.as_deref().unwrap_or_default().trim();
        if text.is_empty() || headers.insert(text.to_owned(), *index).is_some() {
            return Err(invalid("Column names must be nonempty and unique"));
        }
    }
    if headers.is_empty() {
        return Err(invalid("Selected range has no headers"));
    }
    rows.retain(|n, _| *n > r1 && *n <= r2);
    Ok(Table {
        name,
        headers,
        rows,
    })
}

fn keys(table: &Table, keys: &str) -> Result<Vec<u32>> {
    let fields = if table.headers.contains_key(keys) {
        vec![keys]
    } else {
        keys.split(',').map(str::trim).collect()
    };
    let mut seen = BTreeSet::new();
    fields
        .iter()
        .map(|key| {
            if !seen.insert(key) {
                return Err(invalid("Duplicate key column"));
            }
            table
                .headers
                .get(*key)
                .copied()
                .ok_or_else(|| invalid("Choose key columns from the selected header"))
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Mapping {
    schema_version: u32,
    #[serde(default)]
    cells: Vec<Value>,
    tables: Vec<Destination>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Destination {
    sheet: String,
    start_cell: String,
    columns: Vec<String>,
}

fn destination(
    inputs: &BTreeMap<String, String>,
    table: &Table,
) -> Result<(SheetInfo, Destination)> {
    let template = Path::new(&inputs["templatePath"]);
    let output = Path::new(&inputs["outputPath"]);
    let mapping = Path::new(&inputs["mappingPath"]);
    if !extension(template, "xlsx") || !extension(output, "xlsx") || !extension(mapping, "json") {
        return Err(invalid(
            "Choose XLSX template and output files and a JSON mapping",
        ));
    }
    if output.try_exists()? || output.symlink_metadata().is_ok() {
        return Err(invalid(
            "Select a new output file. Existing files are never replaced.",
        ));
    }
    let mut mapping: Mapping =
        serde_json::from_reader(std::fs::File::open(mapping)?.take(1024 * 1024))
            .map_err(|_| invalid("Invalid mapping JSON"))?;
    if mapping.schema_version != 1 || !mapping.cells.is_empty() || mapping.tables.len() != 1 {
        return Err(invalid(
            "Only one append-only table is supported. Choose a compatible mapping.",
        ));
    }
    let target = mapping.tables.remove(0);
    let sheet = read_workbook(template)?
        .sheets
        .into_iter()
        .find(|s| s.name == target.sheet)
        .ok_or_else(|| invalid("Mapping worksheet not found"))?;
    let (row, col) = coordinate(&target.start_cell)?;
    if sheet.protected
        || row <= sheet.max_row
        || target.columns.is_empty()
        || target.columns.len() as u32 + col - 1 > COLS
        || row as usize + table.rows.len() > ROWS as usize
    {
        return Err(invalid(
            "Protected worksheet, occupied range or insufficient space",
        ));
    }
    if !target.columns.iter().all(|s| table.headers.contains_key(s)) {
        return Err(invalid("The mapped columns do not exist in the input"));
    }
    Ok((sheet, target))
}

pub(super) fn inspect(inputs: &BTreeMap<String, String>) -> Result<Value> {
    let mut hashes = BTreeMap::new();
    for key in ["inputPath", "templatePath", "mappingPath"] {
        if let Some(path) = inputs.get(key) {
            hashes.insert(key, fingerprint(Path::new(path))?);
        }
    }
    let table = table(inputs)?;
    let mut preview = json!({"hashes":hashes,"sheet":table.name,"rows":table.rows.len()});
    if let Some(selected) = inputs.get("keyColumns") {
        preview["keyColumns"] = json!(keys(&table, selected)?);
        preview["comparison"] =
            json!("Trim surrounding whitespace, compare as text, exclude blank and unknown keys.");
    } else {
        let (sheet, target) = destination(inputs, &table)?;
        preview["destination"] = json!({"sheet":sheet.name,"start":target.start_cell,"columns":target.columns,"type":"text","includesHeader":true});
    }
    Ok(preview)
}

pub(super) fn execute(job: &runs::Job, draft: &Value) -> Result<Value> {
    let inputs: BTreeMap<String, String> =
        serde_json::from_value(draft["inputs"].clone()).map_err(|_| invalid("Invalid inputs"))?;
    let table = table(&inputs)?;
    if draft["templateId"] == "template-report" {
        return write_report(job, &inputs, &table);
    }
    let indices = keys(&table, &inputs["keyColumns"])?;
    let mut groups = BTreeMap::<Vec<&str>, Vec<u32>>::new();
    let mut blanks = Vec::new();
    let mut unknown = Vec::new();
    for (i, (&number, row)) in table.rows.iter().enumerate() {
        if i % 256 == 0 {
            job.check()?;
        }
        let mut key = Vec::new();
        for col in &indices {
            match row.get(col) {
                Some(None) => {
                    key.clear();
                    break;
                }
                Some(Some(text)) => key.push(text.trim()),
                None => key.push(""),
            }
        }
        if key.is_empty() {
            unknown.push(number)
        } else if key.contains(&"") {
            blanks.push(number)
        } else {
            groups.entry(key).or_default().push(number);
        }
    }
    let duplicates: Vec<_> = groups.into_values().filter(|g| g.len() > 1).collect();
    let count: usize = duplicates.iter().map(Vec::len).sum();
    let examples: Vec<_> = duplicates
        .iter()
        .take(50)
        .map(|g| g.iter().take(50).collect::<Vec<_>>())
        .collect();
    Ok(
        json!({"summary":format!("{} duplicate groups ({} rows), {} blank keys, {} unknown keys.",duplicates.len(),count,blanks.len(),unknown.len()),
        "duplicateGroups":duplicates.len(),"duplicateRows":count,"blankKeys":blanks.len(),"unknownKeys":unknown.len(),
        "duplicatePositions":examples,"blankPositions":blanks.iter().take(100).collect::<Vec<_>>(),
        "unknownPositions":unknown.iter().take(100).collect::<Vec<_>>(),
        "positionsTruncated":blanks.len()>100||unknown.len()>100||duplicates.len()>50||duplicates.iter().any(|g|g.len()>50),
        "sheet":table.name,"rows":table.rows.len(),"sources":draft["sources"]}),
    )
}
fn escape(text: &str) -> Result<String> {
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
        || text.encode_utf16().count() > 32767
    {
        return Err(invalid("Unsupported text for an Excel cell"));
    }
    Ok(text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\r', "&#13;"))
}

fn append_rows(job: &runs::Job, xml: &str, table: &Table, target: &Destination) -> Result<String> {
    use std::fmt::Write;
    let (first, col) = coordinate(&target.start_cell)?;
    let doc = Document::parse(xml).map_err(|_| invalid("Damaged worksheet"))?;
    let data = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("sheetData"))
        .ok_or_else(|| invalid("Missing sheetData"))?;
    if data.lookup_namespace_uri(None)
        != Some("http://schemas.openxmlformats.org/spreadsheetml/2006/main")
    {
        return Err(invalid("Unsupported worksheet namespace"));
    }
    for merge in doc.descendants().filter(|n| n.has_tag_name("mergeCell")) {
        let end = merge
            .attribute("ref")
            .unwrap_or_default()
            .rsplit(':')
            .next()
            .unwrap_or_default();
        if coordinate(end)?.0 >= first {
            return Err(invalid("The output could overlap merged cells"));
        }
    }
    let mut rows = String::new();
    let mut input = table.rows.values();
    for i in 0..=table.rows.len() {
        if i % 128 == 0 {
            job.check()?;
        }
        let number = first + i as u32;
        let row = if i == 0 { None } else { input.next() };
        write!(rows, "<row r=\"{number}\">").unwrap();
        for (j, key) in target.columns.iter().enumerate() {
            let text = match row {
                None => key,
                Some(row) => match row.get(&table.headers[key]) {
                    None => "",
                    Some(None) => return Err(invalid("A formula or error has no readable value")),
                    Some(Some(v)) => v.as_str(),
                },
            };
            write!(
                rows,
                "<c r=\"{}{number}\" t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is></c>",
                column(col + j as u32),
                escape(text)?
            )
            .unwrap();
        }
        rows.push_str("</row>");
        if rows.len() + xml.len() > MAX_XML as usize {
            return Err(invalid("Result exceeds the worksheet limit"));
        }
    }
    let mut edited = xml.to_string();
    let range = data.range();
    let raw = &xml[range.clone()];
    if raw.ends_with("/>") {
        edited.replace_range(range.end - 2..range.end, &format!(">{rows}</sheetData>"));
    } else {
        let end = raw
            .rfind("</sheetData>")
            .ok_or_else(|| invalid("Unsupported worksheet encoding"))?;
        edited.insert_str(range.start + end, &rows);
    }
    if let Some(dim) = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("dimension"))
    {
        if dim.range().end > range.start {
            return Err(invalid("Invalid worksheet dimension position"));
        }
        let end = dim
            .attribute("ref")
            .unwrap_or_default()
            .rsplit(':')
            .next()
            .unwrap_or_default();
        let (old_y, old_x) = coordinate(end)?;
        let last = column(old_x.max(col + target.columns.len() as u32 - 1));
        let bottom = old_y.max(first + table.rows.len() as u32);
        edited.replace_range(
            dim.range(),
            &format!("<dimension ref=\"A1:{last}{bottom}\"/>"),
        );
    }
    Ok(edited)
}

fn write_report(
    job: &runs::Job,
    inputs: &BTreeMap<String, String>,
    table: &Table,
) -> Result<Value> {
    let (sheet, target) = destination(inputs, table)?;
    let output = Path::new(&inputs["outputPath"]);
    let parent = output
        .parent()
        .ok_or_else(|| invalid("Choose an output folder"))?;
    if dunce::canonicalize(parent)? != parent {
        return Err(invalid("Output folder changed"));
    }
    let mut source = ZipArchive::new(std::fs::File::open(&inputs["templatePath"])?)
        .map_err(|_| invalid("Invalid template"))?;
    if !source
        .file_names()
        .any(|p| p.is_ok_and(|name| name == "[Content_Types].xml"))
        || source.file_names().any(|p| {
            !p.is_ok_and(|name| {
                !name.contains("vbaProject") && !name.starts_with("_xmlsignatures/")
            })
        })
    {
        return Err(invalid(
            "Unsupported signed, macro-enabled or incomplete workbook",
        ));
    }
    let expected = append_rows(job, &read_xml(&mut source, &sheet.member)?, table, &target)?;
    let mut temp = tempfile::Builder::new()
        .prefix(".lnwjud-report-")
        .suffix(".xlsx")
        .tempfile_in(parent)?;
    {
        let mut writer = zip::ZipWriter::new(temp.as_file_mut());
        for i in 0..source.len() {
            job.check()?;
            let member = source
                .by_index(i)
                .map_err(|_| invalid("Unreadable template entry"))?;
            if member
                .name()
                .map_err(|_| invalid("Invalid ZIP entry name"))?
                == sheet.member
            {
                writer
                    .start_file(&sheet.member, zip::write::SimpleFileOptions::default())
                    .map_err(|_| invalid("Cannot create worksheet"))?;
                writer.write_all(expected.as_bytes())?;
            } else {
                writer
                    .raw_copy_file(member)
                    .map_err(|_| invalid("Cannot preserve a template entry"))?;
            }
        }
        writer
            .finish()
            .map_err(|_| invalid("Cannot finish report"))?;
    }
    temp.as_file().sync_all()?;
    let verify = |path: &Path| -> Result<String> {
        let info = read_workbook(path)?;
        let final_row = coordinate(&target.start_cell)?.0 + table.rows.len() as u32;
        if !info
            .sheets
            .iter()
            .any(|s| s.name == sheet.name && s.max_row == final_row)
        {
            return Err(invalid("Report row count did not match"));
        }
        let mut zip = ZipArchive::new(std::fs::File::open(path)?)
            .map_err(|_| invalid("Cannot open report"))?;
        if zip.len() != source.len() || read_xml(&mut zip, &sheet.member)? != expected {
            return Err(invalid("Report readback failed"));
        }
        fingerprint(path)
    };
    let hash = verify(temp.path())?;
    job.publish(|| {
        temp.persist_noclobber(output).map_err(|err| err.error)?;
        Ok(())
    })?;
    if verify(output)? != hash {
        return Err(invalid("Report changed after publication"));
    }
    Ok(
        json!({"summary":format!("Verified {} data rows and a header in {}.",table.rows.len(),sheet.name),
        "rows":table.rows.len(),"sheet":sheet.name,"startCell":target.start_cell,
        "artifacts":[{"kind":"xlsx","path":output,"sha256":hash,"sizeBytes":output.metadata()?.len(),"verification":"verified"}]}),
    )
}
pub(super) fn mapping_columns(root: &Path, input: &str) -> Result<Vec<String>> {
    let path = dunce::canonicalize(resolve_inside(root, input)?)?;
    if !path.starts_with(root) || crate::files::secret_path(&path) {
        return Err(invalid("Choose an input inside the project"));
    }
    fingerprint(&path)?;
    let mut columns: Vec<_> = table(&BTreeMap::from([(
        "inputPath".into(),
        path.to_string_lossy().into_owned(),
    )]))?
    .headers
    .into_iter()
    .collect();
    columns.sort_by_key(|v| v.1);
    Ok(columns.into_iter().map(|v| v.0).collect())
}
