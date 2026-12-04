use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

/// Per-test-process runtime base for isolated CLI integration tests.
///
/// Prevents tests from sweeping or polluting the operator's live
/// `/tmp/agent-gossip-<uid>` directory. Kept short under `/tmp` so Unix domain
/// socket paths stay well inside the `sun_path` length limit.
#[must_use]
pub fn runtime_base() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = PathBuf::from(format!("/tmp/ag-rt-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        dir
    })
    .clone()
}
