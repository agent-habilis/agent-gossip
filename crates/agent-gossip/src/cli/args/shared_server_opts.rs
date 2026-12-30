//! `SharedServerOpts` — the option group flattened into the long-running
//! daemon commands (`create`, `join`, `topic`). Holds only genuinely-local,
//! per-process settings; lookup selection is a gossip-wide property carried in
//! the id (see `create`'s `LookupArgs`). The hidden knobs live in
//! [`TuningOpts`] so a command that needs the tuning
//! but not the daemon flags (`discover`) can take just those.

use clap::Parser;
use clap::builder::{PossibleValuesParser, TypedValueParser};
use habilis_network::runtime::MemberRole;
use habilis_network::util::tuning as defaults;

use super::tuning_opts::TuningOpts;

/// Shared options for the daemon commands.
#[derive(Parser, Debug)]
pub(crate) struct SharedServerOpts {
    /// Suppress self-authored messages from stdout, for a consumer that renders them itself
    #[arg(long, default_value_t = false)]
    pub filter_self: bool,

    /// Cap on direct connections, gossip neighbors included. The lowest value
    /// is 8: a lower value is an error at start. If the transport
    /// policy has multihop and a route is known, a peer past the cap is reached
    /// through a connected peer. Pinned and extra connections fit up to twice
    /// this value.
    #[arg(long, default_value_t = defaults::MAX_CONNECTIONS)]
    pub max_connections: usize,

    /// Serve the A2A JSON-RPC 2.0 binding on 127.0.0.1 (off by default).
    ///
    /// Optional value = the TCP port; omit it (or pass 0) for an
    /// OS-assigned port. The bound port and the per-daemon bearer token are
    /// written to the session state file and the `ready` event
    /// (`a2a_port`), so a local A2A client can discover both. The card is
    /// served unauthenticated at `/.well-known/agent-card.json`; every
    /// JSON-RPC call requires `Authorization: Bearer <token>`. A request
    /// whose `Host` header is not `127.0.0.1` or `localhost` gets 403,
    /// which defeats DNS rebinding.
    #[arg(long = "a2a-serve", num_args = 0..=1, default_missing_value = "0")]
    pub a2a_serve: Option<u16>,

    /// Override the session state-file path. The daemon writes
    /// `{gossip, name, nickname, peer_count, ready, last_updated}` to a
    /// JSON file on every peer-set change and a ~10s heartbeat, and deletes it
    /// on clean shutdown — for external tools (e.g. a shell statusline) to
    /// render live count + liveness without IPC. Defaults to
    /// `<runtime-base>/<mesh-prefix>/<nick>.state.json` (beside the socket +
    /// log); pass this to write elsewhere instead. `leave` and `session` find
    /// the daemon through its record in the registry, which names this file.
    /// If the daemon dies without cleaning up (SIGKILL, power loss), the stale
    /// state file is swept by the next `leave`, directory browse, or daemon startup
    /// (while `.key` and `.run` stay for crash-restart); an explicit `leave`
    /// removes `.key` and `.run` once the daemon stops.
    #[arg(long)]
    pub state_file: Option<std::path::PathBuf>,

    /// The agent session this daemon belongs to: the pid of the agent process.
    /// The daemon records it, with its start time, in its state file, so
    /// `session`, `leave` and the MCP server find the daemons of a session by
    /// that record. The daemon stops within seconds after the process exits.
    #[arg(long, value_name = "PID")]
    pub session_pid: Option<u32>,

    /// Run the daemon in its own session, apart from the launcher. The launcher
    /// waits until the daemon serves, prints its identity as one JSON line
    /// (`gossip`, `name`, `nickname`, `pubkey`, `pid`, ...) and exits 0, or
    /// prints why the start failed and exits non-zero. Use it where the agent
    /// cannot hold a long-running process, such as a tool call with a time
    /// limit.
    #[arg(long, requires = "session_pid", default_value_t = false)]
    pub detach: bool,

    /// Internal: this process is the daemon that the `--detach` launcher with
    /// this pid started.
    #[arg(long, hide = true, value_name = "PID", conflicts_with = "detach")]
    pub launcher_pid: Option<u32>,

    /// Internal: read the room password from stdin so it never appears in argv.
    #[arg(long, hide = true, default_value_t = false)]
    pub password_stdin: bool,

    /// `observer` is a member that carries the mesh and reads it, and writes nothing in it.
    #[arg(
        long,
        hide = true,
        default_value = "member",
        value_parser = PossibleValuesParser::new(["member", "observer"]).map(|name| role_of(&name)),
        requires = "session_pid",
        conflicts_with = "a2a_serve"
    )]
    pub role: MemberRole,

    #[command(flatten)]
    pub tuning: TuningOpts,
}

/// The role of a name that the parser let through.
fn role_of(name: &str) -> MemberRole {
    if name == "observer" {
        MemberRole::Observer
    } else {
        MemberRole::Member
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use crate::cli::args::{Cli, Commands};

    #[test]
    fn the_daemon_commands_default_to_16_direct_connections() {
        let cli = Cli::try_parse_from(["agent-gossip", "create"]).expect("a bare create parses");
        let Commands::Create { options } = cli.command else {
            panic!("expected Create command");
        };
        assert_eq!(
            options.shared.max_connections, 16,
            "the flag defaults to 16 direct connections"
        );
    }
}
