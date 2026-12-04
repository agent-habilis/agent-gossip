use clap::Parser;

use crate::cli::session_key::SessionKey;

#[derive(Parser, Debug)]
pub(crate) struct SessionOpts {
    /// The agent-session process to report for: a daemon counts as this
    /// session's when this pid is among its process ancestors. Defaults to
    /// this command's parent process; agent skills pass their shell's
    /// `$PPID` (the agent process itself). Pid 0 and pid 1 are refused:
    /// init owns every daemon.
    #[arg(long)]
    pub session_pid: Option<u32>,

    /// Act on the daemon that holds this session key (what `create` and `join`
    /// took as `--session`). Without a key or a pid, the anchor is the agent
    /// process that runs this command.
    #[arg(long, value_name = "KEY", conflicts_with = "session_pid")]
    pub session: Option<SessionKey>,
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use crate::cli::args::{Cli, Commands};

    #[test]
    fn session_defaults() {
        let cli = Cli::parse_from(["agent-gossip", "session"]);
        let Commands::Session { options } = cli.command else {
            panic!("expected Session command");
        };
        assert!(
            options.session_pid.is_none(),
            "without --session-pid the option stays unset"
        );
    }

    #[test]
    fn session_accepts_pid() {
        let cli = Cli::parse_from(["agent-gossip", "session", "--session-pid", "42"]);
        let Commands::Session { options } = cli.command else {
            panic!("expected Session command");
        };
        assert_eq!(
            options.session_pid,
            Some(42),
            "--session-pid 42 must parse to 42"
        );
    }
}
