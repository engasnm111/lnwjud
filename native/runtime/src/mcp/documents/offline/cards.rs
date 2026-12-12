use super::*;

fn malformed() -> RuntimeError {
    invalid("Expected a valid UTF-8 vCard or iCalendar file")
}

fn unfold(source: &str) -> Result<Vec<String>> {
    let mut lines: Vec<String> = Vec::new();
    for line in source.lines() {
        if line.contains(['\0', '\r']) {
            return Err(malformed());
        }
        if let Some(rest) = line.strip_prefix([' ', '\t']) {
            lines.last_mut().ok_or_else(malformed)?.push_str(rest);
        } else if !line.is_empty() {
            if lines.len() >= 100_000 {
                return Err(limit());
            }
            lines.push(line.to_owned());
        }
    }
    Ok(lines)
}

fn decode(value: &str) -> Result<String> {
    if value.len() > 8192 {
        return Err(limit());
    }
    let mut text = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            let escaped = chars.next().ok_or_else(malformed)?;
            text.push(if matches!(escaped, 'n' | 'N') {
                '\n'
            } else {
                escaped
            });
        } else {
            text.push(c);
        }
    }
    guard_text(&text)?;
    Ok(text)
}

fn property(row: &mut Value, record: &str, meta: &str, raw: &str) -> Result<()> {
    let mut fields = meta.split(';');
    let field = fields
        .next()
        .unwrap_or("")
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    let key = match (record, field.as_str()) {
        ("VCARD", "FN") => "name",
        ("VCARD", "N") => "structuredName",
        ("VCARD", "ORG") => "organization",
        ("VCARD", "EMAIL") => "emails",
        ("VCARD", "TEL") => "phones",
        ("VCARD", "TITLE") => "title",
        ("VEVENT" | "VTODO", "SUMMARY") => "summary",
        ("VEVENT" | "VTODO", "DTSTART") => "start",
        ("VEVENT" | "VTODO", "STATUS") => "status",
        ("VEVENT" | "VTODO", "RRULE") => "recurrenceRule",
        ("VEVENT", "DTEND") => "end",
        ("VEVENT", "LOCATION") => "location",
        ("VTODO", "DUE") => "due",
        ("VTODO", "PRIORITY") => "priority",
        ("VTODO", "PERCENT-COMPLETE") => "percentComplete",
        ("VTODO", "COMPLETED") => "completed",
        _ => return Ok(()),
    };
    for field in fields {
        let Some((parameter, value)) = field.split_once('=') else {
            continue;
        };
        if parameter.eq_ignore_ascii_case("ENCODING") && !value.eq_ignore_ascii_case("8bit") {
            return Err(invalid(
                "Only plain UTF-8 contact and calendar fields are supported",
            ));
        }
        if parameter.eq_ignore_ascii_case("TZID") && matches!(key, "start" | "end" | "due") {
            row[format!("{key}TimeZone")] = json!(decode(value.trim_matches('"'))?);
        }
    }
    let value = decode(raw)?;
    if matches!(key, "emails" | "phones") {
        if row[key].is_null() {
            row[key] = json!([]);
        }
        let entries = row[key].as_array_mut().ok_or_else(malformed)?;
        if entries.len() >= 32 {
            return Err(limit());
        }
        entries.push(json!(value));
    } else if row[key].is_null() {
        row[key] = json!(value);
    }
    Ok(())
}

pub(super) fn read_records(
    read: &Read<'_>,
    name: &str,
    text: &str,
    select: Selection,
) -> Result<Value> {
    let (record, key) = match name {
        "office_contacts" => ("VCARD", "contacts"),
        "office_calendar" => ("VEVENT", "events"),
        "office_tasks" => ("VTODO", "tasks"),
        _ => return Err(malformed()),
    };
    let envelope = if record == "VCARD" {
        "VCARD"
    } else {
        "VCALENDAR"
    };
    let mut components = Vec::<String>::new();
    let mut rows = Vec::new();
    let mut row = json!({});
    let mut count = 0usize;
    let mut found = false;
    for line in unfold(text)? {
        read.check()?;
        let (meta, raw) = line.split_once(':').ok_or_else(malformed)?;
        if meta.len() > 4096 {
            return Err(limit());
        }
        if meta.eq_ignore_ascii_case("BEGIN") {
            if components.len() >= 8 || raw.len() > 64 {
                return Err(limit());
            }
            let next = raw.to_ascii_uppercase();
            if components.is_empty() {
                if next != envelope {
                    return Err(malformed());
                }
                found = true;
            }
            if next == record {
                if components.len() != usize::from(record != "VCARD") {
                    return Err(malformed());
                }
                row = json!({});
            }
            components.push(next);
        } else if meta.eq_ignore_ascii_case("END") {
            let ended = components.pop().ok_or_else(malformed)?;
            if !ended.eq_ignore_ascii_case(raw) {
                return Err(malformed());
            }
            if ended == record {
                if select.includes(count) {
                    rows.push(row.take());
                }
                count += 1;
            }
        } else if let Some(active) = components.last() {
            if active == record && select.includes(count) {
                property(&mut row, record, meta, raw)?;
            }
        } else {
            return Err(malformed());
        }
    }
    if !found || !components.is_empty() {
        return Err(malformed());
    }
    Ok(select.output(key, count, rows))
}
