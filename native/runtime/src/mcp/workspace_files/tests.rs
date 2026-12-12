use std::{fs, io::Write};

use super::*;

struct Fixture {
    _profile: tempfile::TempDir,
    project: tempfile::TempDir,
    store: Store,
    files: WorkspaceFiles,
}

impl Fixture {
    fn new() -> Result<Self> {
        let profile = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let store = Store::open(profile.path())?;
        let workspace = store.register_workspace(project.path())?;
        let files = WorkspaceFiles::open(workspace)?;
        Ok(Self {
            _profile: profile,
            project,
            store,
            files,
        })
    }

    fn call(&self, name: &str, args: Value, session: &str) -> Result<Value> {
        invoke(
            name,
            args.as_object().unwrap(),
            &self.files,
            &self.store,
            session,
        )
        .expect("known native workspace tool")
    }
}

#[test]
fn legacy_file_calls_preserve_text_binary_and_batch_contracts() -> Result<()> {
    let fixture = Fixture::new()?;
    let text = "ภาษาไทย\r\nnext";
    fs::write(fixture.project.path().join("notes.json"), text)?;
    fs::write(fixture.project.path().join("bytes.bin"), [0u8, 1, 2])?;
    let image = "R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";
    fs::write(
        fixture.project.path().join("one.gif"),
        STANDARD.decode(image).unwrap(),
    )?;
    fs::write(fixture.project.path().join("imposter.png"), b"plain text")?;

    let list = fixture.call("workspace_list", json!({}), "one")?;
    assert_eq!(list[0]["kind"], "project");
    assert_eq!(list[0]["id"], fixture.files.workspace().id);
    let info = fixture.call(
        "workspace_info",
        json!({"workspaceId": format!(" {} ", fixture.files.workspace().id)}),
        "one",
    )?;
    assert_eq!(info, list[0]);
    let content = fixture.call("read_file", json!({"path": "./notes.json"}), "one")?;
    assert_eq!(
        content,
        json!({
            "path": "notes.json", "content": text, "encoding": "utf8", "mimeType": "application/json",
            "startLine": 1, "endLine": 2, "byteLength": text.len(),
        })
    );
    let range = fixture.call(
        "read_file",
        json!({"path": "notes.json", "endLine": 1}),
        "one",
    )?;
    assert_eq!(range["content"], "ภาษาไทย\r\n");
    assert_eq!(range["mimeType"], "text/plain");
    assert!(range.get("byteLength").is_none());
    let image_read = fixture.call("read_file", json!({"path": "one.gif"}), "one")?;
    assert_eq!(image_read["content"], image);
    assert_eq!(image_read["mimeType"], "image/gif");
    assert_eq!(image_read["encoding"], "base64");
    assert_eq!(
        fixture
            .call("read_file", json!({"path": "imposter.png"}), "one")
            .unwrap_err()
            .code(),
        "BINARY_FILE",
    );
    let batch = fixture.call(
        "read_files",
        json!({"files": [{"path": "bytes.bin"}, {"path": "notes.json"}]}),
        "one",
    )?;
    assert_eq!(batch["files"][0]["content"], "AAEC");
    assert_eq!(batch["files"][0]["byteLength"], 3);
    let requests = json!({"files": [{"path": "notes.json"}, {"path": "missing.txt"}]});
    let partial = fixture.call("read_many_files", requests.clone(), "one")?;
    assert_eq!(partial["completeness"], "partial");
    assert_eq!(partial["files"][1]["error"]["code"], "FILE_NOT_FOUND");
    assert_eq!(
        fixture
            .call("read_files", requests, "one")
            .unwrap_err()
            .code(),
        "FILE_NOT_FOUND"
    );
    let catalog = tools();
    for (name, limit) in [("read_files", 20), ("read_many_files", 500)] {
        let schema = &catalog
            .iter()
            .find(|tool| tool.name == name)
            .unwrap()
            .input_schema;
        assert_eq!(schema["properties"]["files"]["maxItems"], limit);
    }
    Ok(())
}

#[test]
fn native_search_and_tree_filter_credentials_without_expanding_scope() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.project.path();
    fs::create_dir(root.join("src"))?;
    fs::write(root.join("src/.env"), "NEEDLE=fixture-private-value")?;
    fs::write(root.join("src/notes.txt"), "needle one")?;
    fs::write(
        root.join("src/settings.txt"),
        "client_secret = 'not-a-real-key-000'\nneedle",
    )?;
    assert_eq!(
        fixture.call(
            "search_text",
            json!({"path": "src", "query": "needle", "includeIgnored": true}),
            "one"
        )?,
        json!({"matches": [{"path":"notes.txt", "line":1, "text":"needle one"}], "truncated":false}),
    );
    let paths = fixture.call(
        "search_files",
        json!({"path": "src", "glob": "*.txt", "maxResults": 1}),
        "one",
    )?;
    assert_eq!(paths, json!({"paths":["notes.txt"], "truncated":true}));
    let tree = fixture.call(
        "workspace_tree",
        json!({"path": "src", "maxDepth": 1}),
        "one",
    )?;
    assert_eq!(tree["entries"].as_array().unwrap().len(), 2);
    for path in ["src/.env", "src/settings.txt"] {
        let error = fixture
            .call("read_file", json!({"path": path}), "one")
            .unwrap_err();
        assert_eq!(error.code(), "SECRET_ACCESS_DENIED");
    }
    assert_eq!(
        fixture
            .call("read_file", json!({"path": "../outside.txt"}), "one")
            .unwrap_err()
            .code(),
        "PATH_OUTSIDE_WORKSPACE",
    );
    assert_eq!(
        fixture
            .call(
                "search_text",
                json!({"workspaceId": "other-project", "query": "needle"}),
                "one"
            )
            .unwrap_err()
            .code(),
        "WORKSPACE_NOT_FOUND",
    );
    Ok(())
}

#[test]
fn large_pages_are_bounded_and_tokens_are_one_shot_within_a_session() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut stream = fs::File::create(fixture.project.path().join("large.txt"))?;
    stream.write_all(b"one\r\ntwo\r\nthree\r\n")?;
    for _ in 0..(MAX_READ_BYTES / 4096 + 1) {
        stream.write_all(&[b'x'; 4095])?;
        stream.write_all(b"\n")?;
    }
    drop(stream);
    let first = fixture.call(
        "read_file_page",
        json!({"path": "large.txt", "pageSize": 2, "responseTargetBytes": 3}),
        "one",
    )?;
    assert_eq!(first["content"], "one");
    assert_eq!(first["endLine"], 1);
    assert_eq!(first["hasMore"], true);
    let args = json!({"continuationToken": first["continuationToken"], "pageSize": 1});
    assert_eq!(
        fixture
            .call("read_file_page_continue", args.clone(), "other")
            .unwrap_err()
            .code(),
        "INVALID_INPUT",
    );
    let second = fixture.call("read_file_page_continue", args.clone(), "one")?;
    assert_eq!(second["content"], "two");
    assert_eq!(second["startLine"], 2);
    assert_eq!(
        fixture
            .call("read_file_page_continue", args, "one")
            .unwrap_err()
            .code(),
        "INVALID_INPUT",
    );
    assert_eq!(
        fixture
            .call("read_file", json!({"path": "large.txt"}), "one")
            .unwrap_err()
            .code(),
        "FILE_TOO_LARGE",
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn aliased_credential_files_are_protected_inside_the_workspace() -> Result<()> {
    let fixture = Fixture::new()?;
    fs::write(
        fixture.project.path().join(".env"),
        "SOME_NAME=fixture-value",
    )?;
    std::os::unix::fs::symlink(".env", fixture.project.path().join("ordinary.txt"))?;
    assert_eq!(
        fixture
            .call("read_file", json!({"path": "ordinary.txt"}), "one")
            .unwrap_err()
            .code(),
        "SECRET_ACCESS_DENIED",
    );
    Ok(())
}

#[test]
fn workspace_index_persists_observed_symbols_and_hashes() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.project.path();
    let workspace = json!({ "workspaceId": fixture.files.workspace().id });
    fs::create_dir(root.join("src"))?;
    let source = "import { read } from './store';\nexport function describe() { return read() }\n";
    fs::write(root.join("src/read.test.ts"), source)?;
    fs::write(root.join(".env"), b"PASSWORD=fixture-restricted")?;
    fs::write(
        root.join("package.json"),
        r#"{"name":"fixture","version":"1.0.0","scripts":{"test":"cargo test"}}"#,
    )?;
    let before = fixture.call("workspace_index_status", workspace.clone(), "one")?;
    assert_eq!(before["freshness"], "missing");
    assert_eq!(before["snapshot"], Value::Null);

    let snapshot = fixture.call("workspace_index", workspace.clone(), "one")?;
    let entries = snapshot["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 3);
    let module = entries
        .iter()
        .find(|entry| entry["relativePath"] == "src/read.test.ts")
        .unwrap();
    assert_eq!(module["symbols"], json!(["describe"]));
    assert_eq!(module["imports"], json!(["./store"]));
    assert_eq!(module["exports"], json!(["describe"]));
    assert_eq!(module["language"], "typescript");
    assert_eq!(module["isTest"], true);
    assert_eq!(module["contentHash"].as_str().unwrap().len(), 64);
    assert_eq!(module["gitBlobSha"].as_str().unwrap().len(), 40);
    let current = fixture.call("workspace_index_status", workspace.clone(), "one")?;
    assert_eq!(current["snapshot"], snapshot);
    assert_eq!(current["watcher"], Value::Null);
    assert_eq!(current["freshness"], "unverified");
    for name in ["symbol_search", "find_definition", "find_references"] {
        let found = fixture.call(
            name,
            json!({
                "workspaceId": fixture.files.workspace().id, "query": "describe", "limit": 1,
            }),
            "one",
        )?;
        assert_eq!(found["tool"], name);
        assert_eq!(found["indexed"], true);
        assert_eq!(found["matches"][0]["path"], "src/read.test.ts");
        assert_eq!(found["matches"][0]["symbols"], json!(["describe"]));
    }
    let store = Store::open(fixture._profile.path())?;
    let after = invoke(
        "workspace_index_status",
        workspace.as_object().unwrap(),
        &fixture.files,
        &store,
        "one",
    )
    .expect("index status is implemented")?;
    assert_eq!(after, current);
    Ok(())
}

#[test]
fn workspace_context_keeps_ranked_evidence_across_scoped_continuations() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.project.path();
    fs::create_dir(root.join("src"))?;
    fs::write(
        root.join("src/alpha.ts"),
        "export function alpha() { return 'needle'; }\r\n",
    )?;
    fs::write(
        root.join("src/beta.ts"),
        "export function beta() { return 'needle'; }\n",
    )?;
    fs::write(root.join("src/.env"), "KEY=needle")?;
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"1.0.0\"",
    )?;
    let id = &fixture.files.workspace().id;
    let initial = fixture.call(
        "workspace_context",
        json!({
            "workspaceId": id, "path": "src", "query": "needle", "pageSize": 1,
        }),
        "one",
    )?;
    assert_eq!(initial["totalMatches"], 2);
    assert_eq!(initial["matchedFiles"], 2);
    assert_eq!(initial["files"][0]["path"], "src/alpha.ts");
    assert_eq!(initial["files"][0]["symbols"], json!(["alpha"]));
    assert!(
        initial["files"][0]["snippets"][0]["text"]
            .as_str()
            .unwrap()
            .contains("needle")
    );
    let token = initial["continuationToken"].as_str().unwrap();
    assert_eq!(continuation_workspace(&fixture.store, "one", token)?, *id);
    assert!(continuation_workspace(&fixture.store, "other", token).is_err());
    let args = json!({"continuationToken": token});
    assert!(
        fixture
            .call("workspace_full_scan_continue", args.clone(), "one")
            .is_err()
    );
    let continued = fixture.call("workspace_context_continue", args.clone(), "one")?;
    assert_eq!(continued["files"][0]["path"], "src/beta.ts");
    assert_eq!(continued["hasMore"], false);
    assert!(
        fixture
            .call("workspace_context_continue", args, "one")
            .is_err()
    );

    let scan = fixture.call(
        "workspace_full_scan",
        json!({"workspaceId": id, "path":"src", "pageSize": 1}),
        "one",
    )?;
    assert_eq!(scan["files"][0]["path"], "src/alpha.ts");
    assert_eq!(scan["scannedFiles"], 2);
    let scan_next = fixture.call(
        "workspace_full_scan_continue",
        json!({"continuationToken": scan["continuationToken"]}),
        "one",
    )?;
    assert_eq!(scan_next["files"][0]["path"], "src/beta.ts");
    assert_eq!(scan_next["hasMore"], false);

    let snapshot = fixture.call("workspace_snapshot", json!({"workspaceId": id}), "one")?;
    assert_eq!(snapshot["workspace"]["id"], *id);
    assert_eq!(snapshot["project"]["project"]["kind"], "rust");
    assert_eq!(snapshot["project"]["git"]["repository"], false);
    assert_eq!(snapshot["completeness"], "partial");
    Ok(())
}

#[test]
fn openxml_workbook_tools_report_real_worksheet_values() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.project.path();
    write_workbook(&root.join("baseline.xlsx"), 7)?;
    write_workbook(&root.join("actual.xlsx"), 8)?;
    let workspace = &fixture.files.workspace().id;
    let inspected = fixture.call(
        "inspect_workbook",
        json!({"workspaceId": workspace, "file_path":"baseline.xlsx"}),
        "one",
    )?;
    assert_eq!(inspected["sheets"], json!(["First page"]));
    assert_eq!(inspected["sampleRange"], "A1:C8");
    assert_eq!(inspected["sample"][0][0], "Shared text");
    assert_eq!(inspected["sample"][0][1].as_f64(), Some(7.0));
    assert_eq!(inspected["sample"][0][2], true);
    let preview = fixture.call(
        "render_excel_preview",
        json!({"workspaceId": workspace, "path":"actual.xlsx"}),
        "one",
    )?;
    assert_eq!(preview["preview"]["values"][0][1].as_f64(), Some(8.0));
    let compared = fixture.call(
        "compare_workbook_layout",
        json!({"workspaceId": workspace, "baseline_path":"baseline.xlsx", "actual_path":"actual.xlsx"}), "one",
    )?;
    assert_eq!(compared["sheetNamesEqual"], true);
    assert_eq!(compared["sampledValuesEqual"], false);
    assert!(!tools().iter().any(|tool| tool.name == "inspect_workbook"));
    assert!(
        office_tools()
            .iter()
            .any(|tool| tool.name == "inspect_workbook")
    );
    Ok(())
}

fn write_workbook(path: &Path, sample: u8) -> Result<()> {
    use zip::{ZipWriter, write::SimpleFileOptions};

    let mut archive = ZipWriter::new(fs::File::create(path)?);
    let sheet = format!(
        r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1"><v>{sample}</v></c><c r="C1" t="b"><v>1</v></c></row></sheetData></worksheet>"#
    );
    for (name, xml) in [
        (
            "xl/workbook.xml",
            r#"<workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="First page" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        (
            "xl/sharedStrings.xml",
            r#"<sst><si><t>Shared text</t></si></sst>"#,
        ),
        ("xl/worksheets/sheet1.xml", sheet.as_str()),
    ] {
        archive
            .start_file(name, SimpleFileOptions::default())
            .map_err(|_| RuntimeError::Unavailable)?;
        archive.write_all(xml.as_bytes())?;
    }
    archive.finish().map_err(|_| RuntimeError::Unavailable)?;
    Ok(())
}
