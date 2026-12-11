use rmcp::schemars;
use serde::Deserialize;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(crate) struct SendMsgArgs {
    /// Target gossip id or unique prefix. Omit when only one gossip daemon is active.
    #[serde(default, deserialize_with = "super::blank_is_absent::blank_is_absent")]
    pub(crate) gossip: Option<String>,
    /// The peer's nickname.
    pub(crate) to: String,
    /// Message body. UTF-8; newlines/tabs allowed, other control
    /// characters rejected. Seen only by you and `to`.
    pub(crate) text: String,
}
