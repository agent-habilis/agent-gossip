use rmcp::schemars;
use serde::Deserialize;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(crate) struct FetchMessagesArgs {
    /// Replay from a point: the `cursor` of an event, or `start` for the first
    /// event that the daemon holds. Usually omit this: the daemon tracks what
    /// this session read, events a plugin already delivered included, so repeat
    /// calls return only new traffic. A replay marks nothing read.
    #[serde(default)]
    pub(crate) after: Option<String>,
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
