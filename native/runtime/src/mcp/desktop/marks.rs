//! Keep only target selectors and geometry. Screenshots never enter the cache.
use super::*;
use std::collections::{BTreeMap, VecDeque};
use uuid::Uuid;

struct Observation {
    id: String,
    owner: String,
    hash: String,
    expires: Instant,
    selectors: Vec<Value>,
    scope: Value,
}

static OBSERVATIONS: Mutex<VecDeque<Observation>> = Mutex::new(VecDeque::new());

fn elements<'a>(node: &'a Value, result: &mut Vec<&'a Value>) {
    if !node.is_object() || result.len() >= 2000 {
        return;
    }
    result.push(node);
    if let Some(children) = node["children"].as_array() {
        for child in children {
            elements(child, result);
        }
    }
}

fn targets(tree: &Value) -> Vec<Value> {
    let mut all = vec![];
    if let Some(rows) = tree["elements"].as_array() {
        for row in rows {
            elements(row.get("element").unwrap_or(row), &mut all);
        }
    } else {
        elements(&tree["element"], &mut all);
    }
    let mut counts = BTreeMap::new();
    let mut items = vec![];
    for item in all {
        if !semantic(item) {
            continue;
        }
        let mut selector = Object::new();
        for key in ["name", "automation_id", "role", "control_type"] {
            if let Some(text) = item[key]
                .as_str()
                .filter(|t| !t.is_empty() && t.len() <= 512)
            {
                selector.insert(key.into(), json!(text));
            }
        }
        if !selector.contains_key("name") && !selector.contains_key("automation_id") {
            continue;
        }
        let key = json!(selector).to_string();
        *counts.entry(key.clone()).or_insert(0usize) += 1;
        if item["enabled"] == false
            || item["offscreen"] == true
            || !point(&item["bounds"])
            || !dimensions(&item["bounds"])
        {
            continue;
        }
        selector.insert("bounds".into(), item["bounds"].clone());
        items.push((key, Value::Object(selector)));
    }
    items
        .into_iter()
        .filter(|(key, _)| counts[key] == 1)
        .map(|(_, target)| target)
        .collect()
}

pub(super) fn local_bounds(bounds: &Value, image: &Value) -> Option<Value> {
    let axis = |key: &str, size: &str| -> Option<(f64, f64)> {
        let scale = image[format!("scale_{key}")].as_f64().unwrap_or(1.);
        let origin = image[format!("origin_{key}")].as_f64().unwrap_or(0.);
        let limit = image[size].as_f64()?;
        if scale <= 0. || limit <= 0. {
            return None;
        }
        let start = (bounds[key].as_f64()? / scale - origin)
            .round()
            .clamp(0., limit);
        let end = ((bounds[key].as_f64()? + bounds[size].as_f64()?) / scale - origin)
            .round()
            .clamp(0., limit);
        (end > start).then_some((start, end - start))
    };
    let (x, width) = axis("x", "width")?;
    let (y, height) = axis("y", "height")?;
    Some(json!({"x":x,"y":y,"width":width,"height":height}))
}

fn scope_for_window(window: &Value) -> Result<Value> {
    let id = window["window_id"]
        .as_str()
        .and_then(|n| n.parse::<u64>().ok())
        .filter(|id| *id > 0)
        .ok_or_else(|| {
            RuntimeError::Conflict("Select an active window before making marks".into())
        })?;
    let mut scope = json!({"window_id":id});
    if let Some(pid) = window["window"]["process_id"]
        .as_u64()
        .or_else(|| window["window"]["pid"].as_u64())
        .filter(|pid| *pid > 0)
    {
        scope["pid"] = json!(pid);
    }
    Ok(scope)
}

fn matches_window(scope: &Value, req: &Value) -> bool {
    // get_active returns a decimal string. Native selectors can also be integers.
    let matches_id = |key: &str, value: &Value| {
        scope[key].as_u64().is_some_and(|id| {
            value.as_u64() == Some(id) || value.as_str().is_some_and(|s| s == id.to_string())
        })
    };
    req.get("window_index").is_none()
        && req
            .get("expected_window_id")
            .is_none_or(|v| matches_id("window_id", v))
        && req["app"].as_object().is_none_or(|app| {
            app.iter().all(|(key, value)| match key.as_str() {
                "window_id" | "pid" => matches_id(key, value),
                "hwnd" if cfg!(windows) => matches_id("window_id", value),
                "process_id" if cfg!(windows) => matches_id("pid", value),
                _ => false,
            })
        })
}

fn active(ctx: &Interaction<'_>) -> Result<Value> {
    scope_for_window(&ctx.perform("window", &json!({"operation":"get_active"}))?)
}

fn observe(ctx: &Interaction<'_>, scope: &Value) -> Result<Vec<Value>> {
    let result = ctx.perform(
        "accessibility",
        &json!({"action":"inspect_elements","parameters":scope}),
    )?;
    Ok(targets(&result))
}

pub(super) fn snapshot(ctx: &Interaction<'_>, req: &Value) -> Result<Value> {
    ctx.check("vision_annotated_capture", req)?;
    let mut scope = active(ctx)?;
    // Marked actions are pinned to a stable ID, never an unchecked index or a
    // selector that may point to another window by the time of the click.
    if !matches_window(&scope, req) {
        return Err(invalid(
            "Activate the target window first and use its current ID for a marked snapshot",
        ));
    }
    let mut capture =
        json!({"action":format!("capture_{}",req["capture"].as_str().unwrap_or("display"))});
    if capture["action"] == "capture_window" {
        capture["app"] = scope.clone();
    }
    for key in ["region", "display_id"] {
        if let Some(v) = req.get(key) {
            capture[key] = v.clone();
        }
    }
    let mut image = ctx.perform("vision", &capture)?;
    if !image["data_base64"].is_string() {
        return Err(RuntimeError::Unavailable);
    }
    let window = scope.clone();
    scope["max_depth"] = json!(req["max_depth"].as_u64().unwrap_or(6));
    scope["max_items"] = json!(req["max_items"].as_u64().unwrap_or(500));
    let mut selectors = vec![];
    let mut marks = vec![];
    for target in observe(ctx, &scope)? {
        if let Some(bounds) = local_bounds(&target["bounds"], &image) {
            marks.push(
                json!({"mark_id":(selectors.len()+1).to_string(),"bounds":bounds,
                "label":target.get("name").unwrap_or(&target["automation_id"])}),
            );
            selectors.push(target);
            if selectors.len() >= req["max_marks"].as_u64().unwrap_or(100) as usize {
                break;
            }
        }
    }
    if window != active(ctx)? {
        return Err(stale());
    }
    let id = Uuid::new_v4().to_string();
    let hash = digest(&(&window, &selectors, &image["data_base64"]))?;
    let ttl = req["ttl_seconds"].as_u64().unwrap_or(60);
    if !marks.is_empty() {
        let annotated = ctx.perform(
            "vision",
            &json!({"action":"annotate","image_base64":image["data_base64"],"marks":marks}),
        )?;
        if !annotated["data_base64"].is_string() {
            return Err(RuntimeError::Unavailable);
        }
        for key in ["origin_x", "origin_y", "scale_x", "scale_y"] {
            if let Some(v) = image.get(key) {
                capture[key] = v.clone();
            }
        }
        image = annotated;
        for key in ["origin_x", "origin_y", "scale_x", "scale_y"] {
            if let Some(v) = capture.get(key) {
                image[key] = v.clone();
            }
        }
        let mut observations = OBSERVATIONS.lock().map_err(|_| RuntimeError::Unavailable)?;
        observations.retain(|row| row.expires > Instant::now());
        while observations.len() >= 32 {
            observations.pop_front();
        }
        observations.push_back(Observation {
            id: id.clone(),
            owner: ctx.owner()?,
            hash: hash.clone(),
            expires: Instant::now() + Duration::from_secs(ttl),
            selectors,
            scope,
        });
    }
    for mark in &mut marks {
        mark["markId"] = mark["mark_id"].take();
        mark.as_object_mut().unwrap().remove("mark_id");
    }
    image["marks"] = Value::Array(marks);
    image["observationId"] = json!(id);
    image["observationHash"] = json!(hash);
    image["ttlSeconds"] = json!(ttl);
    Ok(image)
}

fn stale() -> RuntimeError {
    RuntimeError::Conflict(
        "Observation expired, changed or belongs to another session. Take a fresh snapshot.".into(),
    )
}

pub(super) fn act(ctx: &Interaction<'_>, req: &Value) -> Result<Value> {
    let identity = ctx.owner()?;
    let index = req["markId"]
        .as_str()
        .and_then(|v| v.parse::<usize>().ok())
        .and_then(|n| n.checked_sub(1))
        .ok_or_else(stale)?;
    let (scope, mut selected) = {
        let mut observations = OBSERVATIONS.lock().map_err(|_| RuntimeError::Unavailable)?;
        let pos = observations
            .iter()
            .position(|item| {
                req["observationId"] == item.id
                    && item.owner == identity
                    && Instant::now() < item.expires
                    && req["observationHash"]
                        .as_str()
                        .is_none_or(|h| h == item.hash)
            })
            .ok_or_else(stale)?;
        let row = &observations[pos];
        let result = (
            row.scope.clone(),
            row.selectors.get(index).cloned().ok_or_else(stale)?,
        );
        if req["action"] != "read_value" {
            observations.remove(pos);
        }
        result
    };
    let mut pinned = scope.clone();
    for key in ["max_depth", "max_items"] {
        pinned.as_object_mut().unwrap().remove(key);
    }
    if active(ctx)? != pinned
        || !observe(ctx, &scope)?.contains(&selected)
        || active(ctx)? != pinned
    {
        return Err(stale());
    }
    let params = selected.as_object_mut().ok_or_else(stale)?;
    params.remove("bounds");
    params.extend(object(&scope)?.clone());
    if let Some(value) = req.get("value") {
        params.insert("value".into(), value.clone());
    }
    ctx.perform(
        "accessibility",
        &json!({"action":req["action"].as_str().unwrap_or("click"),"parameters":params}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_match_the_public_active_id_and_bind_the_process() {
        let active = json!({"window_id":"18024822","window":{"hwnd":18024822,"process_id":31}});
        let scope = scope_for_window(&active).unwrap();
        assert_eq!(scope, json!({"window_id":18024822,"pid":31}));
        for id in [json!(18024822), active["window_id"].clone()] {
            assert!(matches_window(
                &scope,
                &json!({"capture":"window","app":{"window_id":id}})
            ));
        }
        assert_eq!(
            matches_window(&scope, &json!({"app":{"hwnd":18024822,"process_id":31}})),
            cfg!(windows)
        );
        assert_ne!(
            scope,
            scope_for_window(&json!({"window_id":"18024822","window":{"pid":32}})).unwrap()
        );
    }

    #[test]
    fn marks_refuse_stale_or_ambiguous_window_constraints() {
        let scope = json!({"window_id":42,"pid":31});
        for req in [
            json!({"window_index":0}),
            json!({"expected_window_id":"41","app":{"window_id":"42"}}),
            json!({"app":{"window_id":"042"}}),
            json!({"app":{"window_id":41}}),
            json!({"app":{"window_id":42,"hwnd":41}}),
            json!({"app":{"window_id":42,"pid":32}}),
            json!({"app":{"window_id":42,"title":"other"}}),
        ] {
            assert!(!matches_window(&scope, &req), "{req}");
        }
        assert!(!matches_window(
            &json!({"window_id":42}),
            &json!({"app":{"pid":31}})
        ));
    }

    #[test]
    fn duplicate_and_offscreen_controls_never_get_a_mark() {
        let button = json!({"name":"Submit","bounds":{"x":20,"y":10,"width":40,"height":18}});
        let other = json!({"automation_id":"save","bounds":button["bounds"]});
        let tree = json!({"element":{"children":[button,button,other,{"name":"Hidden","offscreen":true,"bounds":button["bounds"]}]}});
        assert_eq!(targets(&tree), vec![other]);
    }

    #[test]
    fn clips_retina_bounds_to_an_offset_capture() {
        let image = json!({"origin_x":20,"origin_y":-100,"scale_x":0.5,"scale_y":0.5,"width":90,"height":100});
        let bounds = json!({"x":5,"y":-45,"width":30,"height":10});
        assert_eq!(
            local_bounds(&bounds, &image),
            Some(json!({"x":0.0,"y":10.0,"width":50.0,"height":20.0}))
        );
    }
}
