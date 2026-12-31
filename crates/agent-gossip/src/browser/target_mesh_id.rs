use habilis_network::protocol::JoinTarget;

use super::browser_error::BrowserError;
use crate::tool_call::gossip_of::gossip_of;

/// The mesh id that a join target names, by the rule of the MCP server.
///
/// # Errors
/// A text that is no id and no invite, or an invite that the password does not open.
pub fn target_mesh_id(target: &str, password: Option<&str>) -> Result<String, BrowserError> {
    let target: JoinTarget = target
        .trim()
        .parse()
        .map_err(|error| BrowserError::Refused(anyhow::anyhow!("parse gossip id: {error}")))?;
    gossip_of(target, password)
        .map_err(|error| BrowserError::Refused(anyhow::anyhow!("{}", error.text())))
}
