use crate::process_ref::ProcessRef;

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
    pub(crate) state_file: std::path::PathBuf,
}
