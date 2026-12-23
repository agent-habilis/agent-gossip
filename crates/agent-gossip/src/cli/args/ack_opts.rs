use clap::Parser;

use super::session_address::SessionAddress;

#[derive(Parser, Debug)]
pub(crate) struct AckOpts {
    #[command(flatten)]
    pub session: SessionAddress,

    /// The highest `seq` the session read: the newest event of a `poll --watch` batch whose turn was
    /// delivered, or `missed_before - 1` of a gap it reported. The daemon never moves its read
    /// cursor back, nor past its newest event.
    #[arg(long)]
    pub through: u64,
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use crate::cli::args::{Cli, Commands};

    #[test]
    fn ack_parses_the_session_and_the_seq() {
        let cli = Cli::parse_from([
            "agent-gossip",
            "ack",
            "--gossip",
            "AbCdEf1234",
            "--nickname",
            "my-nick",
            "--through",
            "41",
        ]);
        let Commands::Ack { options } = cli.command else {
            panic!("expected ack");
        };
        assert_eq!(
            options.through, 41,
            "the seq a plugin delivered through is kept"
        );
    }

    #[test]
    fn ack_needs_the_seq() {
        assert!(
            Cli::try_parse_from(["agent-gossip", "ack", "--gossip", "g", "--nickname", "n"])
                .is_err(),
            "an ack with no seq would confirm nothing"
        );
    }
}
