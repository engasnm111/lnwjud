use super::*;

fn csv_cell(value: &Value) -> String {
    let raw = match value {
        Value::Null => return String::new(),
        Value::String(text) => {
            // Preserve text as text if the CSV is later opened by Excel.
            if text.trim_start().starts_with(['=', '+', '-', '@'])
                || text.starts_with(['\r', '\n', '\t'])
            {
                format!("'{text}")
            } else {
                text.clone()
            }
        }
        other => return other.to_string(),
    };
    format!("\"{}\"", raw.replace('"', "\"\""))
}

fn escape_markdown(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if matches!(
            c,
            '\\' | '<' | '>' | '[' | ']' | '#' | '*' | '_' | '!' | '~' | '|' | '+' | '-'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

pub(super) fn run(read: &Read<'_>, req: ConvertRequest, preflight: bool) -> Result<Value> {
    read.host.check_workspace(req.workspace_id.as_deref())?;
    let extension = Path::new(&req.source_path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let (child, action) = match (extension.as_str(), req.format) {
        ("xlsx", Format::Csv) => ("office_excel", "read_range"),
        ("docx", Format::Text | Format::Markdown) => ("office_word", "read_text"),
        ("pptx", Format::Text | Format::Markdown) => ("office_ppt", "read"),
        _ => {
            return Err(invalid(
                "Choose CSV for XLSX, or text/markdown for DOCX or PPTX",
            ));
        }
    };
    let mut params = json!({"workspaceId":read.host.files.workspace().id, "file_path":req.source_path,"action":action});
    if req.format == Format::Csv {
        params["sheet"] = json!(req.sheet);
        params["range"] = json!(req.range.as_deref().unwrap_or("A1:C8"));
    } else if req.sheet.is_some() || req.range.is_some() {
        return Err(invalid("sheet and range only apply to XLSX input"));
    }
    let Value::Object(args) = params else {
        return Err(RuntimeError::Unavailable);
    };
    let (scope, _) = read.host.admit(child, &args)?;
    if scope.files.workspace() != read.host.files.workspace() {
        return Err(RuntimeError::Denied(
            "Conversion cannot switch projects".into(),
        ));
    }
    let data = bounded(openxml::leaf(read, child, args, preflight)?)?;
    if preflight {
        return Ok(data);
    }
    let mut output =
        json!({"sourceFormat":extension,"written":false,"truncated":data["truncated"]==true});
    let mut lines = Vec::new();
    if req.format == Format::Csv {
        let rows = data["values"].as_array().ok_or(RuntimeError::Unavailable)?;
        for row in rows {
            let values = row.as_array().ok_or(RuntimeError::Unavailable)?;
            lines.push(values.iter().map(csv_cell).collect::<Vec<_>>().join(","));
        }
        output["sheet"] = data["sheet"].clone();
        output["range"] = data["range"].clone();
        output["mimeType"] = json!("text/csv");
        output["content"] = json!(lines.join("\r\n"));
    } else {
        let markdown = req.format == Format::Markdown;
        let ppt = extension == "pptx";
        let rows = data[if ppt { "slides" } else { "paragraphs" }]
            .as_array()
            .ok_or(RuntimeError::Unavailable)?;
        for row in rows {
            let text = row["text"].as_str().ok_or(RuntimeError::Unavailable)?;
            let mut line = if markdown {
                escape_markdown(text)
            } else {
                text.to_owned()
            };
            if ppt {
                line = format!(
                    "{}Slide {}\n{}",
                    if markdown { "## " } else { "" },
                    row["slide"],
                    line
                );
            } else if markdown {
                let style = row["style"]
                    .as_str()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if let Some(heading) = style.strip_prefix("heading") {
                    let depth = heading.trim().parse::<usize>().unwrap_or(1).clamp(1, 6);
                    line = format!("{} {line}", "#".repeat(depth));
                }
            }
            lines.push(line);
        }
        output["mimeType"] = json!(if markdown {
            "text/markdown"
        } else {
            "text/plain"
        });
        output["content"] = json!(lines.join(if markdown || ppt { "\n\n" } else { "\n" }));
    }
    guard_text(
        output["content"]
            .as_str()
            .ok_or(RuntimeError::Unavailable)?,
    )?;
    Ok(output)
}
