use rmcp::schemars;
use serde::Deserialize;

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub(crate) struct GossipOptArgs {
    /// Target gossip id or unique prefix. Omit when only one gossip daemon is active.
    #[serde(default)]
    pub(crate) gossip: Option<String>,
}
