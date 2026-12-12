//! Windows interaction helpers. Only typed JSON is passed to the embedded
//! provider. Paths returned by a native dialog are selections, never grants.
use super::{Interaction, Object, Permission, Result, RuntimeError, Value, action, invalid, json};
use crate::files::{
    WorkspaceFiles, contains_credentials, read_io_error, secret_access_denied, secret_path,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::OnceLock,
};

const MAX_WAVE: u64 = 8 * 1024 * 1024;

pub(super) fn handles(name: &str) -> bool {
    matches!(name, "notification" | "file_dialog" | "clipboard" | "audio")
}

pub(super) fn permission(name: &str, args: &Object) -> Permission {
    let action = args.get("action").and_then(Value::as_str);
    if args.get("dry_run").and_then(Value::as_bool) == Some(true)
        || matches!(
            (name, action),
            ("clipboard", Some("get_text")) | ("audio", Some("inspect"))
        )
    {
        Permission::Read
    } else {
        Permission::Execute
    }
}

pub(super) fn requires_approval(name: &str, args: &Object) -> bool {
    handles(name)
        && args.get("dry_run").and_then(Value::as_bool) != Some(true)
        && !(name == "audio" && args.get("action").and_then(Value::as_str) == Some("inspect"))
}

fn check_text(text: &str) -> Result<()> {
    static SENSITIVE: OnceLock<regex::Regex> = OnceLock::new();
    let pattern = SENSITIVE.get_or_init(|| regex::Regex::new(
        r"(?i)(?:\b(?:password|passphrase|api[_ -]?key|access[_ -]?token|refresh[_ -]?token|client[_ -]?secret|secret|authorization)\s*[:=]|\bbearer\s+\S+|\beyJ[\w-]+\.[\w-]+\.[\w-]+|\b[A-Z0-9_]{3,}(?:TOKEN|SECRET|PASSWORD|API_KEY)=)"
    ).expect("valid credential label expression"));
    if contains_credentials(text.as_bytes()) || pattern.is_match(text) {
        return Err(secret_access_denied());
    }
    if text.len() > 65_536 || text.contains('\0') {
        return Err(invalid("Expected plain text of at most 64 KiB"));
    }
    Ok(())
}

pub(super) fn validate(name: &str, req: &Value) -> Result<()> {
    match (name, action(req)) {
        ("notification", "" | "show") => {
            for (key, max) in [("title", 120), ("message", 2000)] {
                let text = req[key]
                    .as_str()
                    .filter(|s| !s.trim().is_empty() && s.encode_utf16().count() <= max)
                    .ok_or_else(|| {
                        invalid(
                            "Notification requires a title and message within the length limits",
                        )
                    })?;
                check_text(text)?;
            }
        }
        ("clipboard", "set_text") => {
            check_text(
                req["text"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| invalid("Supply clipboard text"))?,
            )?;
        }
        ("clipboard", "get_text") if req["text"].is_null() => {}
        ("file_dialog", "open" | "save") => {
            if action(req) == "open" && !req["file_name"].is_null()
                || action(req) == "save" && !req["multi_select"].is_null()
            {
                return Err(invalid(
                    "Only open supports multi_select. Only save accepts file_name",
                ));
            }
            if let Some(filename) = req["file_name"].as_str() {
                if filename.trim().is_empty()
                    || filename.len() > 255
                    || filename.contains(['/', '\\', ':', '?', '*', '"', '<', '>', '|'])
                    || filename.chars().any(char::is_control)
                    || matches!(filename, "." | "..")
                    || filename.ends_with([' ', '.'])
                {
                    return Err(invalid("Supply a plain file name"));
                }
                if secret_path(Path::new(filename)) {
                    return Err(secret_access_denied());
                }
            }
        }
        ("audio", "inspect" | "play") => {
            if req["file_path"].as_str().is_none_or(|s| {
                s.len() > 4096
                    || !Path::new(s)
                        .extension()
                        .is_some_and(|v| v.eq_ignore_ascii_case("wav"))
            }) {
                return Err(invalid("Choose a workspace WAV file"));
            }
        }
        _ => return Err(invalid("Unsupported desktop action or parameters")),
    }
    Ok(())
}

pub(super) struct Wave {
    bytes: Vec<u8>,
    pub(super) sha256: String,
    info: Value,
}

impl Wave {
    fn parse(bytes: Vec<u8>) -> Result<Self> {
        let bad = || invalid("Expected an uncompressed, bounded mono or stereo PCM WAV file");
        if bytes.len() < 44
            || bytes.len() as u64 > MAX_WAVE
            || &bytes[..4] != b"RIFF"
            || &bytes[8..12] != b"WAVE"
        {
            return Err(bad());
        }
        let word = |at| u16::from_le_bytes([bytes[at], bytes[at + 1]]) as u32;
        let dword =
            |at| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
        if dword(4) as usize != bytes.len() - 8 {
            return Err(bad());
        }
        let mut cursor = 12usize;
        let mut format = None;
        let mut data = None;
        while cursor < bytes.len() {
            let start = cursor + 8;
            if start > bytes.len() {
                return Err(bad());
            }
            let length = dword(cursor + 4) as usize;
            let end = start
                .checked_add(length)
                .filter(|n| *n <= bytes.len())
                .ok_or_else(bad)?;
            match &bytes[cursor..cursor + 4] {
                b"fmt " if format.is_none() && (16..=18).contains(&length) && word(start) == 1 => {
                    format = Some(start)
                }
                b"data" if data.is_none() && length > 0 => data = Some((start, end)),
                b"fmt " | b"data" => return Err(bad()),
                _ => {}
            }
            cursor = end + length % 2;
        }
        if cursor != bytes.len() {
            return Err(bad());
        }
        let header = format.ok_or_else(bad)?;
        let (start, end) = data.ok_or_else(bad)?;
        let channels = word(header + 2);
        let rate = dword(header + 4);
        let bits = word(header + 14);
        if !matches!(channels, 1 | 2) || !(8000..=192000).contains(&rate) || !matches!(bits, 8 | 16)
        {
            return Err(bad());
        }
        let alignment = channels * (bits / 8);
        if word(header + 12) != alignment
            || dword(header + 8) != rate * alignment
            || !(end - start).is_multiple_of(alignment as usize)
        {
            return Err(bad());
        }
        let seconds = (end - start) as f64 / f64::from(rate * alignment);
        if seconds > 120.0 {
            return Err(invalid("Audio is limited to 120 seconds"));
        }
        let sha256 = hex::encode(Sha256::digest(&bytes));
        let info = json!({"format":"PCM","sha256":sha256,"bytes":bytes.len(),"channels":channels,
            "sampleRate":rate,"bitsPerSample":bits,"durationSeconds":seconds});
        // Rebuild only the verified PCM chunks. Do not expose paths or embedded
        // metadata to the media backend.
        let mut pcm = Vec::with_capacity(44 + end - start + 1);
        pcm.extend(b"RIFF");
        pcm.extend(((36 + end - start + (end - start) % 2) as u32).to_le_bytes());
        pcm.extend(b"WAVEfmt ");
        pcm.extend(16u32.to_le_bytes());
        pcm.extend(&bytes[header..header + 16]);
        pcm.extend(b"data");
        pcm.extend(((end - start) as u32).to_le_bytes());
        pcm.extend(&bytes[start..end]);
        if !pcm.len().is_multiple_of(2) {
            pcm.push(0);
        }
        Ok(Self {
            bytes: pcm,
            sha256,
            info,
        })
    }
}

pub(super) fn audio(ctx: &Interaction<'_>, req: &Value) -> Result<Wave> {
    ctx.ensure_live()?;
    ctx.check("read_file", &json!({"path":req["file_path"]}))?;
    let files = &ctx.host.files;
    let path = files.read_input_path(
        Path::new(
            req["file_path"]
                .as_str()
                .ok_or_else(|| invalid("Missing WAV path"))?,
        ),
        false,
    )?;
    let path = files.canonical_read_path(&path)?;
    if !path
        .extension()
        .is_some_and(|v| v.eq_ignore_ascii_case("wav"))
    {
        return Err(invalid("Choose a workspace WAV file"));
    }
    let mut bytes = Vec::new();
    files
        .open_guarded_read(&path)?
        .take(MAX_WAVE + 1)
        .read_to_end(&mut bytes)
        .map_err(read_io_error)?;
    if bytes.len() as u64 > MAX_WAVE {
        return Err(RuntimeError::Limit("WAV exceeds 8 MiB".into()));
    }
    if contains_credentials(&bytes) {
        return Err(secret_access_denied());
    }
    Wave::parse(bytes)
}

fn dialog_payload(files: &WorkspaceFiles, req: &Value) -> Result<Value> {
    let initial = req["initial_directory"].as_str().unwrap_or(".");
    let relative = files.read_input_path(Path::new(initial), true)?;
    let canonical = files.canonical_read_path(&relative)?;
    let directory = files.workspace().real_root_path.join(canonical);
    if !directory.is_dir() {
        return Err(invalid("Select an existing workspace directory"));
    }
    let mut payload = json!({"action":action(req),"initial_directory":directory});
    if let Some(name) = req["file_name"].as_str() {
        files.read_input_path(Path::new(name), false)?;
        payload["file_name"] = json!(name);
    }
    if let Some(multi) = req["multi_select"].as_bool() {
        payload["multi_select"] = json!(multi);
    }
    Ok(payload)
}

fn selection(files: &WorkspaceFiles, raw: &Value, save: bool) -> Result<PathBuf> {
    let path = Path::new(raw.as_str().ok_or(RuntimeError::Unavailable)?);
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(RuntimeError::Unavailable);
    }
    // A native picker can spell the registered root through an OS alias
    // (e.g. /var vs /private/var or a Windows junction). Resolve only the
    // existing parent, then check it against the registered root again.
    // The leaf may be new and must still go through the guarded file handle.
    let relative = match files.read_input_path(path, false) {
        Err(error) if error.code() == "PATH_OUTSIDE_WORKSPACE" => {
            if path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
                || secret_path(path)
            {
                return Err(error);
            }
            #[cfg(windows)]
            if path.as_os_str().to_string_lossy().starts_with(r"\\") {
                return Err(error);
            }
            let parent = path.parent().ok_or(RuntimeError::Unavailable)?;
            let resolved = dunce::canonicalize(parent).map_err(|_| error)?;
            files.read_input_path(
                &resolved.join(path.file_name().ok_or(RuntimeError::Unavailable)?),
                false,
            )?
        }
        result => result?,
    };
    if secret_path(&relative) {
        return Err(secret_access_denied());
    }
    match files.canonical_read_path(&relative) {
        Ok(canonical) => {
            files.open_guarded_read(&canonical)?;
            Ok(canonical)
        }
        Err(e) if save && e.code() == "FILE_NOT_FOUND" => {
            let parent = relative
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let directory = files.canonical_read_path(parent)?;
            Ok(directory.join(relative.file_name().ok_or(RuntimeError::Unavailable)?))
        }
        Err(e) => Err(e),
    }
}

fn validate_dialog(files: &WorkspaceFiles, req: &Value, value: &Value) -> Result<Value> {
    if value["canceled"] == true {
        return Ok(json!({"canceled":true}));
    }
    if value["canceled"] != false {
        return Err(RuntimeError::Unavailable);
    }
    if action(req) == "save" {
        return Ok(
            json!({"canceled":false,"path":selection(files,&value["path"],true)?,"written":false}),
        );
    }
    let limit = if req["multi_select"] == true { 32 } else { 1 };
    let paths = value["paths"]
        .as_array()
        .filter(|p| (1..=limit).contains(&p.len()))
        .ok_or(RuntimeError::Unavailable)?;
    let selected: Vec<_> = paths
        .iter()
        .map(|path| selection(files, path, false))
        .collect::<Result<_>>()?;
    Ok(json!({"canceled":false,"paths":selected}))
}

fn clipboard_read(value: &Value) -> Result<Value> {
    let text = value["text"].as_str().ok_or(RuntimeError::Unavailable)?;
    check_text(text)?;
    Ok(json!({"text":text,"characters":text.chars().count()}))
}

pub(super) fn run(
    ctx: &Interaction<'_>,
    name: &str,
    req: &Value,
    wave: Option<Wave>,
) -> Result<Value> {
    ctx.check(name, req)?;
    ctx.ensure_live()?;
    let action = if name == "notification" {
        "show"
    } else {
        action(req)
    };
    let dialog = if name == "file_dialog" {
        Some(dialog_payload(&ctx.host.files, req)?)
    } else {
        None
    };
    if req["dry_run"] == true {
        return Ok(
            json!({"tool":name,"action":action,"dryRun":true,"executed":false,
            "approvalRequiredForExecution":!(name=="audio" && action=="inspect"),
            "audio":wave.map(|v| v.info)}),
        );
    }
    if let Some(wave) = wave {
        let mut info = wave.info;
        if action == "play" {
            ctx.check("read_file", &json!({"path":req["file_path"]}))?;
            let value = ctx.dispatch(
                name,
                &json!({"action":"play","wave_base64":STANDARD.encode(wave.bytes)}),
            )?;
            if value["played"] != true {
                return Err(RuntimeError::Unavailable);
            }
            info["played"] = json!(true);
        }
        return Ok(info);
    }
    let payload = match name {
        "notification" => json!({"action":"show","title":req["title"],"message":req["message"]}),
        "file_dialog" => dialog.ok_or(RuntimeError::Unavailable)?,
        "clipboard" => json!({"action":action,"text":req["text"]}),
        _ => return Err(invalid("Unsupported interaction")),
    };
    let result = ctx.dispatch(name, &payload)?;
    match (name, action) {
        ("file_dialog", _) => validate_dialog(&ctx.host.files, req, &result),
        ("clipboard", "get_text") => clipboard_read(&result),
        ("clipboard", "set_text") if result["set"] == true => {
            Ok(json!({"set":true,"length":result["length"]}))
        }
        ("notification", _) if result["shown"] == true => {
            Ok(json!({"submitted":true,"toast":result["toast"]}))
        }
        _ => Err(RuntimeError::Unavailable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{files::WorkspaceFiles, store::Store};

    fn sample() -> Vec<u8> {
        let mut wave = b"RIFF".to_vec();
        wave.extend(196u32.to_le_bytes());
        wave.extend(b"WAVEfmt ");
        wave.extend(16u32.to_le_bytes());
        wave.extend(1u16.to_le_bytes());
        wave.extend(1u16.to_le_bytes());
        wave.extend(8000u32.to_le_bytes());
        wave.extend(16000u32.to_le_bytes());
        wave.extend(2u16.to_le_bytes());
        wave.extend(16u16.to_le_bytes());
        wave.extend(b"data");
        wave.extend(160u32.to_le_bytes());
        wave.extend([0; 160]);
        wave
    }

    #[test]
    fn validates_pcm_before_arithmetic_and_handles_malformed_chunks() -> Result<()> {
        let good = sample();
        let wave = Wave::parse(good.clone())?;
        assert_eq!(wave.info["sampleRate"], 8000);
        assert_eq!(wave.info["durationSeconds"], 0.01);
        assert_eq!(wave.bytes, good);
        for (start, end) in [
            (4, 8),
            (16, 20),
            (20, 22),
            (22, 24),
            (24, 28),
            (32, 34),
            (34, 36),
            (40, 44),
        ] {
            let mut bad = good.clone();
            bad[start..end].fill(255);
            assert!(Wave::parse(bad).is_err());
        }
        assert!(Wave::parse(good[..42].to_vec()).is_err());
        Ok(())
    }

    #[test]
    fn sensitive_clipboard_text_is_never_returned_or_submitted() {
        let message = "ทดสอบข้อความ";
        assert_eq!(
            clipboard_read(&json!({"text":message})).unwrap()["text"],
            message
        );
        for text in [
            "password=sample",
            "API_KEY: sample",
            "Bearer fake",
            "-----BEGIN PRIVATE KEY-----",
        ] {
            assert_eq!(
                clipboard_read(&json!({"text":text})).unwrap_err().code(),
                "SECRET_ACCESS_DENIED"
            );
            assert!(validate("clipboard", &json!({"action":"set_text","text":text})).is_err());
        }
        assert!(
            validate(
                "clipboard",
                &json!({"action":"get_text","text":"unexpected"})
            )
            .is_err()
        );
        assert!(
            validate(
                "file_dialog",
                &json!({"action":"save","file_name":"../outside"})
            )
            .is_err()
        );
        assert!(validate("file_dialog", &json!({"action":"save","file_name":".env"})).is_err());
    }

    #[test]
    fn every_live_interaction_requests_consent_and_dry_runs_are_read_only() -> Result<()> {
        for (name, mut input) in [
            ("clipboard", json!({"action":"get_text"})),
            ("clipboard", json!({"action":"set_text","text":"sample"})),
            ("file_dialog", json!({"action":"open"})),
            (
                "file_dialog",
                json!({"action":"save","file_name":"sample.txt"}),
            ),
            (
                "notification",
                json!({"title":"Demo","message":"Fixture only"}),
            ),
            ("audio", json!({"action":"play","file_path":"sample.wav"})),
        ] {
            let args = input.as_object().unwrap();
            super::super::decode(name, args.clone())?;
            assert!(super::super::requires_approval(name, args));
            input["dry_run"] = json!(true);
            let dry = input.as_object().unwrap();
            assert!(!super::super::requires_approval(name, dry));
            assert!(super::super::permission(name, dry) == Permission::Read);
        }
        Ok(())
    }

    #[test]
    fn dialog_selections_are_bounded_to_the_current_workspace() -> Result<()> {
        let project = tempfile::tempdir()?;
        let profile = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let files = WorkspaceFiles::open(store.register_workspace(project.path())?)?;
        let path = project.path().join("sample.txt");
        std::fs::write(&path, "fixture")?;
        let request = json!({"action":"open"});
        let selected =
            validate_dialog(&files, &request, &json!({"canceled":false,"paths":[path]}))?;
        assert_eq!(selected["paths"], json!(["sample.txt"]));
        assert!(
            validate_dialog(
                &files,
                &request,
                &json!({"canceled":false,"paths":[profile.path().join("outside.txt")]})
            )
            .is_err()
        );
        assert!(
            dialog_payload(&files, &json!({"action":"open","initial_directory":".."})).is_err()
        );
        let decision = validate_dialog(
            &files,
            &json!({"action":"save"}),
            &json!({"canceled":false,"path":project.path().join("new.txt")}),
        )?;
        assert_eq!(decision["written"], false);
        assert!(!project.path().join("new.txt").exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn picker_alias_preserves_the_root_check_for_existing_and_new_files() -> Result<()> {
        let project = tempfile::tempdir()?;
        let other = tempfile::tempdir()?;
        let store = Store::open(other.path())?;
        let files = WorkspaceFiles::open(store.register_workspace(project.path())?)?;
        let alias = other.path().join("picker-root");
        std::os::unix::fs::symlink(project.path(), &alias)?;
        std::fs::write(project.path().join("sample.txt"), "fixture")?;
        std::fs::write(other.path().join("outside.txt"), "outside")?;
        assert_eq!(
            selection(&files, &json!(alias.join("sample.txt")), false)?,
            Path::new("sample.txt")
        );
        assert_eq!(
            selection(&files, &json!(alias.join("new.txt")), true)?
                .file_name()
                .unwrap(),
            "new.txt"
        );
        assert!(selection(&files, &json!(alias.join("../outside.txt")), true).is_err());
        assert!(selection(&files, &json!(alias.join(".env")), true).is_err());
        std::os::unix::fs::symlink(other.path(), project.path().join("outside"))?;
        for save in [false, true] {
            assert!(selection(&files, &json!(alias.join("outside/outside.txt")), save).is_err());
        }
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn dry_runs_validate_scoped_files_without_dispatching_windows_actions() -> Result<()> {
        let project = tempfile::tempdir()?;
        let profile = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let files = WorkspaceFiles::open(store.register_workspace(project.path())?)?;
        let host = super::super::McpHost::new(files, store, "desktop-mcp-http");
        std::fs::write(project.path().join("sample.wav"), sample())?;
        for (name, input) in [
            ("clipboard", json!({"action":"get_text","dry_run":true})),
            (
                "notification",
                json!({"title":"Preview","message":"Only a preview","dry_run":true}),
            ),
            ("file_dialog", json!({"action":"open","dry_run":true})),
            (
                "audio",
                json!({"action":"play","file_path":"sample.wav","dry_run":true}),
            ),
        ] {
            let args = input.as_object().unwrap().clone();
            let (scoped, policy) = host.admit(name, &args)?;
            let result = scoped.call(name, args, &policy)?;
            assert_eq!(result["dryRun"], true);
            assert_eq!(result["executed"], false);
            assert_eq!(result["approvalRequiredForExecution"], true);
            assert!(result.get("text").is_none());
            if name == "audio" {
                assert_eq!(result["audio"]["sampleRate"], 8000);
            }
        }
        Ok(())
    }
}
