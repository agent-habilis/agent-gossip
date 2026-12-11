use serde::Serialize;

/// `gossip_version` tool output: the binary build string. The behavioral
/// protocol ships inside the binary (the server's `instructions`, its prompts
/// and the `gossip_manual` tool), so there is nothing else to version.
#[derive(Debug, Serialize)]
pub(crate) struct VersionResult {
    /// Crate version + git short sha + dirty flag.
    pub(crate) version: &'static str,
}
