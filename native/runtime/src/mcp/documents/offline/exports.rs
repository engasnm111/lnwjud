//! File-only Office exports. Embedded objects, linked databases and HTML are inert.
use super::*;
use sha2::{Digest, Sha256};

pub(super) fn database(read: &Read<'_>, req: Database, preflight: bool) -> Result<Value> {
    read.host.check_workspace(req.workspace_id.as_deref())?;
    let select = Selection::new(req.start, req.limit)?;
    let table = match (req.action, req.table.as_deref()) {
        (DatabaseAction::ListObjects, None) => None,
        (DatabaseAction::ReadRows, Some(s)) if !s.trim().is_empty() => Some(s),
        _ => return Err(invalid("Supply table only for read_rows")),
    };
    let max = 2 * 1024 * 1024;
    let file = read.open(&req.file_path, &["xml"], max)?;
    if preflight {
        return Ok(json!({"admitted":true,"executed":false}));
    }
    let mut text = String::new();
    file.take(max + 1)
        .read_to_string(&mut text)
        .map_err(read_io_error)?;
    if text.len() as u64 > max {
        return Err(limit());
    }
    guard_text(&text)?;
    let doc = openxml::parse(text.trim_start_matches('\u{feff}'), "dataroot")?;
    let mut counts = std::collections::BTreeMap::<_, usize>::new();
    let mut rows = Vec::new();
    for row in doc.root_element().children().filter(|n| n.is_element()) {
        read.check()?;
        let name = row.tag_name().name();
        let count = counts.entry(name).or_default();
        *count += 1;
        if table != Some(name) || !select.includes(*count - 1) {
            continue;
        }
        let mut fields = Map::new();
        for field in row.children().filter(|n| n.is_element()) {
            let key = field.tag_name().name();
            if field.children().any(|n| n.is_element()) || fields.contains_key(key) {
                return Err(invalid("Access rows must contain distinct, flat columns"));
            }
            fields.insert(key.into(), json!(field.text().unwrap_or_default()));
        }
        rows.push(Value::Object(fields));
    }
    if let Some(table) = table {
        let count = *counts
            .get(table)
            .ok_or_else(|| RuntimeError::NotFound("Table not found in XML export".into()))?;
        Ok(select.output("rows", count, rows))
    } else {
        let tables = counts
            .iter()
            .skip(select.offset)
            .take(select.count)
            .map(|(name, rows)| json!({"name":name,"rows":rows}))
            .collect();
        Ok(select.output("tables", counts.len(), tables))
    }
}

type Compound = cfb::CompoundFile<std::io::Cursor<Vec<u8>>>;
fn malformed(_: std::io::Error) -> RuntimeError {
    invalid("Invalid or unsupported Office compound file")
}
fn unicode(file: &mut Compound, property: &str) -> Result<Option<String>> {
    let path = format!("__substg1.0_{property}001F");
    if !file.is_stream(&path) {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    file.open_stream(path)
        .map_err(malformed)?
        .take(MAX_OUTPUT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(malformed)?;
    if bytes.len() > MAX_OUTPUT {
        return Err(limit());
    }
    if !bytes.len().is_multiple_of(2) {
        return Err(invalid("Invalid Unicode MSG property"));
    }
    let words = bytes
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .collect::<Vec<_>>();
    let value = String::from_utf16(&words).map_err(|_| invalid("Invalid Unicode MSG text"))?;
    guard_text(&value)?;
    Ok(Some(value.trim_end_matches('\0').to_owned()))
}

pub(super) fn compound(read: &Read<'_>, name: &str, args: Args, preflight: bool) -> Result<Value> {
    let (path, extension) = if name == "office_outlook" {
        let req: Message = decode_tool(name, args)?;
        let MessageAction::ReadMessage = req.action;
        read.host.check_workspace(req.workspace_id.as_deref())?;
        (req.file_path, "msg")
    } else {
        let req: Publication = decode_tool(name, args)?;
        let PackageAction::Inspect = req.action;
        read.host.check_workspace(req.workspace_id.as_deref())?;
        (req.file_path, "pub")
    };
    let max = 16 * 1024 * 1024;
    let file = read.open(&path, &[extension], max)?;
    if preflight {
        return Ok(json!({"admitted":true,"executed":false}));
    }
    let mut data = Vec::new();
    file.take(max + 1)
        .read_to_end(&mut data)
        .map_err(read_io_error)?;
    if data.len() as u64 > max {
        return Err(limit());
    }
    let hash = hex::encode(Sha256::digest(&data));
    let mut cfb = Compound::open(std::io::Cursor::new(data)).map_err(malformed)?;
    read.check()?;
    if extension == "msg" {
        if !cfb.is_stream("__properties_version1.0") {
            return Err(invalid("Expected an Outlook MSG message"));
        }
        let subject = unicode(&mut cfb, "0037")?;
        let sender = unicode(&mut cfb, "0C1A")?;
        let body = unicode(&mut cfb, "1000")?;
        if subject.is_none() && sender.is_none() && body.is_none() {
            return Err(invalid("No supported Unicode message properties"));
        }
        let attachments = cfb
            .read_root_storage()
            .filter(|e| e.is_storage() && e.name().starts_with("__attach_version1.0_#"))
            .count();
        return Ok(
            json!({"sha256":hash,"subject":subject,"sender":sender,"plainText":body,"attachmentCount":attachments}),
        );
    }
    let quill = cfb.is_storage("Quill");
    if !cfb.is_stream("Contents") || !(quill || cfb.is_storage("Escher")) {
        return Err(invalid(
            "Expected a Publisher compound document with Quill or Escher storage",
        ));
    }
    let mut entries = Vec::new();
    for entry in cfb.read_root_storage() {
        read.check()?;
        if entries.len() >= 256 {
            return Err(limit());
        }
        entries.push(json!({"name":entry.name(),"storage":entry.is_storage(),"bytes":entry.len()}));
    }
    Ok(
        json!({"sha256":hash,"hasQuill":quill,"contentsBytes":cfb.entry("Contents").map_err(malformed)?.len(),"entries":entries}),
    )
}
