use rmcp::model::ContentBlock;
use serde::Serialize;

use super::GossipSummary;

/// A note on a tool result that rooms hold messages no read has served. An agent that only pulls
/// learns of a message on its next tool call this way, whatever that call was.
#[derive(Debug, Serialize)]
pub(crate) struct UnreadNote {
    unread: Vec<UnreadRoom>,
    note: &'static str,
}

#[derive(Debug, Serialize)]
struct UnreadRoom {
    gossip: String,
    name: String,
    count: usize,
}

impl UnreadNote {
    /// The note for these rooms, or `None` when no room has an unread message.
    pub(crate) fn of(rooms: Vec<GossipSummary>) -> Option<Self> {
        let unread: Vec<UnreadRoom> = rooms
            .into_iter()
            .filter(|room| room.unread > 0)
            .map(|room| UnreadRoom {
                gossip: room.gossip,
                name: room.name,
                count: room.unread,
            })
            .collect();
        (!unread.is_empty()).then_some(Self {
            unread,
            note: "Messages wait in these rooms: call `fetch_messages` to read them.",
        })
    }

    pub(crate) fn content(&self) -> ContentBlock {
        let text = serde_json::to_string(self)
            .expect("the note holds only strings and counts, which always serialize");
        ContentBlock::text(text)
    }
}
