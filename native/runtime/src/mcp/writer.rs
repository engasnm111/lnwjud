use std::sync::Arc;

use rmcp::model::Tool;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{McpHost, WorkspaceInfoArgs, decode, schema_tool};
use crate::{
    Result, RuntimeError,
    writer_lease::{self, Proof},
};

const DEFAULT_TTL_SECONDS: u64 = 600;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Acquire {
    #[schemars(length(min = 1, max = 128))]
    workspace_id: String,
    #[schemars(range(min = 30, max = 3600))]
    ttl_seconds: Option<u64>,
    #[serde(default)]
    recover_abandoned: bool,
    #[serde(default, rename = "userConfirmed")]
    _user_confirmed: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OwnedLease {
    #[schemars(length(min = 1, max = 128))]
    workspace_id: String,
    writer_lease: Proof,
    #[schemars(range(min = 30, max = 3600))]
    ttl_seconds: Option<u64>,
}

pub(super) fn accepts_proof(name: &str) -> bool {
    matches!(name, "write_file" | "edit_file" | "restore_checkpoint")
}

pub(super) fn file_proof(name: &str, arguments: &mut Map<String, Value>) -> Result<Option<Proof>> {
    if !accepts_proof(name) {
        return Ok(None);
    }
    arguments
        .remove("writerLease")
        .map(|proof| {
            serde_json::from_value(proof)
                .map_err(|_| RuntimeError::Input("Invalid workspace writer proof".to_owned()))
        })
        .transpose()
}

pub(super) fn advertise_file_proof(tool: &mut Tool) {
    if accepts_proof(&tool.name) {
        Arc::make_mut(&mut tool.input_schema)
            .get_mut("properties")
            .and_then(Value::as_object_mut)
            .expect("File tool has object inputs")
            .insert(
                "writerLease".to_owned(),
                schemars::schema_for!(Proof).to_value(),
            );
    }
}

pub(super) fn tools() -> [Tool; 4] {
    let mut release = schema_tool::<OwnedLease>(
        "workspace_writer_lease_release",
        "Release the workspace writer lease owned by this caller and return its release receipt.",
    );
    release.output_schema = Some(Arc::new(
        json!({
            "type": "object",
            "properties": {
                "workspaceId": {"type": "string"},
                "released": {"const": true},
                "generation": {"type": "integer", "minimum": 1}
            },
            "required": ["workspaceId", "released", "generation"],
            "additionalProperties": false
        })
        .as_object()
        .expect("Release receipt schema is an object")
        .clone(),
    ));
    [
        schema_tool::<Acquire>(
            "workspace_writer_lease_acquire",
            "Acquire an exclusive writer lease for file write, edit and checkpoint restoration in this workspace. Wait for active writers to settle before acquiring.",
        ),
        schema_tool::<WorkspaceInfoArgs>(
            "workspace_writer_lease_status",
            "Inspect the workspace writer lease without returning its credential.",
        ),
        schema_tool::<OwnedLease>(
            "workspace_writer_lease_renew",
            "Renew the exact workspace writer lease owned by this caller.",
        ),
        release,
    ]
}

pub(super) fn invoke(host: &McpHost, name: &str, arguments: Map<String, Value>) -> Result<Value> {
    match name {
        "workspace_writer_lease_status" => {
            let request: WorkspaceInfoArgs = decode(arguments)?;
            host.check_workspace(Some(&request.workspace_id))?;
            writer_lease::status(&host.store, &request.workspace_id)
        }
        "workspace_writer_lease_acquire" => {
            let request: Acquire = decode(arguments)?;
            host.check_workspace(Some(&request.workspace_id))?;
            if request.recover_abandoned {
                return Err(RuntimeError::Denied(
                    "Active writer recovery requires independently verified host approval. Wait for the lease to expire or release it from the owning connection.".to_owned(),
                ));
            }
            host.verify_idle_workspace()?;
            writer_lease::acquire(
                &host.store,
                &request.workspace_id,
                host.actor,
                host.session_id(),
                request.ttl_seconds.unwrap_or(DEFAULT_TTL_SECONDS),
                false,
            )
        }
        "workspace_writer_lease_renew" | "workspace_writer_lease_release" => {
            let request: OwnedLease = decode(arguments)?;
            host.check_workspace(Some(&request.workspace_id))?;
            if name == "workspace_writer_lease_renew" {
                writer_lease::renew(
                    &host.store,
                    &request.workspace_id,
                    host.actor,
                    host.session_id(),
                    &request.writer_lease,
                    request.ttl_seconds.unwrap_or(DEFAULT_TTL_SECONDS),
                )
            } else {
                writer_lease::release(
                    &host.store,
                    &request.workspace_id,
                    host.actor,
                    host.session_id(),
                    &request.writer_lease,
                )
            }
        }
        _ => Err(RuntimeError::NotFound("Tool is not available".to_owned())),
    }
}
