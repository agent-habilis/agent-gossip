use clap::Parser;

use crate::cli::session_key::SessionKey;

/// How a daemon command finds its session files and its owner: from the agent
/// process that runs the command, or from a key that the caller gives.
#[derive(Parser, Debug)]
pub(crate) struct LaunchOpts {
    /// Keep the session files of this daemon in the sessions folder, under the
    /// key of the agent process that runs this command (found by walking the
    /// ancestors of the command; the first one that is not a shell). The daemon
    /// writes the state file `<key>.json`, sends its errors to `<key>.stderr`,
    /// and prints nothing on stdout. The old `<key>.stderr` moves to
    /// `<key>.stderr.prev`.
    #[arg(long, conflicts_with = "state_file")]
    pub managed: bool,

    /// Like `--managed`, with a key that the caller gives: 1 to 128 of
    /// letters, digits, dot, underscore and dash. Use it when the agent has an
    /// id of its own, or when the walk cannot find the agent.
    #[arg(long, value_name = "KEY", conflicts_with = "state_file")]
    pub session: Option<SessionKey>,

    /// Run the daemon detached from the launching process, owned by the agent
    /// process that runs this command (found as `--managed` finds it). Same
    /// as `--owner-pid` with that pid.
    #[arg(long, conflicts_with = "owner_pid")]
    pub detach: bool,
}
