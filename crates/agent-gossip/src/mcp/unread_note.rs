use rmcp::model::ContentBlock;
use serde::Serialize;

use super::GossipSummary;

/// A note on a tool result that the room holds messages no read has served. An agent that only pulls
/// learns of a message on its next tool call this way, whatever that call was.
#[derive(Debug, Serialize)]
pub(crate) struct UnreadNote {
    unread: UnreadRoom,
    note: &'static str,
}

#[derive(Debug, Serialize)]
struct UnreadRoom {
    gossip: String,
    name: String,
    count: usize,
}

impl UnreadNote {
    /// The note for the session's room, or `None` when it is in none or has no unread message.
    pub(crate) fn of(room: Option<GossipSummary>) -> Option<Self> {
        let room = room.filter(|room| room.unread > 0)?;
        Some(Self {
            unread: UnreadRoom {
                gossip: room.gossip,
                name: room.name,
                count: room.unread,
            },
            note: "Messages wait in your room: call `fetch_messages` to read them.",
        })
    }

    pub(crate) fn content(&self) -> ContentBlock {
        let text = serde_json::to_string(self)
            .expect("the note holds only strings and counts, which always serialize");
        ContentBlock::text(text)
    }
}
