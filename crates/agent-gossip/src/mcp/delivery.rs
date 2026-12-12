/// How an incoming message reaches the agent that this MCP server serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Delivery {
    /// A plugin of the harness wakes the agent on each message, so the tools say nothing of it.
    Plugin,
    /// The agent pulls with `fetch_messages`: the join tools return a `bell_command`, and each
    /// tool result notes the unread messages of the room.
    Pull,
}
