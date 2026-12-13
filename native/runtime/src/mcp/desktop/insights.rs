//! Aggregate desktop reads always use an explicit window. No active-window,
//! browser-tab, whole-screen or unscoped accessibility fallback is allowed.
use super::{
    Interaction, Object, Result, RuntimeError, Value, digest, dimensions, invalid, json, marks,
    point, semantic,
};
use std::collections::BTreeMap;

pub(super) fn children(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "compare_screenshot" => &[],
        "capture_screenshot" => &["window", "vision"],
        "capture_ui_state" | "visual_context" => &["window", "accessibility", "vision"],
        "layout_metadata" | "form_context" | "debug_ui" => &["window", "accessibility"],
        _ => return None,
    })
}

pub(super) fn captures(name: &str) -> bool {
    children(name).is_some_and(|tools| tools.contains(&"vision"))
}

fn window_id(req: &Value) -> Result<u64> {
    let raw = req["window_id"].as_str().unwrap_or_default();
    raw.parse::<u64>()
        .ok()
        .filter(|id| {
            *id > 0 && id.to_string() == raw && (cfg!(windows) || u32::try_from(*id).is_ok())
        })
        .ok_or_else(|| invalid("Supply a positive decimal window_id from window.get_active"))
}

pub(super) fn validate(req: &Value) -> Result<()> {
    window_id(req)?;
    if req["max_items"]
        .as_u64()
        .is_some_and(|v| !(1..=super::MAX_UI_ITEMS).contains(&v))
    {
        return Err(invalid("max_items must be between 1 and 500"));
    }
    if req["previousHash"].as_str().is_some_and(|s| {
        s.len() != 64
            || !s
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) {
        return Err(invalid(
            "previousHash must be a lowercase SHA-256 observation hash",
        ));
    }
    Ok(())
}

fn conflict() -> RuntimeError {
    RuntimeError::Conflict(
        "Selected window changed or is unavailable. Refresh its window_id.".into(),
    )
}

// Bind the window to its process and geometry before and after observing it.
// Keep other windows' titles, executable paths and desktop metadata private.
fn resolve(list: &Value, id: u64) -> Result<(Value, Value)> {
    let mut matches = list["windows"]
        .as_array()
        .ok_or(RuntimeError::Unavailable)?
        .iter()
        .filter(|w| w["hwnd"].as_u64().or_else(|| w["id"].as_u64()) == Some(id));
    let item = matches.next().ok_or_else(conflict)?;
    let bounds = &item["bounds"];
    if matches.next().is_some()
        || item["visible"] == false
        || item["minimized"] == true
        || !point(bounds)
        || !dimensions(bounds)
    {
        return Err(conflict());
    }
    let mut scope = json!({"window_id":id});
    if let Some(pid) = item["process_id"]
        .as_u64()
        .or_else(|| item["pid"].as_u64())
        .filter(|pid| *pid > 0)
    {
        scope["pid"] = json!(pid);
    }
    Ok((scope, bounds.clone()))
}

fn element(node: &Value, depth: u64) -> Value {
    // Retain an allowlist. In particular AXValue and children can contain text
    // typed into a field and must never be copied into the flattened result.
    let mut out = json!({"depth":depth});
    for key in ["name", "automation_id", "role", "control_type", "subrole"] {
        if let Some(text) = node[key].as_str().filter(|s| !s.is_empty()) {
            out[key] = json!(text.chars().take(512).collect::<String>());
        }
    }
    for key in ["enabled", "focused", "offscreen"] {
        if node[key].is_boolean() {
            out[key] = node[key].clone();
        }
    }
    if point(&node["bounds"]) && dimensions(&node["bounds"]) {
        out["bounds"] = node["bounds"].clone();
    }
    out
}

fn flatten(node: &Value, depth: u64, limit: usize, rows: &mut Vec<Value>) -> Result<()> {
    if !node.is_object() || depth > 12 {
        return Err(RuntimeError::Unavailable);
    }
    if rows.len() < limit {
        rows.push(element(node, depth));
        if let Some(children) = node["children"].as_array() {
            for child in children {
                if rows.len() == limit {
                    break;
                }
                flatten(child, depth + 1, limit, rows)?;
            }
        }
    }
    Ok(())
}

fn elements(tree: &Value, limit: usize) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    if let Some(items) = tree["elements"].as_array() {
        for row in items.iter().take(limit) {
            flatten(
                row.get("element").unwrap_or(row),
                row["depth"].as_u64().unwrap_or(0),
                limit,
                &mut rows,
            )?;
        }
    } else {
        flatten(&tree["element"], 0, limit, &mut rows)?;
    }
    Ok(rows)
}

fn is_control(item: &Value) -> bool {
    let role = item["control_type"]
        .as_str()
        .or_else(|| item["role"].as_str())
        .unwrap_or("");
    let role = role
        .strip_prefix("ControlType.")
        .or_else(|| role.strip_prefix("AX"))
        .unwrap_or(role);
    matches!(
        role,
        "Button"
            | "CheckBox"
            | "ComboBox"
            | "Edit"
            | "RadioButton"
            | "Slider"
            | "Spinner"
            | "TextField"
            | "TextArea"
            | "PopUpButton"
            | "SearchField"
            | "SecureTextField"
            | "DateField"
            | "Incrementor"
            | "MenuButton"
            | "ListBox"
            | "Switch"
            | "ToggleButton"
    )
}

fn diagnostic(rows: &[Value]) -> Value {
    fn selector(row: &Value) -> (Option<&str>, Option<&str>) {
        (row["name"].as_str(), row["automation_id"].as_str())
    }
    let mut selectors = BTreeMap::new();
    for row in rows.iter().filter(|item| semantic(item)) {
        *selectors.entry(selector(row)).or_insert(0usize) += 1;
    }
    let mut issues = BTreeMap::<&str, Vec<usize>>::new();
    for (index, row) in rows.iter().enumerate() {
        if is_control(row) && !semantic(row) {
            issues.entry("unlabeled").or_default().push(index);
        }
        if semantic(row)
            && selectors
                .get(&selector(row))
                .is_some_and(|count| *count > 1)
        {
            issues.entry("ambiguousSelector").or_default().push(index);
        }
        for (key, found) in [
            ("disabled", row["enabled"] == false),
            ("offscreen", row["offscreen"] == true),
            ("missingBounds", row["bounds"].is_null()),
        ] {
            if found {
                issues.entry(key).or_default().push(index);
            }
        }
    }
    let mut result = Object::new();
    for (key, indices) in issues {
        let examples: Vec<_> = indices
            .iter()
            .take(5)
            .map(|&i| json!({"index":i, "element":rows[i]}))
            .collect();
        result.insert(
            key.into(),
            json!({"count":indices.len(),"examples":examples}),
        );
    }
    Value::Object(result)
}

fn layout(rows: Vec<Value>, frame: &Value) -> Vec<Value> {
    rows.into_iter()
        .filter_map(|mut row| {
            let bounds = row.get("bounds")?;
            let mut clipped = false;
            let mut outside = false;
            for (axis, size) in [("x", "width"), ("y", "height")] {
                let start = bounds[axis].as_f64()? - frame[axis].as_f64()?;
                let end = start + bounds[size].as_f64()?;
                let max = frame[size].as_f64()?;
                clipped |= start < 0.0 || end > max;
                outside |= end <= 0.0 || start >= max;
            }
            row["placement"] = json!(if outside {
                "outside"
            } else if clipped {
                "clipped"
            } else {
                "inside"
            });
            Some(row)
        })
        .collect()
}

fn analyze(name: &str, rows: Vec<Value>, output: &mut Value) -> Result<()> {
    output["elementCount"] = json!(rows.len());
    match name {
        "capture_ui_state" => output["elements"] = Value::Array(rows),
        "visual_context" => {
            let targets = rows
                .into_iter()
                .filter_map(|mut row| {
                    if row["offscreen"] == true || !semantic(&row) {
                        return None;
                    }
                    row["imageBounds"] = marks::local_bounds(&row["bounds"], output)?;
                    Some(row)
                })
                .collect();
            output["targets"] = Value::Array(targets);
        }
        "layout_metadata" => output["layout"] = Value::Array(layout(rows, &output["windowBounds"])),
        "form_context" => {
            output["controls"] = Value::Array(rows.into_iter().filter(is_control).collect())
        }
        "debug_ui" => output["diagnostics"] = diagnostic(&rows),
        _ => return Err(invalid("Unknown window analysis")),
    }
    Ok(())
}

pub(super) fn run(ctx: &Interaction<'_>, name: &str, req: &Value) -> Result<Value> {
    if cfg!(target_os = "linux") && name != "capture_screenshot" {
        // AT-SPI currently returns global records and ignores the window selector.
        return Err(RuntimeError::WorkspaceRead {
            code: "UNSUPPORTED_PLATFORM",
            message: "The accessibility provider cannot isolate this window",
        });
    }
    collect(name, req, |tool, step| ctx.perform(tool, step))
}

fn collect(
    name: &str,
    req: &Value,
    mut perform: impl FnMut(&str, &Value) -> Result<Value>,
) -> Result<Value> {
    let id = window_id(req)?;
    let list = json!({"operation":"list"});
    let window = resolve(&perform("window", &list)?, id)?;
    let (scope, frame) = &window;
    let mut output = if captures(name) {
        let image = perform("vision", &json!({"action":"capture_window", "app":scope}))?;
        if image["mime_type"] != "image/png"
            || !dimensions(&image)
            || image["data_base64"]
                .as_str()
                .is_none_or(|s| !s.starts_with("iVBORw0KGgo"))
        {
            return Err(RuntimeError::Unavailable);
        }
        image
    } else {
        json!({})
    };
    output["window_id"] = req["window_id"].clone();
    output["windowBounds"] = frame.clone();
    if name != "capture_screenshot" {
        let limit = req["max_items"].as_u64().unwrap_or(300) as usize;
        let mut params = scope.clone();
        params["max_items"] = json!(limit);
        params["max_depth"] = json!(req["max_depth"].as_u64().unwrap_or(6));
        let tree = perform(
            "accessibility",
            &json!({"action":"inspect_elements","parameters":params}),
        )?;
        let rows = elements(&tree, limit)?;
        output["itemLimitReached"] = json!(rows.len() == limit || tree["truncated"] == true);
        analyze(name, rows, &mut output)?;
    }
    if resolve(&perform("window", &list)?, id)? != window {
        return Err(conflict());
    }
    let hash = digest(&(name, &output))?;
    if req["previousHash"] == hash {
        return Ok(json!({"window_id":req["window_id"], "observationHash":hash, "unchanged":true}));
    }
    output["observationHash"] = json!(hash);
    output["unchanged"] = json!(false);
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::super::{Permission, decode, permission, requires_approval};
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};

    fn windows(pid: u64) -> Value {
        json!({"windows":[
            {"hwnd":10,"title":"unrelated-window","process_id":19},
            {"hwnd":42,"process_id":pid,"bounds":{"x":10,"y":20,"width":440,"height":88}}
        ]})
    }

    fn fixture(child: &str, step: &Value) -> Result<Value> {
        match child {
            "window" => {
                assert_eq!(step, &json!({"operation":"list"}));
                Ok(windows(23))
            }
            "vision" => {
                assert_eq!(
                    step,
                    &json!({"action":"capture_window","app":{"window_id":42,"pid":23}})
                );
                Ok(
                    json!({"mime_type":"image/png","width":440,"height":88,"origin_x":10,"origin_y":20,
                    "data_base64":STANDARD.encode(include_bytes!("../desktop_bridge/ocr-fixture.png"))}),
                )
            }
            "accessibility" => {
                assert_eq!(step["action"], "inspect_elements");
                assert_eq!(step["parameters"]["window_id"], 42);
                assert_eq!(step["parameters"]["pid"], 23);
                Ok(json!({"elements":[
                    {"depth":0,"element":{"control_type":"ControlType.Window"}},
                    {"depth":1,"element":{"control_type":"ControlType.Edit","name":"Account","value":"private-value","bounds":{"x":8,"y":30,"width":20,"height":12}}},
                    {"depth":1,"element":{"control_type":"ControlType.Button","enabled":false,"offscreen":true}}
                ]}))
            }
            _ => panic!("Unexpected provider"),
        }
    }

    #[test]
    fn window_tools_require_exact_ids_and_approval_for_live_pixels() -> Result<()> {
        for name in [
            "capture_screenshot",
            "capture_ui_state",
            "visual_context",
            "layout_metadata",
            "form_context",
            "debug_ui",
        ] {
            let input = json!({"window_id":"42"});
            let args = input.as_object().unwrap();
            decode(name, args.clone())?;
            let pixels = matches!(
                name,
                "capture_screenshot" | "capture_ui_state" | "visual_context"
            );
            assert!(permission(name, args) == Permission::Read);
            assert_eq!(requires_approval(name, args), pixels);
            for invalid in [
                json!({"window_id":"0"}),
                json!({"window_id":"042"}),
                json!({"tab_id":"a"}),
                json!({"window_id":"42","max_items":501}),
            ] {
                assert!(decode(name, invalid.as_object().unwrap().clone()).is_err());
            }
            let mut calls = vec![];
            let result = collect(name, &input, |child, step| {
                calls.push(child.to_owned());
                fixture(child, step)
            })?;
            assert_eq!(calls.iter().any(|s| s == "vision"), pixels);
            assert!(
                calls
                    .iter()
                    .all(|s| children(name).unwrap().contains(&s.as_str()))
            );
            assert_eq!(result.get("data_base64").is_some(), pixels);
            assert!(!result.to_string().contains("unrelated-window"));
            assert!(!result.to_string().contains("private-value"));
            match name {
                "capture_ui_state" => assert_eq!(result["elements"][1]["depth"], 1),
                "visual_context" => assert_eq!(result["targets"][0]["imageBounds"]["width"], 18.0),
                "layout_metadata" => assert_eq!(result["layout"][0]["placement"], "clipped"),
                "form_context" => assert_eq!(result["controls"].as_array().unwrap().len(), 2),
                "debug_ui" => assert_eq!(result["diagnostics"]["unlabeled"]["count"], 1),
                _ => assert!(result.get("elements").is_none()),
            }
            let prior = json!({"window_id":"42","previousHash":result["observationHash"]});
            let unchanged = collect(name, &prior, fixture)?;
            assert_eq!(unchanged["unchanged"], true);
            assert!(unchanged.get("data_base64").is_none());
        }
        Ok(())
    }

    #[test]
    fn never_returns_pixels_for_stale_or_missing_windows() {
        let mut pid = 23;
        let changed = collect(
            "capture_screenshot",
            &json!({"window_id":"42"}),
            |child, step| {
                if child == "window" {
                    let snapshot = windows(pid);
                    pid += 1;
                    return Ok(snapshot);
                }
                fixture(child, step)
            },
        );
        assert!(matches!(changed, Err(RuntimeError::Conflict(_))));
        let absent = collect(
            "capture_screenshot",
            &json!({"window_id":"234"}),
            |child, _| {
                assert_eq!(child, "window");
                Ok(windows(23))
            },
        );
        assert!(matches!(absent, Err(RuntimeError::Conflict(_))));
    }

    #[test]
    fn nested_ax_tree_is_bounded_and_never_copies_values_or_global_records() -> Result<()> {
        let tree = json!({"element":{"role":"AXWindow","children":[
            {"role":"AXTextField","name":"Login","focused":true,"value":"private-value"},
            {"role":"AXTextField","name":"Login","value":"other-value"}
        ]}});
        let rows = elements(&tree, 2)?;
        assert_eq!(rows.len(), 2);
        assert!(is_control(&rows[1]));
        assert!(rows[1].get("value").is_none());
        assert!(rows[0].get("children").is_none());
        assert_eq!(
            diagnostic(&elements(&tree, 10)?)["ambiguousSelector"]["count"],
            2
        );
        assert!(elements(&json!({"windows":[]}), 50).is_err());
        Ok(())
    }
}
