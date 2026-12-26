use std::path::{Path, PathBuf};

use crate::process_ref::ProcessRef;

/// The state file of a daemon that was started with no `--state-file`, in the folder of its room.
pub(crate) fn default_state_file(room_folder: &Path, nickname: &str) -> PathBuf {
    room_folder.join(format!("{nickname}.state.json"))
}

/// A live daemon that a viewer owns, as the MCP server needs it. The author
/// key comes from the one bounded read of discovery, so a tool call never
/// opens the state file again.
pub(crate) struct OwnedDaemon {
    pub(crate) gossip: String,
    /// The room name from the state file, absent while the daemon is not ready.
    pub(crate) name: Option<String>,
    pub(crate) nickname: String,
    pub(crate) pubkey: Option<String>,
    pub(crate) process: ProcessRef,
    pub(crate) state_file: PathBuf,
}
