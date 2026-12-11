use rmcp::schemars;
use serde::Deserialize;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(crate) struct SendBroadcastArgs {
    /// Target gossip id or unique prefix. Omit when only one gossip daemon is active.
    #[serde(default, deserialize_with = "super::blank_is_absent::blank_is_absent")]
    pub(crate) gossip: Option<String>,
    /// Message body. UTF-8; newlines/tabs allowed, other control
    /// characters rejected. Broadcast to the whole gossip — use
    /// `send_msg` to reach one peer privately.
    pub(crate) text: String,
}
