use serde::Serialize;

use crate::tool_call::mesh_ref::MeshRef;

const BELL_INSTRUCTION: &str = "Run `bell_command` as a background task of your harness: its own process, never with a trailing `&`. It prints nothing and exits when a message waits. Then call `fetch_messages`, handle what it returns, and run `bell_command` again, also after it ends with nothing new. With no background tasks, call `fetch_messages` with `long: true` while you watch the room.";

/// The answer of `create_gossip`, `join_gossip` and `topic_gossip`: the room, and how this agent
/// learns of the next message in it.
#[derive(Debug, Serialize)]
pub(crate) struct JoinedGossip {
    #[serde(flatten)]
    mesh: MeshRef,
    /// The bell, for an agent that no plugin wakes. Absent when a plugin of the harness delivers.
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    bell: Option<Bell>,
    /// Why the meta entry of this agent was not written. The room works without it, so the join
    /// still succeeds.
    #[serde(skip_serializing_if = "Option::is_none")]
    meta_error: Option<String>,
}

impl JoinedGossip {
    pub(crate) fn new(
        mesh: MeshRef,
        bell_command: Option<String>,
        meta_error: Option<String>,
    ) -> Self {
        Self {
            mesh,
            bell: bell_command.map(|bell_command| Bell {
                bell_command,
                bell_instruction: BELL_INSTRUCTION,
            }),
            meta_error,
        }
    }
}

/// The command that rings when a message waits, and how to run it.
#[derive(Debug, Serialize)]
struct Bell {
    bell_command: String,
    bell_instruction: &'static str,
}
