use std::process::Command;

use crate::{bin, runtime_base, test_log_dir};

/// `Command` for the built binary with isolated runtime and log directories.
///
/// Sets `AGENT_GOSSIP_RUNTIME_DIR` and `--log-dir` to per-test-process temp
/// dirs. Use instead of `Command::new(bin())`. (`--log-dir` is a global flag,
/// so it sits before the subcommand here.)
#[must_use]
pub fn test_cmd() -> Command {
    let mut command = Command::new(bin());
    command
        .env("AGENT_GOSSIP_RUNTIME_DIR", runtime_base())
        .arg("--log-dir")
        .arg(test_log_dir());
    command
}
