use habilis_network::protocol::{MessageId, Nickname};
use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct MsgResponse {
    pub(super) ok: bool,
    pub(super) id: Option<MessageId>,
    pub(super) error: Option<String>,
    /// A broadcast that the node holds until a peer joins.
    #[serde(default)]
    pub(super) waits_for_peer: bool,
    /// The peers that took too little of a broadcast while it went out.
    #[serde(default)]
    pub(super) not_reached: Vec<Nickname>,
}
