use std::{fs, path::Path, sync::Arc};

use super::*;
use crate::{files::WorkspaceFiles, mcp::set_tool_availability, store::Store};

fn connection(store: &Arc<Store>, root: &Path) -> Result<McpHost> {
    let workspace = store.register_workspace(root)?;
    Ok(McpHost::new(
        WorkspaceFiles::open(workspace)?,
        store.clone(),
        "desktop-mcp-http",
    ))
}

fn call(host: &McpHost, name: &str, mut input: Value) -> Result<Value> {
    input["workspaceId"] = json!(host.files.workspace().id);
    let arguments = input.as_object().unwrap().clone();
    let (scoped, policy) = host.admit(name, &arguments)?;
    scoped.call(name, arguments, &policy)
}

const DOCUMENT: &str = "---\nname: demo\ndescription: Verify the workspace\n---\n# Demo skill\n";
const MANIFEST: &str =
    r#"{"name":"local","version":"1.0.0","skills":["collections/demo/SKILL.md"]}"#;

#[test]
fn workspace_discovery_requires_scope_and_documents_remain_inert() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let project = tempfile::tempdir()?;
    let folder = project.path().join(".agents/skills/demo");
    fs::create_dir_all(&folder)?;
    fs::write(folder.join("SKILL.md"), DOCUMENT)?;
    fs::write(folder.join("notes.md"), "Only local notes")?;
    let store = Arc::new(Store::open(profile.path())?);
    let host = connection(&store, project.path())?;
    let list = call(&host, "skills_list", json!({}))?;
    assert_eq!(list["skills"][0]["name"], "demo", "{list}");
    let id = &list["skills"][0]["id"];
    let matches = call(&host, "skill_match", json!({"query":"Verify"}))?;
    assert_eq!(&matches["matches"][0]["id"], id);
    let read = call(
        &host,
        "skills_read",
        json!({"skillId":id,"relativePath":"notes.md"}),
    )?;
    assert_eq!(read["content"], "Only local notes");
    assert_eq!(read["autoExecuted"], false);
    let load = call(&host, "skill_load", json!({"name":"$demo"}))?;
    assert_eq!(load["content"], "# Demo skill");
    assert_eq!(load["trusted"], false);
    assert!(
        call(
            &host,
            "skills_read",
            json!({"skillId":id,"relativePath":"../elsewhere.md"})
        )
        .is_err()
    );
    assert!(
        call(
            &host,
            "skills_read",
            json!({"skillId":id,"relativePath":"run.sh"})
        )
        .is_err()
    );
    set_tool_availability(&store, "skills_read", Some(false))?;
    assert_eq!(
        call(&host, "skill_load", json!({"name":"demo"}))
            .unwrap_err()
            .code(),
        "PERMISSION_DENIED"
    );
    set_tool_availability(&store, "read_file", Some(false))?;
    assert_eq!(
        call(&host, "skills_list", json!({})).unwrap_err().code(),
        "PERMISSION_DENIED"
    );
    Ok(())
}

#[test]
fn import_pins_metadata_only_and_never_fetches_external_documents() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let root = tempfile::tempdir()?;
    let store = Arc::new(Store::open(profile.path())?);
    let host = connection(&store, root.path())?;
    fs::create_dir(root.path().join("guide"))?;
    fs::write(root.path().join("guide/SKILL.md"), DOCUMENT)?;
    let request = json!({"sourcePath":"guide/SKILL.md"});
    let preview = call(
        &host,
        "skills_import",
        json!({"sourcePath":"guide/SKILL.md","dryRun":true}),
    )?;
    assert_eq!(preview["imported"], false);
    assert_eq!(call(&host, "skills_list", json!({}))?["returned"], 0);
    let imported = call(&host, "skills_import", request.clone())?;
    assert_eq!(imported["imported"], true);
    assert!(!imported.to_string().contains("# Demo skill"));
    assert_eq!(
        call(&host, "skills_list", json!({}))?["skills"][0]["source"],
        "imported"
    );
    fs::write(root.path().join("guide/SKILL.md"), "# Updated")?;
    assert_eq!(
        call(&host, "skills_read", json!({"skillId":"demo"}))
            .unwrap_err()
            .code(),
        "CONFLICT"
    );
    assert_eq!(
        call(&host, "skills_import", request).unwrap_err().code(),
        "CONFLICT"
    );
    for path in [
        "https://example.invalid/foo/SKILL.md",
        "../foo/SKILL.md",
        "/foo/SKILL.md",
        "folder/data.txt",
    ] {
        assert!(call(&host, "skills_import", json!({"sourcePath":path})).is_err());
    }
    Ok(())
}

#[test]
fn declarative_plugins_are_opt_in_scoped_and_fail_closed_after_changes() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let root = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let store = Arc::new(Store::open(profile.path())?);
    let host = connection(&store, root.path())?;
    let elsewhere = connection(&store, other.path())?;
    fs::create_dir_all(root.path().join("collections/demo"))?;
    let skill = root.path().join("collections/demo/SKILL.md");
    fs::write(&skill, DOCUMENT)?;
    let manifest = root.path().join("plugin.json");
    let mut bad: Value = serde_json::from_str(MANIFEST).unwrap();
    bad["command"] = json!("never execute");
    fs::write(&manifest, bad.to_string())?;
    let install = json!({"source":"plugin.json"});
    let toggle = json!({"name":"local"});
    assert!(call(&host, "plugin_install", install.clone()).is_err());
    fs::write(&manifest, MANIFEST)?;
    assert_eq!(
        call(&host, "plugin_install", install.clone())?["enabled"],
        false
    );
    assert!(call(&host, "plugin_install", install).is_err());
    assert_eq!(call(&host, "skills_list", json!({}))?["returned"], 0);
    assert_eq!(
        call(&host, "plugin_enable", toggle.clone())?["enabled"],
        true
    );
    assert_eq!(
        call(&host, "skills_list", json!({}))?["skills"][0]["source"],
        "plugin:local"
    );
    assert_eq!(
        call(&elsewhere, "plugin_list", json!({}))?["plugins"],
        json!([])
    );
    assert_eq!(
        call(&host, "plugin_disable", toggle.clone())?["enabled"],
        false
    );
    fs::write(&skill, "# Replaced")?;
    assert_eq!(
        call(&host, "plugin_enable", toggle.clone())
            .unwrap_err()
            .code(),
        "CONFLICT"
    );
    let removal = json!({"name":"local","userConfirmed":true});
    // Balanced permission alone cannot run a dangerous operation.
    assert_eq!(
        call(&host, "plugin_remove", removal.clone())
            .unwrap_err()
            .code(),
        "PERMISSION_DENIED"
    );
    write_setting(&*store.connection()?, "permission_profile", "full")?;
    assert!(call(&host, "plugin_remove", toggle).is_err());
    assert_eq!(call(&host, "plugin_remove", removal)?["removed"], true);
    assert!(skill.exists() && manifest.exists());
    Ok(())
}
