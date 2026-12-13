use std::{fs, path::Path};

use super::*;
use crate::{audit, files::WorkspaceFiles, mcp::set_tool_availability, store::Store};

fn host(profile: &Path, root: &Path) -> Result<McpHost> {
    let store = Store::open(profile)?;
    let workspace = store.register_workspace(root)?;
    Ok(McpHost::new(
        WorkspaceFiles::open(workspace)?,
        store,
        "desktop-mcp-http",
    ))
}

fn call(host: &McpHost, name: &str, mut input: Value) -> Result<Value> {
    if input["workspaceId"].is_null() {
        input["workspaceId"] = json!(host.files.workspace().id);
    }
    let args = input.as_object().unwrap().clone();
    let (scoped, policy) = host.admit(name, &args)?;
    scoped.call(name, args, &policy)
}

#[test]
fn project_roles_and_search_use_guarded_reads() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let project = tempfile::tempdir()?;
    let folder = project.path();
    fs::create_dir(folder.join("api"))?;
    fs::create_dir(folder.join("components"))?;
    fs::write(folder.join("package.json"), r#"{"name":"demo"}"#)?;
    fs::write(
        folder.join("api").join("greet.ts"),
        "export function greet() {}",
    )?;
    fs::write(
        folder.join("components").join("Button.tsx"),
        "export const Button = 'greet';",
    )?;
    let host = host(profile.path(), folder)?;
    let project = call(&host, "project_snapshot", json!({}))?;
    assert_eq!(project["project"]["kind"], "node");
    assert_eq!(project["index"]["indexed"], false);
    for (name, expected) in [
        ("backend_context", "greet.ts"),
        ("frontend_context", "Button.tsx"),
    ] {
        let output = call(&host, name, json!({"query":"greet"}))?;
        let files = rows(&output["files"]);
        assert_eq!(files.len(), 1, "{output}");
        assert!(files[0].as_str().unwrap().ends_with(expected));
    }
    let results = call(&host, "search_all", json!({"query":"greet"}))?;
    assert_eq!(rows(&results["matches"]).len(), 2);
    assert_eq!(rows(&results["files"]).len(), 1);
    assert!(call(&host, "path_context", json!({"executable":"../wrong"})).is_err());
    assert!(call(&host, "debug_context", json!({"workspaceId":"other"})).is_err());
    assert!(call(&host, "dev_context", json!({"limit":101})).is_err());
    set_tool_availability(&host.store, "search_text", Some(false))?;
    for name in [
        "search_all",
        "debug_context",
        "dev_context",
        "frontend_context",
    ] {
        let error = call(&host, name, json!({"query":"greet"})).unwrap_err();
        assert_eq!(error.code(), "PERMISSION_DENIED", "{name}");
    }
    Ok(())
}

#[test]
fn reports_preserve_missing_coverage_and_respect_disabled_read_file() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let project = tempfile::tempdir()?;
    let host = host(profile.path(), project.path())?;
    assert_eq!(
        call(&host, "coverage_context", json!({}))?["status"],
        "no_report"
    );
    fs::write(
        project.path().join("lcov.info"),
        "SF:api.ts\nLF:10\nLH:8\nend_of_record\n",
    )?;
    assert_eq!(
        call(&host, "coverage_context", json!({}))?["metrics"]["lines"]["missed"],
        2
    );
    assert!(call(&host, "coverage_context", json!({"path":"../outside.json"})).is_err());
    set_tool_availability(&host.store, "read_file", Some(false))?;
    assert_eq!(
        call(&host, "coverage_context", json!({}))
            .unwrap_err()
            .code(),
        "PERMISSION_DENIED"
    );
    Ok(())
}

#[test]
fn test_outcomes_follow_process_exit_and_are_scoped_to_activity() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let project = tempfile::tempdir()?;
    let host = host(profile.path(), project.path())?;
    let id = &host.files.workspace().id;
    for code in [0, 3] {
        let call_id = uuid::Uuid::new_v4().to_string();
        let activity = host
            .store
            .activity
            .begin(id, "project_test", &call_id, host.session_id());
        let observation = audit::begin(
            &host.store,
            id,
            "project_test",
            &call_id,
            None,
            &Map::new(),
            host.session_id(),
            host.transport,
        )?;
        audit::finish(
            &host.store,
            &observation,
            id,
            "project_test",
            &call_id,
            None,
            &Ok(json!({"exitCode":code,"timedOut":false,"stdout":"do not return logs"})),
        )?;
        activity.finish("SUCCESS");
    }
    let history = call(&host, "test_history", json!({}))?;
    assert_eq!(rows(&history["runs"]).len(), 2);
    assert!(!history.to_string().contains("do not return logs"));
    let failed = call(&host, "test_failures", json!({}))?;
    assert_eq!(rows(&failed["runs"]).len(), 1);
    assert_eq!(failed["runs"][0]["exitCode"], 3);
    let report = call(&host, "regression_report", json!({}))?;
    assert_eq!(report["regressions"][0]["action"], "project_test");
    set_tool_availability(&host.store, "live_logs_query", Some(false))?;
    assert_eq!(
        call(&host, "test_history", json!({})).unwrap_err().code(),
        "PERMISSION_DENIED"
    );
    Ok(())
}

#[test]
fn changed_symbols_searches_beyond_the_default_file_window()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let profile = tempfile::tempdir()?;
    let project = tempfile::tempdir()?;
    let root = project.path();
    let _repo = git2::Repository::init(root)?;
    for i in 0..35 {
        fs::write(root.join(format!("note-{i}.txt")), "unrelated\n")?;
    }
    fs::write(root.join("type.ts"), "export interface Receipt608 {}\n")?;
    let host = host(profile.path(), root)?;
    let search = |args| call(&host, "changed_symbols", args);
    let large = search(json!({"query":"Receipt608","limit":100}))?;
    assert_eq!(large["symbols"][0]["name"], "Receipt608", "{large}");
    assert_eq!(large["truncated"], false);
    let first = search(json!({"query":"Receipt608"}))?;
    assert_eq!(first["truncated"], true);
    assert_eq!(first["nextFileOffset"], 24);
    let second = search(json!({"query":"Receipt608","fileOffset":first["nextFileOffset"]}))?;
    assert_eq!(second["symbols"], large["symbols"]);
    assert!(second["nextFileOffset"].is_null());
    assert!(search(json!({"fileOffset":999999})).is_err());
    Ok(())
}

#[test]
fn staged_and_working_changes_keep_distinct_declarations()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let profile = tempfile::tempdir()?;
    let project = tempfile::tempdir()?;
    let root = project.path();
    let repo = git2::Repository::init(root)?;
    let filename = Path::new("api.ts");
    fs::write(root.join(filename), "export const Original = 1;\n")?;
    let mut index = repo.index()?;
    index.add_path(filename)?;
    index.write()?;
    let tree = repo.find_tree(index.write_tree()?)?;
    let author = git2::Signature::now("Fixture", "fixture@example.invalid")?;
    repo.commit(Some("HEAD"), &author, &author, "Baseline", &tree, &[])?;
    fs::write(root.join(filename), "export const Staged = 2;\n")?;
    index.add_path(filename)?;
    index.write()?;
    fs::write(root.join(filename), "export const Current = 3;\n")?;
    fs::write(root.join("extra.rs"), "pub fn fresh() {}\n")?;
    let host = host(profile.path(), root)?;
    let git = call(&host, "git_context", json!({}))?;
    assert!(
        git["staged"]["patch"]
            .as_str()
            .unwrap()
            .contains("+export const Staged")
    );
    assert!(
        git["unstaged"]["patch"]
            .as_str()
            .unwrap()
            .contains("+export const Current")
    );
    let symbols = call(&host, "changed_symbols", json!({}))?;
    for (name, source) in [
        ("Staged", "staged"),
        ("Current", "unstaged"),
        ("fresh", "untracked"),
    ] {
        assert!(
            rows(&symbols["symbols"])
                .iter()
                .any(|s| s["name"] == name && s["source"] == source),
            "{symbols}"
        );
    }
    let review = call(&host, "review_context", json!({"query":"api.ts"}))?;
    assert_eq!(
        review["targets"][0]["checks"][0],
        "compare_staged_and_unstaged"
    );
    let missing = call(&host, "change_context", json!({"query":"api.ts"}))?;
    assert_eq!(missing["changes"][0]["indexed"], false);
    set_tool_availability(&host.store, "git_diff", Some(false))?;
    assert_eq!(
        call(&host, "changed_symbols", json!({}))
            .unwrap_err()
            .code(),
        "PERMISSION_DENIED"
    );
    Ok(())
}
