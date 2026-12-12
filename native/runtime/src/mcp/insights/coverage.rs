use serde_json::{Map, Value, json};

use super::Reader;
use crate::{Result, RuntimeError};

const REPORTS: &[&str] = &[
    "coverage/coverage-summary.json",
    "coverage-summary.json",
    "coverage/lcov.info",
    "lcov.info",
    "coverage/cobertura-coverage.xml",
    "coverage.xml",
];

fn invalid() -> RuntimeError {
    RuntimeError::Input(
        "Expected measured totals from an Istanbul summary, LCOV or Cobertura file".into(),
    )
}

fn metric(total: u64, covered: u64) -> Result<Value> {
    let missed = total.checked_sub(covered).ok_or_else(invalid)?;
    let pct = (total > 0).then(|| (10000.0 * covered as f64 / total as f64).round() / 100.0);
    Ok(json!({"total":total, "covered":covered, "missed":missed, "pct":pct}))
}

fn parse(text: &str) -> Result<Value> {
    let mut measures = Map::new();
    let text = text.trim_start_matches('\u{feff}').trim();
    let format = if text.starts_with('{') {
        let report: Value = serde_json::from_str(text).map_err(|_| invalid())?;
        for key in ["lines", "functions", "branches", "statements"] {
            if let Some(data) = report["total"].get(key) {
                measures.insert(
                    key.to_owned(),
                    metric(
                        data["total"].as_u64().ok_or_else(invalid)?,
                        data["covered"].as_u64().ok_or_else(invalid)?,
                    )?,
                );
            }
        }
        "istanbul"
    } else if text.starts_with('<') {
        let doc = roxmltree::Document::parse(text).map_err(|_| invalid())?;
        let root = doc.root_element();
        if !root.has_tag_name("coverage") {
            return Err(invalid());
        }
        for (key, valid, covered) in [
            ("lines", "lines-valid", "lines-covered"),
            ("branches", "branches-valid", "branches-covered"),
        ] {
            if let Some(total) = root.attribute(valid) {
                let hits = root.attribute(covered).ok_or_else(invalid)?;
                measures.insert(
                    key.to_owned(),
                    metric(
                        total.parse().map_err(|_| invalid())?,
                        hits.parse().map_err(|_| invalid())?,
                    )?,
                );
            }
        }
        "cobertura"
    } else {
        let mut totals = [0u64; 6];
        let mut seen = [false; 6];
        for line in text.lines() {
            let Some((key, count)) = line.split_once(':') else {
                continue;
            };
            if let Some(i) = ["LF", "LH", "FNF", "FNH", "BRF", "BRH"]
                .iter()
                .position(|&k| k == key)
            {
                let number = count.trim().parse::<u64>().map_err(|_| invalid())?;
                totals[i] = totals[i].checked_add(number).ok_or_else(invalid)?;
                seen[i] = true;
            }
        }
        for (key, i) in [("lines", 0), ("functions", 2), ("branches", 4)] {
            if seen[i] != seen[i + 1] {
                return Err(invalid());
            }
            if seen[i] {
                measures.insert(key.to_owned(), metric(totals[i], totals[i + 1])?);
            }
        }
        "lcov"
    };
    if measures.is_empty() {
        return Err(invalid());
    }
    Ok(json!({"format":format,"metrics":measures,"measured":true,"freshness":"unverified"}))
}

pub(super) fn report(reader: &Reader<'_>, path: Option<&str>) -> Result<Value> {
    let paths = match path {
        Some(ref file) => std::slice::from_ref(file),
        None => REPORTS,
    };
    for &file in paths {
        match reader.read("read_file", json!({"path":file})) {
            Ok(data) => {
                if data["encoding"] != "utf8" {
                    return Err(invalid());
                }
                let mut report = parse(data["content"].as_str().ok_or_else(invalid)?)?;
                report["path"] = json!(file);
                return Ok(report);
            }
            Err(RuntimeError::WorkspaceRead {
                code: "FILE_NOT_FOUND",
                ..
            }) if path.is_none() => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(json!({"status":"no_report","measured":false,"checked":paths}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sources_agree_and_inconsistent_coverage_is_rejected() -> Result<()> {
        for source in [
            r#"{"total":{"lines":{"total":4,"covered":3}}}"#,
            "SF:a\nLF:2\nLH:1\nend_of_record\nSF:b\nLF:2\nLH:2\nend_of_record",
            r#"<coverage lines-valid="4" lines-covered="3"/>"#,
        ] {
            assert_eq!(
                parse(source)?["metrics"]["lines"],
                json!({"total":4,"covered":3,"missed":1,"pct":75.0})
            );
        }
        assert_eq!(parse("LF:0\nLH:0")?["metrics"]["lines"]["pct"], Value::Null);
        for bad in [
            "{}",
            "LF:3",
            "LF:1\nLH:2",
            "LF:18446744073709551615\nLF:1\nLH:0",
        ] {
            assert!(parse(bad).is_err());
        }
        Ok(())
    }
}
