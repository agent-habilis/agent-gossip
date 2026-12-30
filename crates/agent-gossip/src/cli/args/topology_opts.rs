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

    /// Open the full-screen view with a made-up gossip
    #[arg(long, conflicts_with_all = ["gossip", "nickname", "draw"])]
    pub mock: bool,
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::TopologyOpts;

    #[test]
    fn the_mock_takes_no_session_and_no_drawing() {
        let mock = TopologyOpts::try_parse_from(["topology", "--mock"]).expect("it stands alone");
        assert!(mock.mock, "the flag is set");
        for other in [
            &["--nickname", "amber-fox"][..],
            &["--gossip", "misty-harbor"][..],
            &["--draw"][..],
        ] {
            let words = ["topology", "--mock"].iter().chain(other);
            let refused = TopologyOpts::try_parse_from(words).map_err(|error| error.kind());
            assert!(refused.is_err(), "{other:?} goes with --mock: {refused:?}");
        }
        let alone = TopologyOpts::try_parse_from(["topology"]).expect("no flag is needed");
        assert!(!alone.mock, "without the flag it is not set");
    }
}
