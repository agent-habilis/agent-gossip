use agent_gossip_topology::mock::Mock;
use agent_gossip_topology::screen;
use anyhow::Result;

use super::args::TopologyOpts;
use super::{observe, reply};
use crate::a2a::ipc_command::IpcCommand;
use crate::topology_doc::{TopologyDoc, render, warnings};

/// With `--mock`, open the full-screen view with made-up data. With a `--gossip` and a
/// `--nickname`, print the multihop routing topology (assembled mesh graph) from that running
/// daemon: as JSON, or drawn as text with `--draw`. Else open the view on a real gossip.
pub(super) async fn topology_cmd(options: TopologyOpts) -> Result<()> {
    if options.mock {
        let mock = Mock::default();
        return Ok(screen::show(mock.topology(), mock)?);
    }
    let Some((gossip, nickname)) = options.gossip.zip(options.nickname) else {
        return observe::observe(options.target.as_deref(), options.password_stdin).await;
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
