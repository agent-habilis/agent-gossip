use anyhow::Result;

use super::args::TopologyOpts;
use super::reply;
use crate::a2a::ipc_command::IpcCommand;
use crate::topology_doc::{TopologyDoc, render, warnings};

/// Without a session, open the full-screen view, which shows made-up data for now.
///
/// With one, print the multihop routing topology (assembled mesh graph) from the running
/// daemon: as JSON, or drawn as text with `--draw`.
pub(super) async fn topology_cmd(options: TopologyOpts) -> Result<()> {
    let (Some(gossip), Some(nickname)) = (options.gossip, options.nickname) else {
        return Ok(agent_gossip_topology::screen::show_mock()?);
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
