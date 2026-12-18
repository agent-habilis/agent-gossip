use std::path::PathBuf;

/// The freshly built `agent-gossip` binary under test (never a stale release
/// build, whose output formats may differ).
///
/// Read from the *runtime* `CARGO_BIN_EXE_agent-gossip`, which `cargo test` and
/// `cargo bench` set for the process of each test. The compile-time
/// `env!("CARGO_BIN_EXE_agent-gossip")` cannot live in this crate: cargo defines
/// it only while it compiles the owning package's integration tests and benches,
/// never for a library. A path from `current_exe()` depends on the folder
/// layout of cargo, which is not a stable interface. CI runs the executables
/// itself, so its shard step exports the variable from the build's artifact
/// list.
///
/// # Panics
///
/// Panics if `CARGO_BIN_EXE_agent-gossip` is not set.
#[must_use]
pub fn bin() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_agent-gossip")
        .map(PathBuf::from)
        .expect(
            "cargo test sets CARGO_BIN_EXE_agent-gossip; a test executable started by hand needs it \
             in its environment",
        )
}
