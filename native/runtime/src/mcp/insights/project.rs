use std::path::Path;

use serde_json::{Value, json};

use super::{Reader, Search, checked_limit, rows};
use crate::{Result, RuntimeError};

pub(super) fn snapshot(reader: &Reader<'_>) -> Result<Value> {
    let overview = reader.read("workspace_snapshot", json!({}))?;
    let index = reader.read("workspace_index_status", json!({}))?;
    let project = &overview["project"];
    Ok(json!({
        "project":project["project"], "git":project["git"], "tree":project["tree"],
        "observations":overview["observations"],
        "status":if project.is_null() { "partial" } else { "ready" },
        "index":{
            "indexed":index["indexed"], "freshness":index["freshness"], "generation":index["generation"],
            "indexedAt":index["snapshot"]["indexedAt"], "truncated":index["snapshot"]["truncated"],
            "entries":index["snapshot"]["entries"].as_array().map(Vec::len),
        }
    }))
}

pub(super) fn search(reader: &Reader<'_>, input: Search) -> Result<Value> {
    let limit = checked_limit(input.max_results, 500)?;
    let query = input.query.trim();
    if query.is_empty() || query.encode_utf16().count() > 32768 {
        return Err(RuntimeError::Input(
            "Supply a non-empty literal search query up to 32768 characters".into(),
        ));
    }
    let base =
        json!({"path":input.path, "glob":input.glob, "includeIgnored":input.include_ignored});
    let mut text_args = base.clone();
    text_args["maxResults"] = json!(limit);
    text_args["query"] = json!(query);
    let text = reader.read("search_text", text_args)?;
    let mut file_args = base;
    file_args["maxResults"] = json!(500);
    let paths = reader.read("search_files", file_args)?;
    let needle = query.to_lowercase();
    let mut files = rows(&paths["paths"])
        .iter()
        .filter_map(Value::as_str)
        .filter(|path| path.to_lowercase().contains(&needle));
    let selected: Vec<_> = files.by_ref().take(limit).collect();
    let file_cut = paths["truncated"] == true || files.next().is_some();
    Ok(json!({
        "query":query, "path":input.path, "glob":input.glob,
        "matches":text["matches"], "files":selected, "limitPerSource":limit,
        "truncated":file_cut || text["truncated"] == true,
        "sources":{"paths":{"truncated":file_cut, "examined":rows(&paths["paths"]).len()},
            "text":{"truncated":text["truncated"]}}
    }))
}

pub(super) fn context(
    reader: &Reader<'_>,
    name: &str,
    query: Option<&str>,
    limit: usize,
) -> Result<Value> {
    if matches!(name, "frontend_context" | "backend_context") {
        return role_context(reader, name, query, limit);
    }
    let text = if let Some(q) = query {
        reader.read("search_text", json!({"query":q,"maxResults":limit}))?
    } else {
        json!({"matches":[],"truncated":false})
    };
    if name == "debug_context" {
        let logs = reader.read("live_logs_query", json!({"phase":"completed","limit":100}))?;
        let processes = reader.read("process_list", json!({}))?;
        let failures: Vec<_> = rows(&logs["events"])
            .iter()
            .rev()
            .filter(|event| {
                event["resultCode"]
                    .as_str()
                    .is_some_and(|code| code != "SUCCESS")
            })
            .take(limit)
            .collect();
        // Returning process arguments or output could expose unrelated session data.
        let states: Vec<_> = rows(&processes)
            .iter()
            .take(limit)
            .map(|p| json!({"processId":p["processId"],"state":p["state"]}))
            .collect();
        return Ok(
            json!({"query":query, "matches":text["matches"],"searchTruncated":text["truncated"],
            "failedRequests":failures,"processes":states,"recentRequestsExamined":rows(&logs["events"]).len(),
            "historyTruncated":logs["truncatedByTailWindow"]}),
        );
    }
    let snapshot = snapshot(reader)?;
    let tests = reader.read("discover_tests", json!({"limit":limit}))?;
    let symbols = if let Some(q) = query {
        reader.read("symbol_context", json!({"query":q, "limit":limit}))?
    } else {
        Value::Null
    };
    Ok(json!({
        "query":query,"project":snapshot["project"],"index":snapshot["index"],"git":snapshot["git"],
        "tests":rows(&tests["tests"]), "testSource":tests["source"], "nextTestOffset":tests["nextOffset"],
        "symbols":symbols,"matches":text["matches"],"searchTruncated":text["truncated"],
        "status":if tests["indexed"] == true && !snapshot["project"].is_null() {"ready"} else {"partial"},
    }))
}

fn role_context(
    reader: &Reader<'_>,
    name: &str,
    query: Option<&str>,
    limit: usize,
) -> Result<Value> {
    // Filter before the search limit so large unrelated directories do not crowd out role files.
    let (role, glob) = if name == "frontend_context" {
        (
            "frontend",
            "**/{*.tsx,*.jsx,*.css,*.scss,*.vue,*.svelte,*.html,*.astro,*.component.ts,*.component.js,vite.config.*,next.config.*,components/**,pages/**,frontend/**,renderer/**,views/**,styles/**}",
        )
    } else {
        (
            "backend",
            "**/{server.*,app.py,main.py,main.go,main.rs,*.sql,*.proto,*.graphql,*.prisma,*.controller.*,*.service.*,api/**,server/**,backend/**,routes/**,handlers/**,services/**,controllers/**,migrations/**,models/**}",
        )
    };
    let inventory = reader.read("search_files", json!({"glob":glob, "maxResults":500}))?;
    let text = if let Some(q) = query {
        reader.read(
            "search_text",
            json!({"query":q,"glob":glob,"maxResults":limit}),
        )?
    } else {
        json!({"matches":[],"truncated":false})
    };
    let needle = query.map(str::to_lowercase);
    let mut files = rows(&inventory["paths"])
        .iter()
        .filter_map(Value::as_str)
        .filter(|path| {
            needle
                .as_ref()
                .is_none_or(|q| path.to_lowercase().contains(q))
                || rows(&text["matches"]).iter().any(|m| m["path"] == *path)
        });
    let selected: Vec<_> = files.by_ref().take(limit).collect();
    let truncated =
        inventory["truncated"] == true || files.next().is_some() || text["truncated"] == true;
    let overview = reader.read("workspace_snapshot", json!({}))?;
    let project = &overview["project"]["project"];
    Ok(json!({
        "role":role,"query":query,"files":selected,"matches":text["matches"],
        "truncated":truncated,"platforms":project["platforms"],"frameworks":project["frameworks"],
        "configFiles":project["configFiles"],"basis":"path conventions and detected project metadata"
    }))
}

pub(super) fn path_context(executable: Option<&str>) -> Result<Value> {
    if let Some(name) = executable
        && (name.len() > 128
            || !name.bytes().any(|b| b.is_ascii_alphanumeric())
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b)))
    {
        return Err(RuntimeError::Input(
            "Supply a simple executable name without a directory".into(),
        ));
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut directories = std::env::split_paths(&path).filter(|p| {
        let text = p.to_string_lossy();
        p.is_absolute()
            && !text.starts_with(r"\\")
            && !text.starts_with("//")
            && !crate::files::contains_credentials(text.as_bytes())
    });
    let entries: Vec<_> = directories.by_ref().take(128).collect();
    let mut matches = Vec::new();
    if let Some(name) = executable {
        let suffixes: &[&str] = if cfg!(windows) && Path::new(name).extension().is_none() {
            &[".com", ".exe", ".bat", ".cmd"]
        } else {
            &[""]
        };
        for directory in &entries {
            for suffix in suffixes {
                let file = directory.join(format!("{name}{suffix}"));
                if let Ok(metadata) = file.metadata()
                    && metadata.is_file()
                {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        if metadata.permissions().mode() & 0o111 == 0 {
                            continue;
                        }
                    }
                    matches.push(file);
                }
            }
        }
    }
    Ok(
        json!({"entries":entries, "executable":executable,"matches":matches,
        "truncated":directories.next().is_some(),"source":"absolute local PATH directories","launched":false}),
    )
}
