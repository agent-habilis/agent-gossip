use clap::Parser;
use habilis_network::protocol::{MeshId, Nickname};

use crate::cli::session_key::SessionKey;

#[derive(Parser, Debug)]
pub(crate) struct LeaveOpts {
    /// The id of the gossip to leave — the full id or a unique prefix
    /// of it. Omitted: every gossip owned by the calling session.
    pub gossip: Option<MeshId>,

    /// Leave only the member with this nickname (when this machine hosts
    /// several members of one gossip).
    #[arg(long, requires = "gossip")]
    pub nickname: Option<Nickname>,

    /// The agent-session process that owns the daemons: a daemon is
    /// session-owned when this pid is among its process ancestors.
    /// Defaults to this command's parent process; agent skills pass their
    /// shell's `$PPID` (the agent process itself).
    #[arg(long)]
    pub session_pid: Option<u32>,

    /// Leave the daemon that holds this session key (what `create` and `join`
    /// took as `--session`).
    #[arg(long, value_name = "KEY", conflicts_with_all = ["session_pid", "gossip"])]
    pub session: Option<SessionKey>,
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use habilis_network::util::tuning;

    use crate::cli::args::{Cli, Commands};
    use crate::cli::session::LEAVE_CONFIRM_SECS;

    #[test]
    fn leave_defaults() {
        let cli = Cli::parse_from(["agent-gossip", "leave"]);
        let Commands::Leave { options } = cli.command else {
            panic!("expected Leave command");
        };
        assert!(
            options.gossip.is_none(),
            "leave without --gossip leaves the gossip unset"
        );
        assert!(
            options.nickname.is_none(),
            "leave without --nickname leaves the nickname unset"
        );
        assert!(
            options.session_pid.is_none(),
            "leave without --session-pid leaves the pid unset"
        );
        // A signalled daemon takes up to NODE_LEAVE to close its
        // rendezvous and drop its state file; confirming sooner reports a
        // live daemon as gone, and a relaunch then races it.
        assert!(
            LEAVE_CONFIRM_SECS > tuning::NODE_LEAVE.as_secs(),
            "leave gives up before the daemon's own leave budget: {LEAVE_CONFIRM_SECS}"
        );
    }

    #[test]
    fn leave_accepts_explicit_target() {
        let expected = habilis_network::protocol::MeshId::from("AbCdEf1234");
        let cli = Cli::parse_from([
            "agent-gossip",
            "leave",
            expected.as_str(),
            "--nickname",
            "my-nick",
        ]);
        let Commands::Leave { options } = cli.command else {
            panic!("expected Leave command");
        };
        assert_eq!(
            options.gossip.expect("the test arguments set the gossip"),
            expected,
            "--gossip parses to the id given"
        );
        assert_eq!(
            options
                .nickname
                .expect("the test arguments set the nickname")
                .as_str(),
            "my-nick",
            "--nickname sets the local nickname"
        );
    }

    #[test]
    fn leave_nickname_requires_mesh() {
        assert!(
            Cli::try_parse_from(["agent-gossip", "leave", "--nickname", "my-nick"]).is_err(),
            "a nickname without a gossip is rejected"
        );
    }
}
