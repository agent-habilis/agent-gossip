use habilis_network::protocol::js_number::JsUint;
use serde::Serialize;

use super::MeshRef;

/// `gossip_info` tool output: the session identity plus the live roster
/// (`peer_count` = peers + 1 for self, and the per-peer
/// recency list that backs a task sender's target picker).
#[derive(Debug, Serialize)]
pub(crate) struct MeshInfoResult {
    #[serde(flatten)]
    pub(crate) mesh: MeshRef,
    pub(crate) peer_count: JsUint,
    pub(crate) peers: Vec<serde_json::Value>,
}
