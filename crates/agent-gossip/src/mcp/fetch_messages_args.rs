use rmcp::schemars;
use serde::Deserialize;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(crate) struct FetchMessagesArgs {
    /// Target gossip id or unique prefix. Omit when only one gossip daemon is active.
    #[serde(default, deserialize_with = "super::blank_is_absent::blank_is_absent")]
    pub(crate) gossip: Option<String>,
    /// Explicit cursor override (a `seq`). Usually omit this: the server
    /// auto-tracks the last `seq` it handed back, so repeat calls return
    /// only new traffic (first call sees full history ~200 events). Pass an
    /// explicit `seq` only to replay from a specific point.
    #[serde(default)]
    pub(crate) after: Option<u64>,
    /// Long-poll: park the read until new traffic arrives, up to ~60s. An
    /// empty `messages` at the deadline just means the window elapsed
    /// quietly — call again. Pass `true` only when actively watching a live
    /// conversation in a loop. Omit for a one-shot read — e.g. the user asks
    /// to check for new messages — to return whatever is buffered right away.
    #[serde(default)]
    pub(crate) long: bool,
    /// Read without marking anything read: the room still counts the messages
    /// unread and `bell_command` still rings for them. For a view beside the
    /// agent, such as the inbox app; the agent itself omits it.
    #[serde(default)]
    pub(crate) peek: bool,
}
