use std::path::PathBuf;
use std::sync::OnceLock;

/// Per-test-process runtime base for isolated CLI integration tests.
///
/// Prevents tests from sweeping or polluting the operator's live
/// `/tmp/agent-gossip-<uid>` directory. Kept short under `/tmp` so Unix domain
/// socket paths stay well inside the `sun_path` length limit, and created
/// private (`0o700`) via `ensure_runtime_base`.
///
/// # Panics
///
/// Panics if `/tmp/ag-rt-<pid>` cannot be created or secured as `0o700` owned
/// by this user.
#[must_use]
pub fn runtime_base() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = PathBuf::from(format!("/tmp/ag-rt-{}", std::process::id()));
        habilis_network::util::ensure_runtime_base(&dir)
            .expect("the test runtime base must be private and owned by this user");
        dir
    })
    .clone()
}
