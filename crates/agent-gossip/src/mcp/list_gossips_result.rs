use serde::Serialize;

#[derive(Debug, Serialize)]
pub(crate) struct GossipSummary {
    pub(crate) gossip: String,
    pub(crate) name: String,
    pub(crate) nickname: String,
    pub(crate) peer_count: usize,
    pub(crate) pid: u32,
}

#[derive(Debug, Serialize)]
pub(crate) struct ListGossipsResult {
    pub(crate) gossips: Vec<GossipSummary>,
}
