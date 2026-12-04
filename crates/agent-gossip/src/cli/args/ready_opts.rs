//! `ready` command args: block until a backgrounded `create`/`join`
//! daemon reports — via its `--state-file` `ready` flag — that it is
//! serving, then exit. A gate for the CLI-polling fallback: launch the
//! daemon backgrounded, `agent-gossip ready` on the same `--state-file`,
//! then `poll`. On success the gate prints `{gossip,name,nickname}`, so the
//! caller need not parse the file itself.

use clap::Parser;

use crate::cli::session_key::SessionKey;

#[derive(Parser, Debug)]
pub(crate) struct ReadyOpts {
    /// Path to the daemon's --state-file. Pass the SAME path you gave
    /// `create`/`join`. `ready` blocks until that file reports the daemon
    /// is serving, then exits 0 (non-zero on timeout). A start that failed
    /// ends the wait at once, with the error of the daemon, if this `ready`
    /// began within 2 s of the failure. A `ready` that began later waits its limit.
    #[arg(long, required_unless_present_any = ["managed", "session"])]
    pub state_file: Option<std::path::PathBuf>,

    /// Wait for the daemon of the agent that runs this command (`create` and
    /// `join` took `--managed`). The key is the pid of that agent. On failure
    /// the session's `.stderr` file goes to stderr.
    #[arg(long, conflicts_with = "state_file")]
    pub managed: bool,

    /// Like `--managed`, with the key that `create` or `join` took as `--session`.
    #[arg(long, value_name = "KEY", conflicts_with = "state_file")]
    pub session: Option<SessionKey>,

    /// The model that runs this agent. With `--harness` or alone, `ready`
    /// also reports the agent in the meta channel: nickname, host, cwd,
    /// `status: idle`, and the model and harness that are given. A flag that
    /// is absent leaves its key out.
    #[arg(long)]
    pub model: Option<String>,

    /// The product that hosts this agent (`Claude Code`, `Codex`, ...). See `--model`.
    #[arg(long)]
    pub harness: Option<String>,

    /// Max seconds to wait for the daemon to start serving before giving up.
    #[arg(long, default_value_t = habilis_network::runtime::tuning::READY_MAX.as_secs())]
    pub timeout_secs: u64,
}
