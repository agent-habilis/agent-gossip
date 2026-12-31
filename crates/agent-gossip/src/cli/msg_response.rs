use habilis_network::protocol::MessageId;
use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct MsgResponse {
    pub(super) ok: bool,
    pub(super) id: Option<MessageId>,
    pub(super) error: Option<String>,
    /// A broadcast that the node holds until the first peer joins.
    #[serde(default)]
    pub(super) waits_for_peer: bool,
}
