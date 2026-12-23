use super::AgentGossipServer;

/// Every tool the MCP server serves, by name: what `plug` grants on agy, which
/// asks before each MCP tool and takes no wildcard grant.
pub(crate) fn tool_names() -> Vec<String> {
    let tools = AgentGossipServer::tool_router().list_all();
    tools
        .into_iter()
        .map(|tool| tool.name.to_string())
        .collect()
}
