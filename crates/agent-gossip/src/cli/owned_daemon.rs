use std::path::PathBuf;

/// A live daemon that a viewer owns, as the MCP server needs it.
pub(crate) struct OwnedDaemon {
    pub(crate) gossip: String,
    pub(crate) pid: u32,
    pub(crate) state_file: PathBuf,
}
