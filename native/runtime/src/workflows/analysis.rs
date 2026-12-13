use super::*;
use crate::{files::WorkspaceFiles, git, store::workspace_registration};
use git2::{DiffOptions, Repository};
use std::time::Duration;

fn project(store: &Store, workspace: &str, path: &str) -> Result<WorkspaceFiles> {
    let mut w = workspace_registration(&*store.connection()?, workspace)?.workspace;
    let root = dunce::canonicalize(path)?;
    if !root.is_dir() || !root.starts_with(&w.real_root_path) {
        return Err(RuntimeError::Input(
            "Choose a project directory in the workspace".into(),
        ));
    }
    w.root_path = root.clone();
    w.real_root_path = root;
    WorkspaceFiles::open(w)
}

fn read_config(files: &WorkspaceFiles, path: &str) -> Result<Option<Vec<u8>>> {
    let relative = Path::new(path);
    match files.directory().symlink_metadata(relative) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
        Ok(m) if !m.is_file() || m.len() > MAX_XML => {
            return Err(RuntimeError::Input(
                "Invalid or oversized project configuration".into(),
            ));
        }
        _ => {}
    }
    let mut bytes = Vec::new();
    files
        .open_regular_file(relative)?
        .take(MAX_XML + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_XML {
        return Err(RuntimeError::Limit(
            "Project configuration is too large".into(),
        ));
    }
    Ok(Some(bytes))
}

fn base_commit(repo: &Repository, reference: &str) -> Result<git2::Oid> {
    if reference.starts_with('-') || reference.contains([':', '\n', '\r']) || reference.len() > 256
    {
        return Err(RuntimeError::Input("Choose a valid Git reference".into()));
    }
    repo.revparse_single(reference)
        .and_then(|v| v.peel_to_commit())
        .map(|v| v.id())
        .map_err(|_| RuntimeError::Input("Git reference does not resolve to a commit".into()))
}

pub(super) fn inspect(
    store: &Store,
    workspace: &str,
    template: &str,
    inputs: &BTreeMap<String, String>,
) -> Result<Value> {
    if template == "connection-check" {
        let name = inputs["connection"].as_str();
        if !matches!(
            name,
            "MCP Gateway"
                | "Secure Tunnel"
                | "Remote MCP"
                | "Local STDIO"
                | "tunnel"
                | "mcp"
                | "stdio"
                | "remote"
        ) {
            return Err(RuntimeError::Input("Choose a supported connection".into()));
        }
        return Ok(json!({"provider":name,"scope":"Local service status and read-only probe"}));
    }
    let path = inputs
        .get("projectPath")
        .or_else(|| inputs.get("repoPath"))
        .ok_or(RuntimeError::Unavailable)?;
    let files = project(store, workspace, path)?;
    let has_git = files.directory().symlink_metadata(".git").is_ok();
    let mut configs = vec![
        "package.json",
        "Cargo.toml",
        "pyproject.toml",
        "go.mod",
        "pnpm-lock.yaml",
        "package-lock.json",
        "Cargo.lock",
    ];
    let release = if let Some(version) = inputs.get("targetVersion") {
        if !valid_version(version) {
            return Err(RuntimeError::Input(
                "Enter a semantic version, for example 1.2.3".into(),
            ));
        }
        Some(format!(
            "apps/desktop/src/renderer/features/release-notes/v{version}.json"
        ))
    } else {
        None
    };
    if let Some(file) = &release {
        configs.extend([
            file.as_str(),
            "apps/desktop/package.json",
            "native/runtime/Cargo.toml",
            "native/desktop/Cargo.toml",
        ]);
    }
    let mut hashes = BTreeMap::new();
    for file in configs {
        if let Some(bytes) = read_config(&files, file)? {
            hashes.insert(file, hex::encode(Sha256::digest(bytes)));
        }
    }
    let project_types: Vec<_> = [
        ("package.json", "Node.js"),
        ("Cargo.toml", "Rust"),
        ("pyproject.toml", "Python"),
        ("go.mod", "Go"),
    ]
    .into_iter()
    .filter_map(|(file, kind)| hashes.contains_key(file).then_some(kind))
    .collect();
    let mut facts = json!({"configurations":hashes,"git":has_git,"projectTypes":project_types});
    if has_git {
        let state = git::source_state(&files)?;
        facts["commit"] = json!(state.commit);
        facts["sourceDigest"] = json!(state.digest);
        if let Some(base) = inputs.get("baseRef") {
            facts["baseCommit"] = json!(base_commit(&git::repository(&files)?, base)?.to_string());
        }
    } else if template == "code-review" {
        return Err(RuntimeError::Input("Select a Git repository".into()));
    }
    Ok(facts)
}

// Do not infer a test or a build from the gate label, shell snippets or script names in a manifest.
fn check_kind(operation: &str) -> &'static str {
    let Ok(value) = serde_json::from_str::<Value>(operation) else {
        return "other";
    };
    let Some(program) = value["executable"].as_str() else {
        return "other";
    };
    let program = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let program = program
        .strip_suffix(".exe")
        .or_else(|| program.strip_suffix(".cmd"))
        .unwrap_or(&program);
    let first = value["args"][0].as_str().unwrap_or_default();
    let action = match (program, first) {
        ("pnpm" | "npm" | "yarn" | "bun", "run") => value["args"][1].as_str().unwrap_or_default(),
        ("cargo" | "dotnet" | "go" | "pnpm" | "npm" | "yarn" | "bun", arg) => arg,
        ("pytest" | "jest", _) | ("vitest", "run") => "test",
        _ => return "other",
    };
    match action {
        "test" | "tests" => "tests",
        "build" => "build",
        _ => "other",
    }
}

pub(super) fn evidence(
    store: &Store,
    workspace: &str,
    facts: &Value,
    focus: &str,
) -> Result<(Vec<Value>, bool, bool)> {
    let (Some(commit), Some(digest)) = (facts["commit"].as_str(), facts["sourceDigest"].as_str())
    else {
        return Ok((Vec::new(), false, false));
    };
    let db = store.connection()?;
    let mut stmt=db.prepare("SELECT gate_id,state,exit_code,updated_at,operation_json,id,source_commit,source_digest
        FROM native_engineering_jobs WHERE workspace_id=?1
        ORDER BY (source_commit IS ?2 AND source_digest=?3) DESC, updated_at DESC, id DESC LIMIT 501")?;
    let mut rows = stmt.query(rusqlite::params![workspace, commit, digest])?;
    let mut checks = Vec::new();
    let mut stale = false;
    let mut truncated = false;
    let mut count = 0;
    while let Some(row) = rows.next()? {
        count += 1;
        if count > 500 {
            truncated = true;
            break;
        }
        let kind = check_kind(&row.get::<_, String>(4)?);
        if focus != "general" && kind != focus {
            continue;
        }
        if row.get::<_, Option<String>>(6)?.as_deref() != Some(commit)
            || row.get::<_, String>(7)? != digest
        {
            stale = true;
            continue;
        }
        if checks.len() >= 50 {
            truncated = true;
            break;
        }
        checks.push(
            json!({"gate":row.get::<_,String>(0)?,"state":row.get::<_,String>(1)?,
            "exitCode":row.get::<_,Option<i64>>(2)?,"updatedAt":row.get::<_,String>(3)?,
            "jobId":row.get::<_,String>(5)?,"kind":kind}),
        );
    }
    Ok((checks, stale, truncated))
}

pub(super) fn execute(store: &Store, draft: &Value) -> Result<Value> {
    let inputs = &draft["inputs"];
    let workspace = draft["workspaceId"]
        .as_str()
        .ok_or(RuntimeError::Unavailable)?;
    let path = inputs["projectPath"]
        .as_str()
        .or_else(|| inputs["repoPath"].as_str())
        .ok_or(RuntimeError::Unavailable)?;
    let files = project(store, workspace, path)?;
    let facts = &draft["sources"];
    let mut result = facts.clone();
    if facts["git"] == true {
        let status = git::status(&files)?;
        result["changedFiles"] = json!(status.entries.len());
        result["changes"] = json!(status.entries.iter().take(100).collect::<Vec<_>>());
        result["changesTruncated"] = json!(status.entries.len() > 100 || status.truncated);
    }
    if draft["templateId"] == "code-review" {
        let repo = git::repository(&files)?;
        let base = base_commit(&repo, inputs["baseRef"].as_str().unwrap_or_default())?;
        let tree = repo
            .find_commit(base)
            .and_then(|v| v.tree())
            .map_err(|_| RuntimeError::Unavailable)?;
        let mut opts = DiffOptions::new();
        opts.include_untracked(true)
            .recurse_untracked_dirs(true)
            .show_untracked_content(true);
        let mut diff = repo
            .diff_tree_to_workdir_with_index(Some(&tree), Some(&mut opts))
            .map_err(|_| RuntimeError::Input("Cannot compare the working tree".into()))?;
        diff.find_similar(None)
            .map_err(|_| RuntimeError::Unavailable)?;
        let mut findings = Vec::new();
        let mut binary = Vec::new();
        let mut inspected = 0;
        let mut truncated = false;
        let count = diff.deltas().len();
        let printed = diff.print(git2::DiffFormat::Patch, |delta, _, line| {
            let path = delta.new_file().path().unwrap_or(Path::new("?"));
            inspected += line.content().len();
            if inspected > 4 * 1024 * 1024 || findings.len() + binary.len() >= 200 {
                truncated = true;
                return false;
            }
            if line.origin() == 'B' {
                binary.push(path.to_string_lossy().to_string());
            }
            if line.origin() == '+' {
                let text = String::from_utf8_lossy(line.content());
                let text = text.trim_end_matches(['\r', '\n']);
                let issue = if ["<<<<<<< ", "=======", ">>>>>>> "]
                    .iter()
                    .any(|s| text.starts_with(s))
                {
                    Some("Possible unresolved merge marker")
                } else if text.ends_with([' ', '\t']) {
                    Some("Trailing whitespace")
                } else {
                    None
                };
                if let Some(reason) = issue {
                    findings.push(json!({"path":path,"line":line.new_lineno(),"reason":reason}));
                }
            }
            true
        });
        if printed.is_err() && !truncated {
            return Err(RuntimeError::Input("Could not inspect the Git diff".into()));
        }
        result["summary"] = json!(format!(
            "Compared {count} files against {base}. Found {} merge marker or whitespace issues.",
            findings.len()
        ));
        result["scope"] = json!(
            "Base commit to working tree including index, unstaged and untracked files. Local rules only."
        );
        result["findings"] = json!(findings);
        result["binaryFiles"] = json!(binary);
        result["truncated"] = json!(truncated);
        return Ok(result);
    }
    let focus = inputs["focus"].as_str().unwrap_or("general");
    let (checks, stale, truncated) = evidence(store, workspace, facts, focus)?;
    result["checksTruncated"] = json!(truncated);
    result["excludedOutdatedEvidence"] = json!(stale);
    result["engineeringChecks"] = json!(checks);
    result["evidenceSource"] =
        json!("Local engineering jobs matching the exact commit and working tree");
    if let Some(version) = inputs["targetVersion"].as_str() {
        let mut missing = Vec::new();
        if facts["commit"].is_null() {
            missing.push("No Git commit")
        }
        if result["changedFiles"] != 0 {
            missing.push("Working tree is dirty or unavailable")
        }
        for name in ["package.json", "apps/desktop/package.json"] {
            let manifest =
                read_config(&files, name)?.and_then(|b| serde_json::from_slice::<Value>(&b).ok());
            if !manifest.is_some_and(|m| m["version"] == version) {
                missing.push(name);
            }
        }
        for (path, name) in [
            ("native/runtime/Cargo.toml", "lnwjud-runtime"),
            ("native/desktop/Cargo.toml", "lnwjud-desktop"),
        ] {
            let expected = format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\n");
            if !read_config(&files, path)?.is_some_and(|b| {
                String::from_utf8_lossy(&b)
                    .replace("\r\n", "\n")
                    .starts_with(&expected)
            }) {
                missing.push(path);
            }
        }
        if truncated {
            missing.push("Only a subset of local checks could be reviewed")
        }
        let notes = format!("apps/desktop/src/renderer/features/release-notes/v{version}.json");
        let notes =
            read_config(&files, &notes)?.and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        if !notes.is_some_and(|v| {
            v["version"] == version
                && v["entries"].as_object().is_some_and(|e| {
                    !e.is_empty()
                        && e.values().all(|item| {
                            ["th", "en"].iter().all(|lang| {
                                ["title", "description"].iter().all(|k| {
                                    item[lang][k].as_str().is_some_and(|s| !s.trim().is_empty())
                                })
                            })
                        })
                })
        }) {
            missing.push("Matching Thai and English release notes");
        }
        if checks.is_empty() {
            missing.push("Local checks for this source")
        }
        if checks
            .iter()
            .any(|c| c["state"] != "completed" || c["exitCode"] != 0)
        {
            missing.push("Unsuccessful or unfinished local checks")
        }
        missing.extend(["Hosted CI not verified", "Package hashes not verified"]);
        result["summary"] = json!(format!(
            "Release {version} readiness is unconfirmed. {} checks need attention.",
            missing.len()
        ));
        result["unverified"] = json!(missing);
    } else {
        result["focus"] = json!(focus);
        let status = if checks.is_empty() {
            if stale { "outdated" } else { "unverified" }
        } else if checks
            .iter()
            .any(|c| c["state"] == "failed" || c["exitCode"].as_i64().is_some_and(|code| code != 0))
        {
            "failed"
        } else if truncated
            || checks
                .iter()
                .any(|c| c["state"] != "completed" || c["exitCode"] != 0)
        {
            "incomplete"
        } else {
            "observed_success"
        };
        result["evidenceStatus"] = json!(status);
        result["summary"] = json!(format!(
            "Project inspected ({focus}). {} matching local checks. Evidence: {status}. No scripts ran.",
            checks.len()
        ));
    }
    Ok(result)
}

pub(super) async fn connection(
    store: &std::sync::Arc<Store>,
    draft: &Value,
    c: runs::Connections,
) -> Result<Value> {
    let name = draft["inputs"]["connection"].as_str().unwrap_or_default();
    let mut result = json!({"connection":name,"toolCall":"unverified"});
    match name {
        "Local STDIO" | "stdio" => {
            let id = draft["workspaceId"].as_str().unwrap_or_default();
            let root = workspace_root(store, id)?;
            result["scope"] = json!(
                "Local STDIO protocol self-test only. External client connection not observed."
            );
            if crate::profile_ipc::require_stdio_workspace_allowed(store, &root).is_err() {
                result["summary"] = json!("Project is outside STDIO scope.");
                result["authorization"] = json!("denied");
            } else {
                result["authorization"] = json!("allowed");
                let workspace = workspace_registration(&*store.connection()?, id)?.workspace;
                probes::record(
                    &mut result,
                    probes::stdio(WorkspaceFiles::open(workspace)?, store.clone()).await,
                    "Local STDIO",
                );
            }
        }
        "Secure Tunnel" | "tunnel" => {
            result["summary"] = json!(format!(
                "Local tunnel provider: {}. Endpoint not probed.",
                c.tunnel.as_deref().unwrap_or("stopped")
            ));
        }
        "Remote MCP" | "remote" => {
            let status = tokio::time::timeout(
                Duration::from_secs(3),
                c.remote.status(store, c.local.map(|v| v.0)),
            )
            .await
            .map_err(|_| RuntimeError::Conflict("Remote status check timed out".into()))??;
            result["summary"] = json!(format!("Remote MCP provider state: {}", status["state"]));
            result["oauthConnected"] = status["oauthConnected"].clone();
        }
        _ => {
            let Some((url, token)) = c.local else {
                result["summary"] = json!("MCP Gateway is stopped. No service was started.");
                return Ok(result);
            };
            probes::record(
                &mut result,
                probes::gateway(&url, &token).await,
                "MCP Gateway",
            );
        }
    }
    Ok(result)
}
