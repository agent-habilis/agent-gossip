use clap::Parser;

#[derive(Parser, Debug)]
pub(crate) struct DashOpts {
    /// Watch this gossip: its id, an invite, or the name of a gossip that has a session on this
    /// machine. Without it, the only gossip of this machine
    #[arg(value_name = "GOSSIP", conflicts_with = "mock")]
    pub target: Option<String>,

    /// Read the password of the gossip from stdin. The keys of the view then come from the terminal
    /// (`/dev/tty`)
    #[arg(long, conflicts_with = "mock")]
    pub password_stdin: bool,

    /// Open the view with a made-up gossip
    #[arg(long)]
    pub mock: bool,
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::DashOpts;

    #[test]
    fn a_gossip_is_a_word_and_needs_no_flag() {
        let watched = DashOpts::try_parse_from(["dash", "steady"]).expect("it stands alone");
        assert_eq!(watched.target.as_deref(), Some("steady"), "the positional");
        let alone = DashOpts::try_parse_from(["dash"]).expect("no word is needed");
        assert!(alone.target.is_none() && !alone.mock, "nothing is set");
    }

    #[test]
    fn the_mock_takes_no_gossip_and_no_password() {
        let mock = DashOpts::try_parse_from(["dash", "--mock"]).expect("it stands alone");
        assert!(mock.mock, "the flag is set");
        for other in ["steady", "--password-stdin"] {
            let words = ["dash", "--mock", other];
            let refused = DashOpts::try_parse_from(words).map_err(|error| error.kind());
            assert!(refused.is_err(), "{other} goes with --mock: {refused:?}");
        }
    }

    #[test]
    fn dashboard_is_no_command() {
        let words = ["agent-gossip", "dashboard"];
        let refused = crate::cli_command().try_get_matches_from(words);
        assert!(refused.is_err(), "the name has no alias");
    }

    #[test]
    fn topology_does_not_open_the_view() {
        let words = ["agent-gossip", "topology", "steady"];
        let refused = crate::cli_command().try_get_matches_from(words);
        assert!(
            refused.is_err(),
            "it prints data of a daemon that its flags name"
        );
    }
}
