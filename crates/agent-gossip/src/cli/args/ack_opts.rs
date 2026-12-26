use clap::Parser;

use super::session_address::SessionAddress;
use crate::a2a::cursor::Cursor;

#[derive(Parser, Debug)]
pub(crate) struct AckOpts {
    #[command(flatten)]
    pub session: SessionAddress,

    /// The `confirm` of a `poll --push` answer whose turn was delivered, or whose gap was
    /// reported. The daemon never moves its read cursor back, and a cursor of another daemon
    /// confirms nothing.
    #[arg(long)]
    pub through: Cursor,
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use crate::cli::args::{Cli, Commands};

    #[test]
    fn ack_parses_the_session_and_the_cursor() {
        let cli = Cli::parse_from([
            "agent-gossip",
            "ack",
            "--gossip",
            "AbCdEf1234",
            "--nickname",
            "my-nick",
            "--through",
            "000000000000001f.41",
        ]);
        let Commands::Ack { options } = cli.command else {
            panic!("expected ack");
        };
        assert_eq!(
            options.through.to_string(),
            "000000000000001f.41",
            "the cursor a plugin delivered through is kept"
        );
    }

    #[test]
    fn ack_takes_no_bare_number() {
        let args = [
            "agent-gossip",
            "ack",
            "--gossip",
            "g",
            "--nickname",
            "n",
            "--through",
            "41",
        ];
        assert!(
            Cli::try_parse_from(args).is_err(),
            "a number names no daemon"
        );
    }

    #[test]
    fn ack_needs_the_cursor() {
        assert!(
            Cli::try_parse_from(["agent-gossip", "ack", "--gossip", "g", "--nickname", "n"])
                .is_err(),
            "an ack with no cursor would confirm nothing"
        );
    }
}
