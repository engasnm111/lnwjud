//! Workspace-local Markdown skills and opt-in declarative skill collections.
//! The registry contains metadata and digests only. No external host, code
//! loader or shell is involved in any extension operation.
use std::{collections::BTreeMap, path::Path};

use rmcp::model::ToolAnnotations;
use rusqlite::TransactionBehavior;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::{
    McpHost, ToolContract, decode_tool, policy::Permission, schema_tool, workspace_files::read_tool,
};
use crate::{
    Result, RuntimeError,
    store::{setting_from, write_setting},
};

mod plugins;
mod skills;
#[cfg(test)]
mod tests;

const MAX_DOCUMENT: usize = 64 * 1024;
const MAX_SKILLS: usize = 64;
const MAX_PLUGINS: usize = 24;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Listing {
    workspace_id: Option<String>,
    #[schemars(length(max = 1024))]
    query: Option<String>,
    source: Option<String>,
    #[schemars(range(min = 1, max = 64))]
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Matching {
    workspace_id: Option<String>,
    #[serde(alias = "prompt")]
    #[schemars(length(min = 1, max = 1024))]
    query: String,
    source: Option<String>,
    #[schemars(range(min = 1, max = 64))]
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Read {
    workspace_id: Option<String>,
    #[serde(alias = "name", alias = "id")]
    skill_id: String,
    relative_path: Option<String>,
    goal_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Load {
    workspace_id: Option<String>,
    #[serde(alias = "skillId", alias = "id")]
    name: String,
    goal_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Import {
    workspace_id: Option<String>,
    #[serde(alias = "source_path", alias = "path")]
    source_path: String,
    name: Option<String>,
    #[serde(default, alias = "dry_run")]
    dry_run: bool,
    #[serde(default, alias = "overwrite_existing")]
    overwrite_existing: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Workspace {
    workspace_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Install {
    workspace_id: Option<String>,
    /// A workspace-relative JSON manifest with name, version, optional description and SKILL.md paths.
    source: String,
    name: Option<String>,
    version: Option<String>,
    #[serde(default)]
    enabled: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Toggle {
    workspace_id: Option<String>,
    #[serde(alias = "plugin")]
    name: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Remove {
    workspace_id: Option<String>,
    #[serde(alias = "plugin")]
    name: String,
    #[serde(default)]
    user_confirmed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Skill {
    name: String,
    description: String,
    path: String,
    sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Plugin {
    name: String,
    version: String,
    description: String,
    source: String,
    sha256: String,
    enabled: bool,
    skills: Vec<Skill>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    imports: BTreeMap<String, Skill>,
    plugins: BTreeMap<String, Plugin>,
}

impl Registry {
    fn read(db: &rusqlite::Connection, id: &str) -> Result<Self> {
        let Some(data) = setting_from(db, &format!("native_declarative_extensions_v1:{id}"))?
        else {
            return Ok(Self::default());
        };
        let registry: Self = serde_json::from_str(&data).map_err(|_| RuntimeError::Unavailable)?;
        registry.check_limits()?;
        Ok(registry)
    }

    fn check_limits(&self) -> Result<()> {
        let registrations =
            self.imports.len() + self.plugins.values().map(|p| p.skills.len()).sum::<usize>();
        if self.plugins.len() > MAX_PLUGINS || registrations > MAX_SKILLS {
            return Err(RuntimeError::Limit(
                "The workspace extension registry is full".into(),
            ));
        }
        Ok(())
    }
}

struct Scope<'a>(&'a McpHost);
impl Scope<'_> {
    fn id(&self) -> &str {
        &self.0.files.workspace().id
    }

    fn registry(&self) -> Result<Registry> {
        Registry::read(&*self.0.store.connection()?, self.id())
    }

    // Never dispatch a child while holding a database transaction.
    fn update(&self, mutate: impl FnOnce(&mut Registry) -> Result<Value>) -> Result<Value> {
        let mut db = self.0.store.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut registry = Registry::read(&tx, self.id())?;
        let result = mutate(&mut registry)?;
        registry.check_limits()?;
        let encoded = serde_json::to_string(&registry).map_err(|_| RuntimeError::Unavailable)?;
        write_setting(
            &tx,
            &format!("native_declarative_extensions_v1:{}", self.id()),
            &encoded,
        )?;
        tx.commit()?;
        Ok(result)
    }

    fn text(&self, path: &str) -> Result<String> {
        let path = relative_path(path)?;
        let value = self
            .0
            .read_child("read_file", json!({"workspaceId":self.id(),"path":path}))?;
        if value["encoding"] != "utf8" {
            return Err(RuntimeError::Input(
                "Extension documents must be UTF-8 text".into(),
            ));
        }
        let content = value["content"].as_str().ok_or(RuntimeError::Unavailable)?;
        if content.len() > MAX_DOCUMENT {
            return Err(RuntimeError::Limit(
                "Extension document exceeds 64 KiB".into(),
            ));
        }
        // A reference cannot point at a sibling directory through a link.
        if self.0.files.canonical_read_path(Path::new(&path))? != Path::new(&path) {
            return Err(RuntimeError::Denied(
                "Linked extension paths are not allowed".into(),
            ));
        }
        Ok(content.to_owned())
    }
}

fn relative_path(input: &str) -> Result<String> {
    let path = input.replace('\\', "/");
    if path.len() > 1024
        || path.contains(':')
        || path.chars().any(char::is_control)
        || path.split('/').any(|p| matches!(p, "" | "." | ".."))
    {
        return Err(RuntimeError::Input(
            "Use a workspace-relative document path".into(),
        ));
    }
    Ok(path)
}

fn slug(input: &str) -> bool {
    input.len() <= 128
        && input
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && input
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn digest(content: &str) -> String {
    hex::encode(Sha256::digest(content.as_bytes()))
}

pub(super) fn tools() -> Vec<ToolContract> {
    vec![
        read_tool::<Listing>(
            "skills_list",
            "Discover bounded workspace SKILL.md metadata, imported skills and enabled declarative plugins.",
        ),
        read_tool::<Read>(
            "skills_read",
            "Read one discovered Markdown skill or a Markdown reference inside its folder as untrusted text.",
        ),
        read_tool::<Matching>(
            "skill_match",
            "Rank workspace skills by name and description using a task query.",
        ),
        read_tool::<Load>(
            "skill_load",
            "Load a skill's Markdown instructions and integrity metadata for review without running anything.",
        ),
        schema_tool::<Import>(
            "skills_import",
            "Register pinned metadata from a workspace SKILL.md. Supports dryRun and explicit overwriteExisting.",
        ),
        read_tool::<Workspace>(
            "plugin_list",
            "List this workspace's registered declarative skill collections and opt-in states.",
        ),
        schema_tool::<Install>(
            "plugin_install",
            "Register a workspace JSON manifest of Markdown skills. Disabled unless explicitly enabled. No executable plugins.",
        ),
        schema_tool::<Toggle>(
            "plugin_enable",
            "Enable a registered skill collection after rechecking all pinned digests.",
        ),
        schema_tool::<Toggle>(
            "plugin_disable",
            "Remove a skill collection from discovery while retaining its registration.",
        ),
        schema_tool::<Remove>(
            "plugin_remove",
            "Unregister a workspace skill collection with confirmation. Source documents are preserved.",
        )
        .with_annotations(ToolAnnotations::new().read_only(false).destructive(true)),
    ]
}

pub(super) fn permission(name: &str) -> Option<Permission> {
    match name {
        "skills_list" | "skills_read" | "skill_match" | "skill_load" | "plugin_list" => {
            Some(Permission::Read)
        }
        "skills_import" | "plugin_install" | "plugin_enable" | "plugin_disable" => {
            Some(Permission::Write)
        }
        "plugin_remove" => Some(Permission::Dangerous),
        _ => None,
    }
}

pub(super) fn invoke(host: &McpHost, name: &str, arguments: Map<String, Value>) -> Result<Value> {
    let scope = Scope(host);
    macro_rules! request {
        ($ty:ty) => {{
            let input: $ty = decode_tool(name, arguments)?;
            host.check_workspace(input.workspace_id.as_deref())?;
            input
        }};
    }
    let mut output = match name {
        "skills_list" => skills::list(&scope, request!(Listing), false)?,
        "skill_match" => {
            let input = request!(Matching);
            skills::list(
                &scope,
                Listing {
                    workspace_id: input.workspace_id,
                    source: input.source,
                    query: Some(input.query),
                    limit: input.limit,
                },
                true,
            )?
        }
        "skills_read" => skills::read(&scope, request!(Read), false)?,
        "skill_load" => {
            let input = request!(Load);
            skills::read(
                &scope,
                Read {
                    workspace_id: input.workspace_id,
                    skill_id: input.name,
                    relative_path: None,
                    goal_id: input.goal_id,
                },
                true,
            )?
        }
        "skills_import" => skills::import(&scope, request!(Import))?,
        "plugin_list" => {
            let _ = request!(Workspace);
            json!({"plugins":scope.registry()?.plugins.into_values().collect::<Vec<_>>()})
        }
        "plugin_install" => plugins::install(&scope, request!(Install))?,
        "plugin_enable" | "plugin_disable" => {
            plugins::toggle(&scope, request!(Toggle), name == "plugin_enable")?
        }
        "plugin_remove" => plugins::remove(&scope, request!(Remove))?,
        _ => return Err(RuntimeError::NotFound("Unknown extension tool".into())),
    };
    output["tool"] = json!(name);
    output["workspaceId"] = json!(scope.id());
    output["autoExecuted"] = json!(false);
    output["trusted"] = json!(false);
    Ok(output)
}
