use anyhow::Result;
use rmcp::ServiceExt;
use rmcp::transport::async_rw::AsyncRwTransport;
use rmcp::transport::stdio;

use super::confirming_transport::ConfirmingTransport;
use super::daemon_bridge::DaemonTuning;
use super::{AgentGossipServer, Delivery};

/// Run the MCP 2.0 server over stdio. Blocks until the client disconnects.
pub(crate) async fn run(tuning: DaemonTuning, delivery: Delivery) -> Result<()> {
    let server = AgentGossipServer::new(tuning, delivery);
    let (stdin, stdout) = stdio();
    let transport =
        ConfirmingTransport::new(AsyncRwTransport::new_server(stdin, stdout), server.pulls());
    // Boxed: the serving future holds the whole server and its handlers.
    let running = Box::pin(server.serve(transport)).await?;
    running.waiting().await?;
    Ok(())
}
