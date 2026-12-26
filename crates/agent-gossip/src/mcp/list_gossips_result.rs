use serde::Serialize;

#[derive(Debug, Serialize)]
pub(crate) struct GossipSummary {
    pub(crate) gossip: String,
    pub(crate) name: String,
    pub(crate) nickname: String,
    pub(crate) peer_count: usize,
    pub(crate) pid: u32,
    /// Waking events that no read has served yet: call `fetch_messages` to read them.
    pub(crate) unread: usize,
    /// The run of a newer session of the same member that replaced this one. This one is then no member:
    /// `join_gossip` takes it back: ask your user first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) superseded_by: Option<u64>,
}

/// The room of the session, or `null` when it is in none: a session is in one room at a time.
#[derive(Debug, Serialize)]
pub(crate) struct ListGossipsResult {
    pub(crate) room: Option<GossipSummary>,
}
