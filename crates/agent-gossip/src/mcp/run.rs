use anyhow::Result;
use rmcp::ServiceExt;
use rmcp::transport::stdio;

use super::AgentGossipServer;
use super::daemon_bridge::DaemonTuning;

/// Run the MCP 2.0 server over stdio. Blocks until the client disconnects.
pub(crate) async fn run(tuning: DaemonTuning) -> Result<()> {
    let server = AgentGossipServer::new(tuning);
    let running = server.serve(stdio()).await?;
    running.waiting().await?;
    Ok(())
}
