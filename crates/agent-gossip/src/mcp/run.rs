use anyhow::Result;
use rmcp::ServiceExt;
use rmcp::transport::stdio;

use super::daemon_bridge::DaemonTuning;
use super::{AgentGossipServer, Delivery};

/// Run the MCP 2.0 server over stdio. Blocks until the client disconnects.
pub(crate) async fn run(tuning: DaemonTuning, delivery: Delivery) -> Result<()> {
    let server = AgentGossipServer::new(tuning, delivery);
    // Boxed: the serving future holds the whole server and its handlers.
    let running = Box::pin(server.serve(stdio())).await?;
    running.waiting().await?;
    Ok(())
}
