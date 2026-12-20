use std::sync::Mutex;

use rmcp::{Peer, RoleServer, model::Tool};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::{runtime::Handle, sync::watch};

use super::discovery;
use crate::Result;

const MAX_RETAINED_PEERS: usize = 64;

#[derive(Clone, Debug, Default)]
pub(crate) struct PublicationSnapshot {
    pub list_tools_served_count: u64,
    pub last_list_tools_served_at: Option<String>,
    pub last_catalog_sha256: Option<String>,
    pub last_schema_revision: Option<String>,
    pub last_visible_tools: Option<usize>,
    pub last_transport: Option<&'static str>,
    pub last_protocol_version: Option<String>,
}

pub(crate) struct CatalogPublication {
    changed: watch::Sender<u64>,
    peers: Mutex<Vec<(Peer<RoleServer>, Handle)>>,
    state: Mutex<PublicationSnapshot>,
}

impl Default for CatalogPublication {
    fn default() -> Self {
        Self {
            changed: watch::channel(0).0,
            peers: Mutex::new(Vec::new()),
            state: Mutex::new(PublicationSnapshot::default()),
        }
    }
}

impl CatalogPublication {
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    pub(crate) fn register_peer(&self, peer: Peer<RoleServer>, handle: Handle) {
        if peer.is_transport_closed() {
            return;
        }
        let Ok(mut peers) = self.peers.lock() else {
            return;
        };
        peers.retain(|(existing, _)| !existing.is_transport_closed());
        if peers.len() >= MAX_RETAINED_PEERS {
            let overflow = peers.len() + 1 - MAX_RETAINED_PEERS;
            peers.drain(0..overflow);
        }
        peers.push((peer, handle));
    }

    pub(crate) fn notify_tools_changed(&self) -> usize {
        self.changed
            .send_modify(|generation| *generation = generation.wrapping_add(1));
        let listeners = self.changed.receiver_count();
        let targets = {
            let Ok(mut peers) = self.peers.lock() else {
                return listeners;
            };
            peers.retain(|(peer, _)| !peer.is_transport_closed());
            peers.clone()
        };
        let mut peer_count = 0;
        for (peer, handle) in targets {
            peer_count += 1;
            handle.spawn(async move {
                let _ = peer.notify_tool_list_changed().await;
            });
        }
        listeners + peer_count
    }

    pub(crate) fn record_list_tools(
        &self,
        tools: &[Tool],
        transport: &'static str,
        protocol_version: Option<String>,
    ) -> Result<()> {
        let digest = discovery::catalog_digest(tools)?;
        let revision = discovery::schema_revision(&digest);
        let served_at = OffsetDateTime::now_utc()
            .format(&Rfc3339)
            .map_err(|_| crate::RuntimeError::Unavailable)?;
        let Ok(mut state) = self.state.lock() else {
            return Err(crate::RuntimeError::Unavailable);
        };
        state.list_tools_served_count = state.list_tools_served_count.saturating_add(1);
        state.last_list_tools_served_at = Some(served_at);
        state.last_catalog_sha256 = Some(digest);
        state.last_schema_revision = Some(revision);
        state.last_visible_tools = Some(tools.len());
        state.last_transport = Some(transport);
        state.last_protocol_version = protocol_version;
        Ok(())
    }

    pub(crate) fn snapshot(&self) -> PublicationSnapshot {
        self.state
            .lock()
            .map(|state| state.clone())
            .unwrap_or_default()
    }
}
