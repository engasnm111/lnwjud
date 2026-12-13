//! Desktop requests enter the same typed registry, profile and approval path as
//! other native tools. An aggregate operation cannot enable a disabled child.
use super::{
    McpHost, ToolContract, availability, decode_tool, desktop_bridge,
    policy::{Permission, Policy},
    schema_tool,
};
use crate::{Result, RuntimeError, file_edit};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

mod insights;
mod local;
mod marks;
mod raster;

type Object = Map<String, Value>;
static INTERACTION: Mutex<()> = Mutex::new(());
const MAX_DEPTH: u64 = 12;
const MAX_ITEMS: u64 = 2000;
const MAX_UI_ITEMS: u64 = 500;

macro_rules! actions {
    ($name:ident, $($action:ident),+ $(,)?) => {
        #[derive(Deserialize, JsonSchema)]
        #[serde(rename_all="snake_case")]
        #[allow(dead_code)]
        enum $name { $($action),+ }
    }
}
actions!(
    Ax,
    Status,
    ListWindows,
    ActivateApp,
    Observe,
    ObserveSummary,
    ObserveChanges,
    InspectElements,
    FindElement,
    Click,
    Focus,
    ReadValue,
    SetValue,
    SelectItem,
    MenuSelect,
    CloseWindow,
    MinimizeWindow,
    MaximizeWindow,
    RestoreWindow,
    SetWindowFrame
);
actions!(
    Input,
    Status,
    TypeText,
    PasteText,
    PressKey,
    Hotkey,
    KeyDown,
    KeyUp,
    MouseMove,
    Click,
    DoubleClick,
    RightClick,
    Drag,
    Scroll,
    ButtonDown,
    ButtonUp,
    ReleaseAll,
    Sequence
);
actions!(
    Vision,
    Status,
    CaptureDisplay,
    CaptureRegion,
    CaptureWindow,
    Annotate,
    Ocr
);
actions!(
    Window,
    List,
    GetActive,
    GetBounds,
    GetDisplay,
    Activate,
    Close,
    Minimize,
    Maximize,
    Restore,
    Move,
    Resize,
    SetWindowFrame
);
actions!(
    Computer,
    Snapshot,
    Inspect,
    Click,
    DoubleClick,
    RightClick,
    MouseMove,
    TypeText,
    PressKey,
    Hotkey,
    Scroll,
    Drag,
    ActivateWindow
);
actions!(
    Target, Click, Focus, ReadValue, SetValue, SelectItem, MenuSelect
);
actions!(Capture, Display, Region, Window);
actions!(Notification, Show);
actions!(Clipboard, GetText, SetText);
actions!(Dialog, Open, Save);
actions!(Audio, Inspect, Play);

// The typed decoder validates the original JSON object. Pass that same object
// on so provider-specific fields retain their spelling and omitted defaults.
macro_rules! request {
    ($name:ident, $($(#[$attr:meta])* $field:ident : $ty:ty),+ $(,)?) => {
        #[derive(Deserialize, JsonSchema)]
        #[serde(deny_unknown_fields)]
        #[allow(non_snake_case, dead_code)]
        struct $name {
            workspaceId: Option<String>,
            approvalId: Option<String>,
            timeout_seconds: Option<f64>,
            $($(#[$attr])* $field: $ty),+
        }
    }
}
request!(AccessibilityRequest, action: Ax,
    #[schemars(extend("properties" = {
        "max_depth": {"type": ["integer","null"], "minimum": 0, "maximum": MAX_DEPTH},
        "max_items": {"type": ["integer","null"], "minimum": 1, "maximum": MAX_ITEMS}
    }))]
    parameters: Option<Object>, display_id: Option<String>,
    postcondition: Option<Object>, previousHash: Option<String>);
request!(InputRequest, operation: Input, parameters: Option<Object>, session_id: Option<String>,
    display_id: Option<String>, expected_window_id: Option<String>, postcondition: Option<Object>);
request!(WindowRequest, operation: Window, parameters: Option<Object>, verify: Option<bool>);
request!(VisionRequest, action: Vision, session_id: Option<String>, region: Option<Object>,
    app: Option<Object>, window_index: Option<u32>, display_id: Option<String>,
    image_base64: Option<String>, marks: Option<Vec<Object>>, text: Option<String>, exact: Option<bool>,
    min_confidence: Option<f64>, language: Option<String>, previousHash: Option<String>);
request!(CaptureRequest, capture: Option<Capture>, region: Option<Object>, app: Option<Object>,
    window_index: Option<u32>, display_id: Option<String>,
    #[schemars(range(max = MAX_DEPTH))] max_depth: Option<u8>,
    #[schemars(range(min = 1, max = MAX_ITEMS))] max_items: Option<usize>,
    max_marks: Option<usize>, ttl_seconds: Option<u64>);
request!(TargetRequest, observationId: String, markId: String, observationHash: Option<String>,
    action: Option<Target>, value: Option<String>);
request!(ComputerRequest, action: Computer, app: Option<Object>, window_index: Option<u32>,
    capture: Option<Capture>, region: Option<Object>, display_id: Option<String>, target: Option<Object>,
    text: Option<String>, key: Option<Value>, modifiers: Option<Vec<String>>, delta_y: Option<i32>,
    from: Option<Object>, to: Option<Object>,
    #[schemars(range(max = MAX_DEPTH))] max_depth: Option<u8>,
    #[schemars(range(min = 1, max = MAX_ITEMS))] max_items: Option<usize>,
    max_marks: Option<usize>, ttl_seconds: Option<u64>, expected_window_id: Option<String>);

request!(ScreenshotRequest, window_id: String, previousHash: Option<String>, referenceOnly: Option<bool>);
request!(RecordingRequest, window_id: String, output_path: String, frames: u8, interval_ms: u16);
request!(UiRequest, window_id: String, previousHash: Option<String>,
    #[schemars(range(max = MAX_DEPTH))] max_depth: Option<u8>,
    #[schemars(range(min = 1, max = MAX_UI_ITEMS))] max_items: Option<u16>);
request!(CompareRequest, baseline_base64: Option<String>, actual_base64: Option<String>,
    left_base64: Option<String>, right_base64: Option<String>, tolerance: Option<u8>,
    baselineId: Option<String>, actualId: Option<String>);
request!(NotificationRequest, action: Option<Notification>, title: String, message: String, dry_run: Option<bool>);
request!(ClipboardRequest, action: Clipboard, text: Option<String>, dry_run: Option<bool>);
request!(DialogRequest, action: Dialog, initial_directory: Option<String>, file_name: Option<String>,
    multi_select: Option<bool>, dry_run: Option<bool>);
request!(AudioRequest, action: Audio, file_path: String, dry_run: Option<bool>);

pub(super) fn tools() -> [ToolContract; 19] {
    [
        schema_tool::<AccessibilityRequest>(
            "accessibility",
            "Inspect UI elements, compare observations with previousHash or act on a semantic target. Use parameters for name, automation_id and the window selector.",
        ),
        schema_tool::<InputRequest>(
            "input_event",
            "Send keyboard, mouse or a bounded sequence of input events. Supply expected_window_id from window.get_active to guard focus.",
        ),
        schema_tool::<VisionRequest>(
            "vision",
            "Capture a display, region or window, annotate or use the platform OCR provider. Compare with previousHash to omit unchanged images.",
        ),
        schema_tool::<WindowRequest>(
            "window",
            "List or manage desktop windows. Use a stable window identifier in parameters and verify=true to check frame changes.",
        ),
        schema_tool::<ComputerRequest>(
            "computer_use",
            "Inspect, snapshot, and operate the desktop by element, numbered mark or screen coordinates. Explicit targets never fall back to an unrelated window.",
        ),
        schema_tool::<CaptureRequest>(
            "vision_annotated_capture",
            "Capture the visible UI and label semantic targets with short-lived, session-bound numbered marks. Use capture=window and app.window_id from window.get_active to pin the active window.",
        ),
        schema_tool::<TargetRequest>(
            "ui_target_action",
            "Resolve a numbered mark in its original window and validate it again before acting.",
        ),
        schema_tool::<ScreenshotRequest>(
            "capture_screenshot",
            "Capture one visible window by decimal window_id from window.get_active. Requires screenshot approval. Set referenceOnly=true for a one-use screenshotId instead of PNG data. Compare within 120 seconds in this session and workspace. Only the last four references are kept in memory. Pass previousHash to suppress unchanged results.",
        ),
        schema_tool::<RecordingRequest>(
            "screen_record",
            "Record a short, silent animated PNG of one approved window. Requires a decimal window_id, a new project-relative .png output_path, frames (2–8) and interval_ms (250–2000). Stops on window changes.",
        ),
        schema_tool::<CompareRequest>(
            "compare_screenshot",
            "Compare two PNGs locally. Use baselineId and actualId from separate capture_screenshot calls with referenceOnly=true. Use the same session and workspaceId before the earlier expiresAt. Consumes both references. Small images can use baseline_base64/actual_base64 or left_base64/right_base64. Returns hashes, pixel difference count and bounds. Optional tolerance is 0–255 per RGBA channel.",
        ),
        schema_tool::<UiRequest>(
            "capture_ui_state",
            "Capture a window PNG and bounded accessibility hierarchy without field values. Supply window_id from window.get_active. Requires screenshot approval. Pass previousHash to suppress unchanged state.",
        ),
        schema_tool::<UiRequest>(
            "visual_context",
            "Map accessible controls to image coordinates in an approved PNG of window_id from window.get_active. Includes visible labels and pixel rectangles.",
        ),
        schema_tool::<UiRequest>(
            "layout_metadata",
            "Read screen-space geometry and clipping for elements in window_id from window.get_active. No screenshot is taken.",
        ),
        schema_tool::<UiRequest>(
            "form_context",
            "List form controls, names, enabled and focus state for window_id from window.get_active. Omits field values and screenshots.",
        ),
        schema_tool::<UiRequest>(
            "debug_ui",
            "Diagnose unlabeled, off-screen, disabled and potentially ambiguous controls in window_id from window.get_active. Returns bounded examples without a screenshot.",
        ),
        schema_tool::<NotificationRequest>(
            "notification",
            "Submit an approved Windows notification. Up to 120 characters for title and 2000 for message. dry_run validates without displaying anything.",
        ),
        schema_tool::<ClipboardRequest>(
            "clipboard",
            "Get or set up to 64 KiB of plain Windows clipboard text with explicit approval. Suspected credentials are denied. dry_run never accesses the clipboard.",
        ),
        schema_tool::<DialogRequest>(
            "file_dialog",
            "Ask the user to select up to 32 workspace files or a prospective save path. Returns workspace-relative paths and never writes a file. dry_run validates without opening a dialog.",
        ),
        schema_tool::<AudioRequest>(
            "audio",
            "Inspect a workspace PCM WAV file or play its verified bytes with approval. Supports 8 or 16 bit mono/stereo, up to 8 MiB and 120 seconds. dry_run never plays audio.",
        ),
    ]
}

pub(super) fn handles(name: &str) -> bool {
    matches!(
        name,
        "accessibility"
            | "input_event"
            | "window"
            | "vision"
            | "computer_use"
            | "vision_annotated_capture"
            | "ui_target_action"
            | "screen_record"
    ) || insights::children(name).is_some()
        || local::handles(name)
}

pub(super) fn permission(name: &str, args: &Object) -> Permission {
    use Permission::*;
    if local::handles(name) {
        return local::permission(name, args);
    }
    if insights::children(name).is_some() {
        return Read;
    }
    let action = args
        .get("action")
        .or_else(|| args.get("operation"))
        .and_then(Value::as_str)
        .unwrap_or("");
    match (name, action) {
        ("vision" | "vision_annotated_capture", _)
        | (
            "accessibility",
            "status" | "list_windows" | "observe" | "observe_summary" | "observe_changes"
            | "inspect_elements" | "find_element" | "read_value",
        )
        | ("window", "list" | "get_active" | "get_bounds" | "get_display")
        | ("input_event", "status")
        | ("computer_use", "snapshot" | "inspect")
        | ("ui_target_action", "read_value") => Read,
        ("window", "close") | ("accessibility", "close_window") => Dangerous,
        _ => Execute,
    }
}

pub(super) fn requires_approval(name: &str, args: &Object) -> bool {
    // These aggregate tools include live pixels even when no action was supplied.
    insights::captures(name)
        || local::requires_approval(name, args)
        || (handles(name) && permission(name, args) != Permission::Read)
}

fn invalid(message: &str) -> RuntimeError {
    RuntimeError::Input(message.to_owned())
}
fn object(value: &Value) -> Result<&Object> {
    value
        .as_object()
        .ok_or_else(|| invalid("Expected an object"))
}
fn action(req: &Value) -> &str {
    req.get("action")
        .or_else(|| req.get("operation"))
        .and_then(Value::as_str)
        .unwrap_or("")
}
fn semantic(p: &Value) -> bool {
    ["name", "automation_id"]
        .iter()
        .any(|k| p[k].as_str().is_some_and(|s| !s.trim().is_empty()))
}
fn window_selector(p: &Value) -> bool {
    [
        "hwnd",
        "title",
        "process_name",
        "window_index",
        "window_id",
        "pid",
        "bundle_id",
        "app_name",
    ]
    .iter()
    .any(|key| {
        p[key].as_str().is_some_and(|s| !s.trim().is_empty())
            || p[key]
                .as_u64()
                .is_some_and(|id| *key == "window_index" || id > 0)
    })
}
fn point(p: &Value) -> bool {
    ["x", "y"]
        .iter()
        .all(|k| p[k].as_f64().is_some_and(|n| n.abs() <= i32::MAX as f64))
}
fn dimensions(p: &Value) -> bool {
    ["width", "height"]
        .iter()
        .all(|k| p[k].as_f64().is_some_and(|n| n > 0.0 && n <= 32768.0))
}
fn check_input(op: &str, p: &Value) -> Result<()> {
    let valid = match op {
        "mouse_move" | "click" | "double_click" | "right_click" => point(p),
        "drag" => point(&p["from"]) && point(&p["to"]),
        "type_text" | "paste_text" => p["text"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= 1_000_000),
        "scroll" => p["delta_y"]
            .as_i64()
            .is_some_and(|n| (-120000..=120000).contains(&n)),
        "hotkey" | "press_key" | "key_down" | "key_up" => {
            (p["key"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.len() <= 64)
                || p["key"].as_u64().is_some_and(|n| n <= 65535))
                && (op != "hotkey"
                    || p["modifiers"].as_array().is_some_and(|m| {
                        (1..=8).contains(&m.len()) && m.iter().all(Value::is_string)
                    }))
        }
        "status" | "release_all" | "button_down" | "button_up" => true,
        _ => false,
    };
    if !valid {
        return Err(invalid("Invalid input event operation or parameters"));
    }
    Ok(())
}

pub(super) fn validate(name: &str, req: &Value) -> Result<()> {
    let op = action(req);
    let p = &req["parameters"];
    if req["timeout_seconds"]
        .as_f64()
        .is_some_and(|v| !(0.1..=14400.).contains(&v))
        || req["max_marks"]
            .as_u64()
            .is_some_and(|v| !(1..=500).contains(&v))
        || req["ttl_seconds"]
            .as_u64()
            .is_some_and(|v| !(1..=300).contains(&v))
        || req["max_depth"].as_u64().is_some_and(|v| v > MAX_DEPTH)
        || req["max_items"]
            .as_u64()
            .is_some_and(|v| !(1..=MAX_ITEMS).contains(&v))
    {
        return Err(invalid("Desktop request limit out of range"));
    }
    if let Some(expected) = req["expected_window_id"].as_str()
        && expected
            .parse::<u64>()
            .ok()
            .is_none_or(|v| v == 0 || v.to_string() != expected)
    {
        return Err(invalid(
            "expected_window_id must be a positive decimal identifier",
        ));
    }
    if !req["postcondition"].is_null() {
        let condition = &req["postcondition"];
        if !semantic(&condition["parameters"]) || condition.get("expected_value").is_none() {
            return Err(invalid(
                "Specify a semantic target and expected_value as postcondition",
            ));
        }
    }
    match name {
        _ if local::handles(name) => local::validate(name, req)?,
        "compare_screenshot" => raster::validate(req)?,
        "screen_record" => {
            insights::validate(req)?;
            if !matches!(req["frames"].as_u64(), Some(2..=8))
                || !matches!(req["interval_ms"].as_u64(), Some(250..=2000))
                || !req["output_path"]
                    .as_str()
                    .is_some_and(|s| s.to_ascii_lowercase().ends_with(".png"))
            {
                return Err(invalid(
                    "Use 2–8 frames, 250–2000 ms and a new .png output_path",
                ));
            }
        }
        _ if insights::children(name).is_some() => insights::validate(req)?,
        "window" => {
            if !matches!(op, "list" | "get_active") && !window_selector(p) {
                return Err(invalid("Supply a window selector"));
            }
            if (matches!(op, "move" | "set_window_frame") && !point(p))
                || (matches!(op, "resize" | "set_window_frame") && !dimensions(p))
            {
                return Err(invalid("Invalid window frame"));
            }
        }
        "accessibility" => {
            if matches!(
                op,
                "find_element"
                    | "click"
                    | "focus"
                    | "read_value"
                    | "set_value"
                    | "select_item"
                    | "menu_select"
            ) && !semantic(p)
            {
                return Err(invalid("Specify name or automation_id"));
            }
            if matches!(
                op,
                "close_window"
                    | "minimize_window"
                    | "maximize_window"
                    | "restore_window"
                    | "activate_app"
                    | "set_window_frame"
            ) && !window_selector(p)
            {
                return Err(invalid("Supply a window selector"));
            }
            if op == "set_window_frame" && (!dimensions(p) || !point(p)) {
                return Err(invalid("Invalid window frame"));
            }
            if op == "set_value" && !p["value"].is_string() {
                return Err(invalid("A string value is required"));
            }
            for (key, range) in [("max_depth", 0..=MAX_DEPTH), ("max_items", 1..=MAX_ITEMS)] {
                if !p[key].is_null() && p[key].as_u64().is_none_or(|n| !range.contains(&n)) {
                    return Err(invalid("Invalid observation limit"));
                }
            }
        }
        "input_event" if op == "sequence" => {
            let steps = p["steps"]
                .as_array()
                .filter(|v| (1..=100).contains(&v.len()))
                .ok_or_else(|| invalid("Expected 1 to 100 steps"))?;
            for step in steps {
                if matches!(
                    action(step),
                    "key_down" | "button_down" | "key_up" | "button_up" | "release_all" | "status"
                ) {
                    return Err(invalid("Use self-contained input operations in a sequence"));
                }
                check_input(
                    step["operation"].as_str().unwrap_or(""),
                    &step["parameters"],
                )?;
            }
        }
        "input_event" => check_input(op, p)?,
        "vision" if op == "ocr" => {
            if req["language"].as_str().is_some_and(|s| {
                s.is_empty()
                    || s.len() > 63
                    || s.split('-').any(|part| {
                        part.is_empty() || !part.bytes().all(|c| c.is_ascii_alphanumeric())
                    })
            }) || req["image_base64"]
                .as_str()
                .is_some_and(|s| s.is_empty() || s.len() > 11 * 1024 * 1024)
                || (!req["region"].is_null()
                    && (!dimensions(&req["region"]) || !point(&req["region"])))
                || (!req["app"].is_null() && !window_selector(&req["app"]))
            {
                return Err(invalid("Invalid OCR language tag, image or capture target"));
            }
        }
        "vision"
            if op == "capture_region"
                && (!dimensions(&req["region"]) || !point(&req["region"])) =>
        {
            return Err(invalid("Supply a valid region"));
        }
        "vision"
            if op == "capture_window"
                && req["window_index"].is_null()
                && !window_selector(&req["app"]) =>
        {
            return Err(invalid("Supply a window selector"));
        }
        "vision" if op == "annotate" => {
            if !req["image_base64"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.len() <= 11 * 1024 * 1024)
                || !req["marks"].as_array().is_some_and(|marks| {
                    marks.len() <= 500
                        && marks.iter().all(|mark| {
                            point(&mark["bounds"])
                                && dimensions(&mark["bounds"])
                                && mark["mark_id"].as_str().is_some_and(|s| s.len() <= 32)
                        })
                })
            {
                return Err(invalid("Invalid annotation image or marks"));
            }
        }
        "ui_target_action" => {
            if req["observationId"]
                .as_str()
                .is_none_or(|v| uuid::Uuid::parse_str(v).is_err())
                || req["markId"]
                    .as_str()
                    .and_then(|v| v.parse::<u16>().ok())
                    .is_none_or(|n| !(1..=500).contains(&n))
                || (op == "set_value" && !req["value"].is_string())
            {
                return Err(invalid(
                    "Supply a valid observation, mark number and action parameters",
                ));
            }
        }
        "computer_use" if !matches!(op, "snapshot" | "inspect") => {
            computer_step(req)?;
        }
        "computer_use" | "vision_annotated_capture"
            if req["capture"] == "region"
                && (!dimensions(&req["region"]) || !point(&req["region"])) =>
        {
            return Err(invalid("A region capture requires a valid rectangle"));
        }
        _ => {}
    }
    Ok(())
}

fn digest(value: &impl Serialize) -> Result<String> {
    let bytes = serde_json::to_vec(value).map_err(|_| RuntimeError::Unavailable)?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

struct Interaction<'a> {
    host: &'a McpHost,
    policy: &'a Policy,
    deadline: Instant,
}

impl Interaction<'_> {
    fn owner(&self) -> Result<String> {
        digest(&(
            self.host.actor,
            self.host.session_id(),
            &self.host.files.workspace().id,
        ))
    }

    fn check(&self, name: &str, req: &Value) -> Result<()> {
        let db = self.host.store.connection()?;
        availability::require_available(&db, name)?;
        self.policy.admit(name, object(req)?)?;
        validate(name, req)
    }

    fn ensure_live(&self) -> Result<()> {
        if self
            .host
            .cancelled
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Err(RuntimeError::Unavailable);
        }
        if Instant::now() >= self.deadline {
            return Err(RuntimeError::Limit("Desktop deadline exceeded".into()));
        }
        Ok(())
    }

    fn perform(&self, name: &str, req: &Value) -> Result<Value> {
        self.check(name, req)?;
        self.dispatch(name, req)
    }

    // The local interactions replace file paths with already verified bytes
    // or a checked workspace directory after admitting the original input.
    fn dispatch(&self, name: &str, req: &Value) -> Result<Value> {
        self.ensure_live()?;
        let remaining = self
            .deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| RuntimeError::Limit("Desktop deadline exceeded".into()))?;
        desktop_bridge::invoke(self.host, name, req, remaining)
    }
}

fn computer_step(req: &Value) -> Result<(&'static str, Value)> {
    let op = action(req);
    let mut app = req["app"].as_object().cloned().unwrap_or_default();
    if !req["window_index"].is_null() {
        app.insert("window_index".into(), req["window_index"].clone());
    }
    let t = &req["target"];
    if op == "activate_window" {
        if !window_selector(&Value::Object(app.clone())) {
            return Err(invalid("Supply a window selector"));
        }
        return Ok(("window", json!({"operation":"activate","parameters":app})));
    }
    if !t.is_null() {
        let targets = [
            semantic(t),
            point(t),
            t["observationId"].is_string() && t["markId"].is_string(),
        ];
        if targets.into_iter().filter(|v| *v).count() != 1 {
            return Err(invalid(
                "Supply exactly one semantic, numbered or coordinate target",
            ));
        }
        if targets[2] {
            if op != "click" {
                return Err(invalid("Use ui_target_action for this marked interaction"));
            }
            let step = json!({"observationId":t["observationId"],"markId":t["markId"],"observationHash":t["observationHash"],"action":"click"});
            validate("ui_target_action", &step)?;
            return Ok(("ui_target_action", step));
        }
        if targets[0] {
            if !matches!(op, "click" | "type_text") {
                return Err(invalid("Supply screen coordinates for this action"));
            }
            for key in ["name", "automation_id"] {
                if !t[key].is_null() {
                    app.insert(key.into(), t[key].clone());
                }
            }
            if op == "type_text" {
                app.insert("value".into(), req["text"].clone());
            }
            let step = json!({"action":if op=="click" {"click"}else{"set_value"},"parameters":app});
            validate("accessibility", &step)?;
            return Ok(("accessibility", step));
        }
        if !matches!(op, "click" | "mouse_move" | "right_click" | "double_click") {
            return Err(invalid(
                "Use a semantic target or an already focused window for keyboard input",
            ));
        }
    }
    let mut params = Object::new();
    for key in ["x", "y"] {
        if !t[key].is_null() {
            params.insert(key.into(), t[key].clone());
        }
    }
    for key in ["text", "key", "modifiers", "from", "to", "delta_y"] {
        if !req[key].is_null() {
            params.insert(key.into(), req[key].clone());
        }
    }
    if !app.is_empty() && req["expected_window_id"].is_null() {
        return Err(invalid(
            "Supply expected_window_id before sending input to a selected application",
        ));
    }
    let mut step = json!({"operation":op,"parameters":params});
    if !req["expected_window_id"].is_null() {
        step["expected_window_id"] = req["expected_window_id"].clone();
    }
    validate("input_event", &step)?;
    Ok(("input_event", step))
}
/// Resolve aggregate dependencies before asking for consent or starting a
/// capture. Each actual provider call rechecks availability at dispatch.
pub(super) fn check_dependencies(host: &McpHost, name: &str, request: &Value) -> Result<()> {
    let mut children = Vec::new();
    if let Some(required) = insights::children(name) {
        children.extend_from_slice(required);
    }
    match (name, action(request)) {
        ("audio", _) => children.push("read_file"),
        ("screen_record", _) => {
            children.extend(["window", "vision", "capture_screenshot", "write_file"])
        }
        ("computer_use", "snapshot") => children.extend([
            "vision_annotated_capture",
            "window",
            "accessibility",
            "vision",
        ]),
        ("computer_use", "inspect") => children.push("accessibility"),
        ("computer_use", _) => {
            let (child, _) = computer_step(request)?;
            children.push(child);
            if child == "ui_target_action" {
                children.extend(["window", "accessibility"]);
            }
        }
        ("ui_target_action", _) => children.extend(["window", "accessibility"]),
        ("vision_annotated_capture", _) => children.extend(["window", "accessibility", "vision"]),
        _ => {}
    }
    if !request["postcondition"].is_null() {
        children.push("accessibility");
    }
    if !children.is_empty() {
        let available = host.visible_tools();
        for child in children {
            if !available.iter().any(|tool| tool.name == child) {
                return Err(RuntimeError::Denied(format!(
                    "Required desktop tool {child} is unavailable or disabled"
                )));
            }
        }
    }
    Ok(())
}

fn decode(name: &str, args: Object) -> Result<Value> {
    macro_rules! check {
        ($ty:ty) => {{
            let _: $ty = decode_tool(name, args.clone())?;
        }};
    }
    match name {
        "accessibility" => check!(AccessibilityRequest),
        "input_event" => check!(InputRequest),
        "window" => check!(WindowRequest),
        "vision" => check!(VisionRequest),
        "computer_use" => check!(ComputerRequest),
        "vision_annotated_capture" => check!(CaptureRequest),
        "ui_target_action" => check!(TargetRequest),
        "notification" => check!(NotificationRequest),
        "clipboard" => check!(ClipboardRequest),
        "file_dialog" => check!(DialogRequest),
        "audio" => check!(AudioRequest),
        "capture_screenshot" => check!(ScreenshotRequest),
        "screen_record" => check!(RecordingRequest),
        "compare_screenshot" => check!(CompareRequest),
        _ if insights::children(name).is_some() => check!(UiRequest),
        _ => return Err(invalid("Unknown desktop tool")),
    }
    let value = Value::Object(args);
    validate(name, &value)?;
    Ok(value)
}

pub(super) fn invoke(host: &McpHost, name: &str, args: Object, policy: &Policy) -> Result<Value> {
    let mut request = decode(name, args)?;
    host.check_workspace(request["workspaceId"].as_str())?;
    check_dependencies(host, name, &request)?;
    let fields = request.as_object_mut().ok_or(RuntimeError::Unavailable)?;
    let timeout = fields
        .remove("timeout_seconds")
        .and_then(|v| v.as_f64())
        .unwrap_or(if matches!(name, "audio" | "file_dialog") {
            150.
        } else {
            30.
        });
    let approval = fields.remove("approvalId");
    fields.remove("workspaceId");
    fields.retain(|_, v| !v.is_null());
    let interaction = Interaction {
        host,
        policy,
        deadline: Instant::now() + Duration::from_secs_f64(timeout),
    };
    let _serial = INTERACTION
        .try_lock()
        .map_err(|_| RuntimeError::Conflict("Another desktop interaction is active".into()))?;
    let args = object(&request)?;
    let operation = action(&request);
    let preview = policy.preview(name, args, true);
    if preview["decision"] == "deny" {
        return Err(RuntimeError::Denied(
            "Desktop action denied by profile".into(),
        ));
    }
    let wave = if name == "audio" {
        Some(local::audio(&interaction, &request)?)
    } else {
        None
    };
    if preview["hostApprovalRequired"] == true {
        let target = format!(
            "{name} / {}{}",
            if name == "notification" {
                "show"
            } else if operation.is_empty() {
                "capture or marked target"
            } else {
                operation
            },
            request["expected_window_id"]
                .as_str()
                .or_else(|| request["window_id"].as_str())
                .map(|id| format!(" / window {id}"))
                .unwrap_or_default()
        );
        let target = if name == "screen_record" {
            format!(
                "{target} / {} frames at {} ms / {}",
                request["frames"], request["interval_ms"], request["output_path"]
            )
        } else {
            target
        };
        let binding = if let Some(wave) = &wave {
            digest(&(host.session_id(), name, &request, &wave.sha256))?
        } else {
            digest(&(host.session_id(), name, &request))?
        };
        file_edit::authorize_action_when(
            &host.store,
            &host.files.workspace().id,
            host.actor,
            name,
            &target,
            &binding,
            approval.as_ref().and_then(Value::as_str),
            || {
                // Accepting the prompt can move focus to Desktop. Keep the approval
                // usable until focus returns. The provider checks again before input.
                #[cfg(windows)]
                if matches!(name, "input_event" | "computer_use")
                    && let Some(expected) = request["expected_window_id"].as_str()
                    && unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() }
                        as usize
                        != expected.parse::<usize>().unwrap_or(0)
                {
                    return Err(RuntimeError::Conflict(
                        "Focus changed. No input sent. Refocus the approved window and retry the same request with this approvalId before it expires.".into(),
                    ));
                }
                Ok(())
            },
        )?;
    }
    if local::handles(name) {
        return local::run(&interaction, name, &request, wave);
    }
    if name == "screen_record" {
        return raster::record(&interaction, &request);
    }
    let (primitive, step) = match (name, operation) {
        ("compare_screenshot", _) => {
            return raster::compare_request(&interaction, &request);
        }
        ("capture_screenshot", _) if request["referenceOnly"] == true => {
            let capture = insights::run(&interaction, name, &request)?;
            interaction.ensure_live()?;
            return raster::reference(interaction.owner()?, capture);
        }
        _ if insights::children(name).is_some() => {
            return insights::run(&interaction, name, &request);
        }
        ("vision_annotated_capture", _) | ("computer_use", "snapshot") => {
            return marks::snapshot(&interaction, &request);
        }
        ("ui_target_action", _) => return marks::act(&interaction, &request),
        ("computer_use", "inspect") => {
            let mut params = request["app"].as_object().cloned().unwrap_or_default();
            for key in ["window_index", "max_depth", "max_items"] {
                if !request[key].is_null() {
                    params.insert(key.into(), request[key].clone());
                }
            }
            (
                "accessibility",
                json!({"action":"inspect_elements","parameters":params}),
            )
        }
        ("computer_use", _) => computer_step(&request)?,
        ("input_event", "sequence") => return sequence(&interaction, &request),
        _ => (name, request),
    };
    if primitive == "ui_target_action" {
        interaction.check(primitive, &step)?;
        return marks::act(&interaction, &step);
    }
    let mut provider_step = step.clone();
    let params = provider_step
        .as_object_mut()
        .ok_or(RuntimeError::Unavailable)?;
    for key in ["postcondition", "previousHash", "verify", "session_id"] {
        params.remove(key);
    }
    let post = postcondition(&step);
    if let Some(ref probe) = post {
        interaction.check("accessibility", probe)?;
    }
    let mut result = interaction.perform(primitive, &provider_step)?;
    if !result.is_object() {
        return Ok(result);
    }
    if matches!(primitive, "accessibility" | "vision")
        && permission(primitive, object(&step)?) == Permission::Read
    {
        let hash = digest(&result)?;
        result["observationHash"] = json!(hash);
        if step["previousHash"] == hash {
            return Ok(json!({"unchanged":true,"observationHash":hash}));
        }
        result["unchanged"] = json!(false);
    }
    if primitive == "window"
        && step["verify"] == true
        && matches!(action(&step), "move" | "resize" | "set_window_frame")
    {
        let observed = interaction.perform(
            "window",
            &json!({"operation":"get_bounds","parameters":step["parameters"]}),
        );
        match observed {
            Ok(val) => {
                let bounds = val.get("bounds").unwrap_or(&val);
                result["verified"] = json!(
                    ["x", "y", "width", "height"]
                        .iter()
                        .filter(|k| step["parameters"][**k].is_number())
                        .all(|k| bounds[k].as_f64() == step["parameters"][k].as_f64())
                );
                result["observedBounds"] = bounds.clone();
            }
            Err(e) => {
                result["verified"] = json!(false);
                result["verificationError"] = json!(e.code());
            }
        }
    }
    if let Some(probe) = post {
        match interaction.perform("accessibility", &probe) {
            Ok(actual) => {
                result["postconditionMet"] =
                    json!(actual.get("value") == step["postcondition"].get("expected_value"))
            }
            Err(e) => {
                result["postconditionMet"] = json!(false);
                result["verificationError"] = json!(e.code());
            }
        }
    }
    Ok(result)
}

fn postcondition(req: &Value) -> Option<Value> {
    req.get("postcondition")
        .map(|post| json!({"action":"read_value","parameters":post["parameters"]}))
}

fn sequence(ctx: &Interaction<'_>, request: &Value) -> Result<Value> {
    let steps = request["parameters"]["steps"]
        .as_array()
        .ok_or_else(|| invalid("Missing sequence"))?;
    let mut planned = Vec::with_capacity(steps.len());
    for step in steps {
        let mut next = json!({"operation":step["operation"]});
        if !step["parameters"].is_null() {
            next["parameters"] = step["parameters"].clone();
        }
        if let Some(expected) = request.get("expected_window_id") {
            next["expected_window_id"] = expected.clone();
        }
        ctx.check("input_event", &next)?;
        planned.push(next);
    }
    let post = postcondition(request);
    if let Some(ref probe) = post {
        ctx.check("accessibility", probe)?;
    }
    let mut results = vec![];
    for step in planned {
        match ctx.perform("input_event", &step) {
            Ok(out) => results.push(out),
            Err(error) => {
                return Ok(
                    json!({"completed":false,"failedIndex":results.len(),"results":results,"errorCode":error.code(),"retrySafe":false}),
                );
            }
        }
    }
    let mut output = json!({"completed":true,"results":results});
    if let Some(probe) = post {
        output["postconditionMet"] = json!(
            ctx.perform("accessibility", &probe)
                .is_ok_and(|v| v.get("value") == request["postcondition"].get("expected_value"))
        );
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn published_observation_limits_match_desktop_preflight() {
        for contract in tools() {
            let name = contract.name.as_ref();
            let (mut request, max_items) = match name {
                "accessibility" => (json!({"action":"inspect_elements","parameters":{}}), 2000),
                "computer_use" => (json!({"action":"inspect"}), 2000),
                "vision_annotated_capture" => {
                    (json!({"capture":"window","app":{"window_id":"42"}}), 2000)
                }
                "capture_ui_state" | "visual_context" | "layout_metadata" | "form_context"
                | "debug_ui" => (json!({"window_id":"42"}), 500),
                _ => continue,
            };
            let properties = &contract.input_schema["properties"];
            let limits = if name == "accessibility" {
                &properties["parameters"]["properties"]
            } else {
                properties
            };
            assert_eq!(limits["max_depth"]["maximum"], 12, "{name}");
            assert_eq!(limits["max_items"]["minimum"], 1, "{name}");
            assert_eq!(limits["max_items"]["maximum"], max_items, "{name}");
            for (depth, count, accepted) in [
                (18, 150, false),
                (12, 150, true),
                (0, max_items, true),
                (12, 0, false),
                (12, max_items + 1, false),
            ] {
                let input = if name == "accessibility" {
                    &mut request["parameters"]
                } else {
                    &mut request
                };
                input["max_depth"] = json!(depth);
                input["max_items"] = json!(count);
                assert_eq!(
                    validate(name, &request).is_ok(),
                    accepted,
                    "{name} {request}"
                );
            }
        }
    }

    #[test]
    fn routes_only_explicit_targets_and_checks_every_step() {
        assert_eq!(
            computer_step(&json!({"action":"click","target":{"name":"ตกลง"}}))
                .unwrap()
                .0,
            "accessibility"
        );
        assert_eq!(
            computer_step(&json!({"action":"click","target":{"x":14,"y":32}}))
                .unwrap()
                .0,
            "input_event"
        );
        assert!(
            computer_step(&json!({"action":"click","target":{"x":1,"y":1,"name":"OK"}})).is_err()
        );
        assert!(
            computer_step(&json!({"action":"type_text","text":"ok","target":{"x":1,"y":1}}))
                .is_err()
        );
        assert!(validate("input_event",&json!({"operation":"sequence","parameters":{"steps":[
            {"operation":"click","parameters":{"x":1,"y":2}},{"operation":"click","parameters":{"y":2}}
        ]}})).is_err());
        assert!(validate("window", &json!({"operation":"close"})).is_err());
        assert!(
            validate(
                "input_event",
                &json!({"operation":"press_key","parameters":{"key":"A"},"expected_window_id":"0"})
            )
            .is_err()
        );
    }

    #[test]
    fn mutations_never_inherit_read_permission() {
        for (tool, op, expected) in [
            ("accessibility", "observe", Permission::Read),
            ("accessibility", "click", Permission::Execute),
            ("input_event", "type_text", Permission::Execute),
            ("window", "close", Permission::Dangerous),
            ("computer_use", "inspect", Permission::Read),
            ("ui_target_action", "", Permission::Execute),
        ] {
            let args = json!({"action":op});
            assert!(permission(tool, args.as_object().unwrap()) == expected);
        }
    }
}
