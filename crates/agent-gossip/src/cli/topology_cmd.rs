use agent_gossip_topology::mock::Mock;
use agent_gossip_topology::screen;
use anyhow::Result;

use super::args::TopologyOpts;
use super::reply;
use crate::a2a::ipc_command::IpcCommand;
use crate::topology_doc::{TopologyDoc, render, warnings};

/// With `--mock`, or without a session, open the full-screen view with made-up data.
///
/// With one, print the multihop routing topology (assembled mesh graph) from the running
/// daemon: as JSON, or drawn as text with `--draw`.
pub(super) async fn topology_cmd(options: TopologyOpts) -> Result<()> {
    // Until there is a live view, no session means the mock too.
    let session = options.gossip.zip(options.nickname);
    let Some((gossip, nickname)) = session.filter(|_| !options.mock) else {
        let mock = Mock::default();
        return Ok(screen::show(mock.topology(), mock)?);
    };
    let command = IpcCommand::Topology {
        mesh: gossip.clone(),
    };
    let response = reply::send_accepted(&command, &nickname).await?;
    if !options.draw {
        println!("{response}");
        return Ok(());
    }
    let peers_command = IpcCommand::Peers { mesh: gossip };
    let peers_response = reply::send_accepted(&peers_command, &nickname).await?;
    let doc = TopologyDoc::assemble(
        nickname.as_str(),
        &serde_json::from_str(&peers_response)?,
        &serde_json::from_str(&response)?,
    );
    print!("{}", render(&doc));
    for line in warnings(&doc) {
        eprintln!("{line}");
    }
    Ok(())
}
