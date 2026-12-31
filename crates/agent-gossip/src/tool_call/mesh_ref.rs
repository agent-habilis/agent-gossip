use habilis_network::protocol::{MeshId, Nickname};
use serde::Serialize;

#[derive(Debug, Serialize)]
pub(crate) struct MeshRef {
    pub(crate) gossip: MeshId,
    pub(crate) name: String,
    pub(crate) nickname: Nickname,
    /// Our author key in hex: the slot of our entry in the meta document. An MCP client has no
    /// `ready` output to read it from.
    pub(crate) pubkey: String,
}
