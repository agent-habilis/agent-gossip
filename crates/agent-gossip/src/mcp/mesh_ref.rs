use habilis_network::protocol::{MeshId, Nickname};
use serde::Serialize;

use super::daemon_bridge::ResolvedDaemon;

#[derive(Debug, Serialize)]
pub(crate) struct MeshRef {
    pub(crate) gossip: MeshId,
    pub(crate) name: String,
    pub(crate) nickname: Nickname,
    /// Our author key in hex: the slot of our entry in the meta document. An MCP client has no
    /// `ready` output to read it from.
    pub(crate) pubkey: String,
}

impl From<&ResolvedDaemon> for MeshRef {
    fn from(daemon: &ResolvedDaemon) -> Self {
        let pubkey = daemon.pubkey.as_deref().unwrap_or_default().to_owned();
        MeshRef {
            gossip: daemon.mesh.clone(),
            name: daemon.name.clone(),
            nickname: daemon.nickname.clone(),
            pubkey,
        }
    }
}
