use std::fs::{self};

use agent_gossip::FileStem;

use crate::test_log_dir;

/// A node's tracing-sink log, distinct from its captured stdout and stderr in `Node::log`.
///
/// Mirrors `agent_gossip::logs::log_file_path`:
/// `<mesh folder>/<nick file name>.tracing.log` under the per-test log dir. Use this to
/// assert on `tracing` output (warn/info) the operator stream never carries.
#[must_use]
pub fn trace_log(mesh: &str, nickname: &str) -> String {
    let path = format!(
        "{}/{}/{}.tracing.log",
        test_log_dir(),
        FileStem::of_mesh(mesh),
        FileStem::of_nickname(nickname)
    );
    fs::read_to_string(path).unwrap_or_default()
}
