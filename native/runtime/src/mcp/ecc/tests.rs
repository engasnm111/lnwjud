use super::*;
use crate::{files::WorkspaceFiles, store::Store};
use std::{fs, sync::Arc};

#[test]
fn pinned_documents_are_data_and_vault_is_actor_scoped() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let project = tempfile::tempdir()?;
    let root = project.path().join("vendor/ecc");
    fs::create_dir_all(root.join("skills/demo"))?;
    fs::write(
        root.join("package.json"),
        r#"{"name":"ecc-universal","version":"2.2.1"}"#,
    )?;
    let doc = root.join("skills/demo/SKILL.md");
    fs::write(&doc, "# Demo\nA local review\n")?;
    let store = Arc::new(Store::open(profile.path())?);
    let ws = store.register_workspace(project.path())?;
    let host = McpHost::new(
        WorkspaceFiles::open(ws.clone())?,
        store.clone(),
        "desktop-mcp-http",
    );
    assert!(
        !host
            .visible_tools()
            .iter()
            .any(|t| t.name.starts_with("ecc_"))
    );
    assert!(matches!(
        super::super::set_tool_availability(&store, "ecc_status", Some(true)),
        Err(RuntimeError::Denied(_))
    ));
    assert!(
        !host
            .visible_tools()
            .iter()
            .any(|t| t.name.starts_with("ecc_"))
    );
    crate::store::write_setting(&*store.connection()?, "ecc_enabled", "true")?;
    super::super::set_tool_availability(&store, "ecc_status", Some(false))?;
    assert!(
        !host
            .visible_tools()
            .iter()
            .any(|tool| tool.name == "ecc_status")
    );
    super::super::set_tool_availability(&store, "ecc_status", Some(true))?;
    assert_eq!(
        host.visible_tools()
            .iter()
            .filter(|t| t.name.starts_with("ecc_"))
            .count(),
        9
    );
    let call = |h: &McpHost, name: &str, args: Value| -> Result<Value> {
        let input = args.as_object().cloned().ok_or(RuntimeError::Unavailable)?;
        let (scoped, policy) = h.admit(name, &input)?;
        scoped.call(name, input, &policy)
    };
    let check = call(&host, "ecc_status", json!({"sourcePath":"vendor/ecc"}))?;
    let pin = check["packageFingerprint"].clone();
    assert!(pin.is_string());
    let configured = call(
        &host,
        "ecc_configure",
        json!({"enabled":true,"sourcePath":"vendor/ecc","packageFingerprint":pin}),
    )?;
    assert_eq!(configured["ready"], true);
    let inventory = call(&host, "ecc_catalog", json!({"kind":"skill","query":"demo"}))?;
    let target = json!({"id":inventory["artifacts"][0]["id"]});
    let content = call(&host, "ecc_load", target.clone())?;
    assert_eq!(content["autoExecuted"], false);
    assert!(
        content["content"]
            .as_str()
            .is_some_and(|s| s.contains("A local review"))
    );
    let note = call(
        &host,
        "ecc_memory_save",
        json!({"title":"Review","body":"A private fixture note","kind":"note"}),
    )?;
    let read = json!({"id":note["id"]});
    assert_eq!(
        call(&host, "ecc_memory_read", read.clone())?["body"],
        "A private fixture note"
    );
    assert_eq!(
        call(&host, "ecc_memory_search", json!({"query":"fixture"}))?["total"],
        1
    );
    assert_eq!(
        call(&host, "ecc_memory_doctor", json!({}))?["healthy"],
        true
    );
    let plaintext: i64 = store.connection()?.query_row(
        "SELECT count(*) FROM settings WHERE instr(value,'A private fixture note')>0",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(plaintext, 0);
    let other = McpHost::new(WorkspaceFiles::open(ws)?, store.clone(), "other-client");
    assert!(call(&other, "ecc_memory_read", read).is_err());
    fs::write(&doc, "# Replaced\n")?;
    assert!(call(&host, "ecc_load", target).is_err());
    assert_eq!(
        call(&host, "ecc_security_scan", json!({}))?["autoExecuted"],
        false
    );
    call(&host, "ecc_configure", json!({"enabled":false}))?;
    assert!(call(&host, "ecc_catalog", json!({})).is_err());
    Ok(())
}
