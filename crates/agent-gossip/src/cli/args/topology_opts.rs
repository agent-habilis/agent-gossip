//! `topology` command args: print the multihop routing topology (the assembled
//! gossip graph) from a running daemon's point of view, as JSON.

use clap::Parser;
use habilis_network::protocol::{MeshId, Nickname};

#[derive(Parser, Debug)]
pub(crate) struct TopologyOpts {
    // Not a flattened `Option<SessionAddress>`: clap keeps the fields of that required.
    /// Gossip identifier. Without a gossip and a nickname, the full-screen view opens
    #[arg(long, requires = "nickname")]
    pub gossip: Option<MeshId>,

    /// Nickname of the local agent (must have a running join/create session)
    #[arg(long, requires = "gossip")]
    pub nickname: Option<Nickname>,

    /// Draw the mesh as text (one box per peer, its path, the links between
    /// the other peers) instead of printing the raw JSON
    #[arg(long, requires = "gossip")]
    pub draw: bool,
}
