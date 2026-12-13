use super::*;
use crate::store::Store;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::fs;

#[test]
fn non_repository_is_normal_only_for_the_desktop() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let root = tempfile::tempdir()?;
    let store = Store::open(profile.path())?;
    let files = WorkspaceFiles::open(store.register_workspace(root.path())?)?;
    assert!(matches!(
        desktop_summary(&files),
        Err(RuntimeError::NotFound(_))
    ));
    let result = desktop_project_summary(&files)?;
    assert_eq!(result["isRepo"], false);
    assert_eq!(result["changedFiles"], 0);
    assert_eq!(result["entries"], serde_json::json!([]));
    Ok(())
}

#[test]
fn desktop_previews_untracked_text_and_bounds_input() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let root = tempfile::tempdir()?;
    let store = Store::open(profile.path())?;
    let files = WorkspaceFiles::open(store.register_workspace(root.path())?)?;
    Repository::init(root.path()).map_err(map_git_error)?;
    let path = PathBuf::from("ข้อมูล.txt");
    fs::write(root.path().join(&path), "ทดสอบ\n")?;
    let result = desktop_diff(&files, path.clone(), false)?;
    assert_eq!(result["newContent"], "ทดสอบ\n");
    assert!(result.get("oldContent").is_none());
    fs::remove_file(root.path().join(&path))?;
    assert!(matches!(
        desktop_diff(&files, path, false),
        Err(RuntimeError::NotFound(_))
    ));
    assert!(desktop_diff(&files, "../other.png".into(), false).is_err());
    fs::write(root.path().join(".gitignore"), "hidden.png\n")?;
    fs::write(root.path().join("hidden.png"), b"\x89PNG\r\n\x1a\nprivate")?;
    assert!(desktop_diff(&files, "hidden.png".into(), false).is_err());
    fs::write(root.path().join("huge.png"), vec![0; MAX_BYTES + 1])?;
    let large = desktop_diff(&files, "huge.png".into(), false)?;
    assert_eq!(large["imagePreviewError"], "too_large");
    assert!(large.get("newImage").is_none());
    Ok(())
}

#[test]
fn desktop_image_diff_compares_head_index_and_worktree() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let root = tempfile::tempdir()?;
    let store = Store::open(profile.path())?;
    let files = WorkspaceFiles::open(store.register_workspace(root.path())?)?;
    let repo = Repository::init(root.path()).map_err(map_git_error)?;
    let path = PathBuf::from("test.PNG");
    let old = b"\x89PNG\r\n\x1a\n\x00head";
    let index_bytes = b"\x89PNG\r\n\x1a\n\x00index";
    let new = b"\x89PNG\r\n\x1a\n\x00work";
    let mut index = repo.index().map_err(map_git_error)?;
    let mut stage = |content: &[u8]| -> Result<git2::Oid> {
        fs::write(root.path().join(&path), content)?;
        index.add_path(&path).map_err(map_git_error)?;
        index.write().map_err(map_git_error)?;
        index.write_tree().map_err(map_git_error)
    };
    let tree = repo.find_tree(stage(old)?).map_err(map_git_error)?;
    let who = git2::Signature::now("Fixture", "fixture@example.invalid").map_err(map_git_error)?;
    repo.commit(Some("HEAD"), &who, &who, "initial", &tree, &[])
        .map_err(map_git_error)?;
    stage(index_bytes)?;
    fs::write(root.path().join(&path), new)?;
    for (staged, from, to) in [
        (true, old.as_slice(), index_bytes.as_slice()),
        (false, index_bytes.as_slice(), new.as_slice()),
    ] {
        let result = desktop_diff(&files, path.clone(), staged)?;
        for (field, data) in [("oldImage", from), ("newImage", to)] {
            assert_eq!(result[field]["mimeType"], "image/png");
            assert_eq!(result[field]["dataBase64"], STANDARD.encode(data));
            assert_eq!(result[field]["byteLength"], data.len());
        }
    }
    fs::remove_file(root.path().join(&path))?;
    let deleted = desktop_diff(&files, path, false)?;
    assert!(deleted.get("oldImage").is_some() && deleted.get("newImage").is_none());
    Ok(())
}
