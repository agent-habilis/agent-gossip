use std::path::PathBuf;

use crate::process_ref::ProcessRef;

/// A live daemon that a viewer owns, as the MCP server needs it.
pub(crate) struct OwnedDaemon {
    pub(crate) gossip: String,
    pub(crate) nickname: String,
    pub(crate) process: ProcessRef,
    pub(crate) state_file: PathBuf,
}
