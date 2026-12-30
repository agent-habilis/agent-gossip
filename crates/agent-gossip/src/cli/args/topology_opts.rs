//! `topology` command args: print the multihop routing topology (the assembled
//! gossip graph) from a running daemon's point of view, as JSON.

use clap::Parser;
use habilis_network::protocol::{MeshId, Nickname};

#[derive(Parser, Debug)]
pub(crate) struct TopologyOpts {
    /// Watch a gossip on the full-screen view: its id, an invite, or the name of a gossip that has a
    /// session on this machine. Without it, the only gossip of this machine
    #[arg(value_name = "GOSSIP", conflicts_with_all = ["gossip", "nickname", "draw", "mock"])]
    pub target: Option<String>,

    /// Read the password of the gossip from stdin
    #[arg(long, conflicts_with_all = ["gossip", "nickname", "draw", "mock"])]
    pub password_stdin: bool,

    // Not a flattened `Option<SessionAddress>`: clap keeps the fields of that required.
    /// Gossip identifier. With a nickname, print the topology of that daemon instead of the screen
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
    fn a_named_gossip_does_not_go_with_the_flags_of_a_daemon() {
        let watched =
            TopologyOpts::try_parse_from(["topology", "steady"]).expect("it stands alone");
        assert_eq!(watched.target.as_deref(), Some("steady"), "the positional");
        for other in [
            &["--nickname", "amber-fox"][..],
            &["--gossip", "misty-harbor", "--nickname", "amber-fox"][..],
            &["--draw"][..],
            &["--mock"][..],
        ] {
            let words = ["topology", "steady"].iter().chain(other);
            let refused = TopologyOpts::try_parse_from(words).map_err(|error| error.kind());
            assert!(
                refused.is_err(),
                "{other:?} goes with a gossip: {refused:?}"
            );
        }
    }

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
