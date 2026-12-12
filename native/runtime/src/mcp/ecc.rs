//! Optional, local ECC data only. Desktop controls tool visibility. A second,
//! actor-specific pin binds the selected project to immutable text artifacts.
//! No shell, hook, external MCP template or plugin code is ever invoked here.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::{
    McpHost, ToolContract, decode_tool, policy::Permission, schema_tool, workspace_files::read_tool,
};
use crate::{Result, RuntimeError};

mod memory;
mod package;
#[cfg(test)]
mod tests;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Workspace {
    workspace_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Status {
    workspace_id: Option<String>,
    /// Optional project-relative directory containing ecc-universal 2.2.1.
    source_path: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Configure {
    workspace_id: Option<String>,
    enabled: bool,
    source_path: Option<String>,
    /// Required to enable. Obtain from ecc_status on this exact sourcePath.
    package_fingerprint: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Catalog {
    workspace_id: Option<String>,
    kind: Option<package::Kind>,
    #[schemars(length(max = 160))]
    query: Option<String>,
    offset: Option<usize>,
    #[schemars(range(min = 1, max = 100))]
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Load {
    workspace_id: Option<String>,
    #[serde(alias = "artifactId")]
    id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Save {
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 160))]
    title: String,
    #[schemars(length(min = 1, max = 4096))]
    body: String,
    kind: Option<String>,
    source_harness: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Search {
    workspace_id: Option<String>,
    #[schemars(length(min = 1, max = 160))]
    query: String,
    #[schemars(range(min = 1, max = 50))]
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Read {
    workspace_id: Option<String>,
    id: String,
}

fn invalid(message: &str) -> RuntimeError {
    RuntimeError::Input(message.to_owned())
}

fn digest(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(bytes.as_ref()))
}

struct Scope<'a>(&'a McpHost);

impl Scope<'_> {
    fn workspace(&self) -> &str {
        &self.0.files.workspace().id
    }

    fn key(&self, purpose: &str) -> String {
        let identity = digest(format!("{}\0{}", self.workspace(), self.0.actor));
        format!("native_ecc_{purpose}_v1:{identity}")
    }
}

pub(super) fn tools() -> Vec<ToolContract> {
    vec![
        read_tool::<Status>(
            "ecc_status",
            "Inspect the actor's ECC pin or preview a local ecc-universal 2.2.1 directory at sourcePath. Review the fingerprint before configuring.",
        ),
        schema_tool::<Configure>(
            "ecc_configure",
            "Enable a project-relative ECC text catalog with an explicit packageFingerprint from ecc_status, or disable the selection. Desktop opt-ins remain independent.",
        ),
        read_tool::<Catalog>(
            "ecc_catalog",
            "Filter the pinned ECC document inventory by kind and path. Results are paged and contain no document bodies.",
        ),
        read_tool::<Load>(
            "ecc_load",
            "Recheck the local ECC pin and read one catalog document as untrusted UTF-8 text. Hook and executable content is never loaded.",
        ),
        read_tool::<Workspace>(
            "ecc_security_scan",
            "Check pinned ECC package metadata for lifecycle scripts, executable entry points, automation templates and local drift. Static checks only. No external scanner runs.",
        ),
        schema_tool::<Save>(
            "ecc_memory_save",
            "Append one short non-sensitive note to this actor's encrypted project vault. No shared or global scope.",
        ),
        read_tool::<Search>(
            "ecc_memory_search",
            "Search this actor's project notes by title or content. Returns matching metadata only.",
        ),
        read_tool::<Read>(
            "ecc_memory_read",
            "Read one verified note by ID from this actor's encrypted project vault.",
        ),
        read_tool::<Workspace>(
            "ecc_memory_doctor",
            "Check authenticated decryption, note integrity and capacity for this actor and project without returning note contents.",
        ),
    ]
}

pub(super) fn permission(name: &str) -> Option<Permission> {
    match name {
        "ecc_configure" | "ecc_memory_save" => Some(Permission::Write),
        "ecc_status" | "ecc_catalog" | "ecc_load" | "ecc_security_scan" | "ecc_memory_search"
        | "ecc_memory_read" | "ecc_memory_doctor" => Some(Permission::Read),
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
    let mut result = match name {
        "ecc_status" => package::status(&scope, request!(Status))?,
        "ecc_configure" => package::configure(&scope, request!(Configure))?,
        "ecc_catalog" => package::catalog(&scope, request!(Catalog))?,
        "ecc_load" => package::load(&scope, request!(Load))?,
        "ecc_security_scan" => {
            let _ = request!(Workspace);
            package::scan(&scope)?
        }
        "ecc_memory_save" => memory::save(&scope, request!(Save))?,
        "ecc_memory_search" => memory::search(&scope, request!(Search))?,
        "ecc_memory_read" => memory::read(&scope, request!(Read))?,
        "ecc_memory_doctor" => {
            let _ = request!(Workspace);
            memory::doctor(&scope)?
        }
        _ => return Err(RuntimeError::NotFound("Unknown ECC tool".into())),
    };
    result["workspaceId"] = json!(scope.workspace());
    result["provider"] = json!("ecc");
    result["tool"] = json!(name);
    result["autoExecuted"] = json!(false);
    result["trusted"] = json!(false);
    Ok(result)
}
