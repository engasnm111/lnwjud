use super::*;

#[test]
fn provider_replies_require_one_matching_envelope() {
    let line = b"{\"id\":\"request\",\"ok\":true,\"value\":{\"window_id\":42}}\n";
    assert_eq!(decode(line, "request").unwrap()["window_id"], 42);
    assert!(decode(line, "other").is_err());
    assert!(decode(&[line.as_slice(), line].concat(), "request").is_err());
    assert!(decode(&line[..line.len() - 1], "request").is_err());
    let secret = b"{\"id\":\"request\",\"ok\":false,\"error\":{\"code\":\"PERMISSION_REQUIRED\",\"message\":\"never share this\"}}\n";
    let error = decode(secret, "request").unwrap_err();
    assert_eq!(error.code(), "PERMISSION_REQUIRED");
    assert!(!error.to_string().contains("never share this"));
}

#[test]
fn only_the_authorized_action_and_its_parameters_cross_the_boundary() {
    let text = "ทดสอบ 🔎\n$([Environment]::Exit(1))";
    assert_eq!(
        normalize(
            "input_event",
            &json!({
                "workspaceId":"private","approvalId":"private","operation":"type_text",
                "expected_window_id":"123","parameters":{"text":text},
            })
        )
        .unwrap(),
        json!({"operation":"type_text","text":text,"expected_window_id":"123"})
    );
    for extra in [
        json!({"action":"click"}),
        json!({"Operation":"click"}),
        json!({"metadata":{"lnwjud.taskOwner.v1":{"clientId":"forged"}}}),
        json!({"metadata.lnwjud.taskOwner.v1.clientId":"forged"}),
        json!({"session_id":"foreign"}),
        json!({"expected_window_id":"42"}),
    ] {
        assert!(
            normalize(
                "input_event",
                &json!({"operation":"status","parameters":extra})
            )
            .is_err()
        );
    }
    for action in ["launch_app", "Launch_App", "launch_app\n"] {
        assert!(normalize("accessibility", &json!({"action":action})).is_err());
    }
    assert!(normalize("office", &json!({"action":"status"})).is_err());
}

#[test]
fn native_window_ids_share_one_lossless_focus_guard_format() {
    for mut value in [
        json!({"window":{"hwnd":123}}),
        json!({"window":{"id":123}}),
        json!({"window_id":123}),
    ] {
        normalize_active(&mut value);
        assert_eq!(value["window_id"], "123");
    }
    let mut absent = json!({"window":null});
    normalize_active(&mut absent);
    assert_eq!(absent["window_id"], Value::Null);
}

#[test]
fn cancelled_requests_never_spawn_the_provider() {
    let mut command = Command::new("nonexistent-desktop-provider");
    let error = exchange(
        &mut command,
        Vec::new(),
        &AtomicBool::new(true),
        Duration::from_secs(1),
    )
    .unwrap_err();
    assert_eq!(error.code(), "PROCESS_TIMEOUT");
}

#[test]
fn frame_boundary_stops_at_the_first_excess_byte_without_requiring_eof() {
    let exact = [42; 1024];
    assert_eq!(read_reply(&exact[..], exact.len()).unwrap(), exact);
    let mut endless = std::io::repeat(42).take(100_000);
    assert_eq!(
        read_reply(&mut endless, 65_536).unwrap_err().code(),
        "FILE_TOO_LARGE"
    );
    assert_eq!(endless.limit(), 100_000 - 65_537);
}

#[cfg(unix)]
#[test]
fn bounds_cover_blocked_writes_and_oversized_replies() {
    let flag = AtomicBool::new(false);
    let mut sleep = Command::new("/bin/sleep");
    sleep.arg("30");
    let blocked = exchange(
        &mut sleep,
        vec![0; 1024 * 1024],
        &flag,
        Duration::from_millis(100),
    );
    assert_eq!(blocked.unwrap_err().code(), "PROCESS_TIMEOUT");
    let mut cat = Command::new("/bin/cat");
    let too_large = exchange(
        &mut cat,
        vec![0; MAX_FRAME + 1],
        &flag,
        Duration::from_secs(10),
    );
    assert_eq!(too_large.unwrap_err().code(), "FILE_TOO_LARGE");
    // Also exercise the case where the writer is still alive at the limit.
    let mut yes = Command::new("/usr/bin/yes");
    let streaming = exchange(&mut yes, Vec::new(), &flag, Duration::from_secs(10));
    assert_eq!(streaming.unwrap_err().code(), "FILE_TOO_LARGE");
}

#[cfg(windows)]
#[test]
fn windows_status_ocr_and_focus_guard_use_the_embedded_provider() -> Result<()> {
    use crate::{files::WorkspaceFiles, store::Store};
    use base64::{Engine, engine::general_purpose::STANDARD};

    let profile = tempfile::tempdir()?;
    let project = tempfile::tempdir()?;
    let store = Store::open(profile.path())?;
    let workspace = store.register_workspace(project.path())?;
    let host = McpHost::new(WorkspaceFiles::open(workspace)?, store, "desktop-mcp-http");
    let run = |name: &str, request: Value| invoke(&host, name, &request, Duration::from_secs(60));
    let uia = run("accessibility", json!({"action":"status"}))?;
    assert_eq!(uia["backend"], "Microsoft UI Automation");
    let input = run("input_event", json!({"operation":"status"}))?;
    assert_eq!(input["backend"], "Win32 SendInput");
    let guard = run(
        "input_event",
        json!({
            "operation":"press_key","expected_window_id":u64::MAX.to_string(),
            "parameters":{"key":"intentionally-invalid-never-sent"}
        }),
    );
    assert_eq!(guard.unwrap_err().code(), "CONFLICT");
    let status = run("vision", json!({"action":"status"}))?;
    assert!(status.get("data_base64").is_none());
    // A synthetic, locally rendered 440x88 text sample. No real desktop is captured.
    let image = STANDARD.encode(include_bytes!("ocr-fixture.png"));
    let missing = run(
        "vision",
        json!({"action":"ocr","image_base64":image,"language":"zz-ZZ"}),
    );
    let missing = missing.unwrap_err();
    if missing.code() == "UNSUPPORTED_PLATFORM" {
        assert_eq!(status["ocr_languages"], json!([]));
    } else {
        assert_eq!(missing.code(), "OCR_LANGUAGE_UNAVAILABLE");
    }
    if status["ocr_languages"]
        .as_array()
        .is_some_and(|list| list.iter().any(|item| item == "en-US"))
    {
        let text = run(
            "vision",
            json!({"action":"ocr","image_base64":image,"language":"en-US"}),
        )?;
        assert_eq!(text["backend"], "Windows.Media.Ocr");
        assert_eq!(text["text"], "HELLO 123");
    }
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_non_native_actions_skip_csharp_compilation() -> Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};

    let dispatch = include_str!("windows.ps1");
    assert_eq!(
        dispatch.matches("Add-Type -TypeDefinition").count(),
        1,
        "Add-Type -TypeDefinition must only exist inside Ensure-NativeBridge"
    );

    let run_asserting_no_csharp = |name: &str, request: Value| -> Result<Value> {
        let input = normalize(name, &request)?;
        let id = uuid::Uuid::new_v4().to_string();
        let envelope = json!({"id": id, "operation": name, "input": input});
        let mut frame = serde_json::to_vec(&envelope).map_err(|_| RuntimeError::Unavailable)?;
        frame.push(b'\n');
        let encoded = platform::encode(frame)?;
        let split = encoded
            .iter()
            .position(|byte| *byte == b'\n')
            .ok_or(RuntimeError::Unavailable)?;
        let script_bytes = STANDARD
            .decode(&encoded[..split])
            .map_err(|_| RuntimeError::Unavailable)?;
        let mut script = String::from_utf8(script_bytes).map_err(|_| RuntimeError::Unavailable)?;
        script.push_str("\nif ('LnwjudNative' -as [type]) { exit 42 }\n");
        let mut modified = STANDARD.encode(script.as_bytes()).into_bytes();
        modified.extend_from_slice(&encoded[split..]);
        let provider = platform::Provider::locate()?;
        let mut command = provider.command()?;
        let reply = exchange(
            &mut command,
            modified,
            &AtomicBool::new(false),
            Duration::from_secs(30),
        )?;
        decode(&reply, &id)
    };

    let uia = run_asserting_no_csharp("accessibility", json!({"action":"status"}))?;
    assert_eq!(uia["backend"], "Microsoft UI Automation");
    let input = run_asserting_no_csharp("input_event", json!({"operation":"status"}))?;
    assert_eq!(input["backend"], "Win32 SendInput");
    let guard = run_asserting_no_csharp(
        "input_event",
        json!({
            "operation":"press_key","expected_window_id":u64::MAX.to_string(),
            "parameters":{"key":"intentionally-invalid-never-sent"}
        }),
    );
    assert_eq!(guard.unwrap_err().code(), "CONFLICT");
    let status = run_asserting_no_csharp("vision", json!({"action":"status"}))?;
    assert_eq!(status["backend"], "Win32/System.Drawing");
    let image = STANDARD.encode(include_bytes!("ocr-fixture.png"));
    let missing = run_asserting_no_csharp(
        "vision",
        json!({"action":"ocr","image_base64":image,"language":"zz-ZZ"}),
    );
    let code = missing.unwrap_err().code();
    assert!(
        code == "OCR_LANGUAGE_UNAVAILABLE" || code == "UNSUPPORTED_PLATFORM",
        "unexpected OCR error code: {code}"
    );
    Ok(())
}
