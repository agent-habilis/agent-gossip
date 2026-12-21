use std::path::PathBuf;

/// The freshly built `agent-gossip` binary under test (never a stale release
/// build, whose output formats may differ).
///
/// Read from the `CARGO_BIN_EXE_agent-gossip` variable that cargo sets in the
/// environment of every integration test of the owning package. The
/// compile-time `env!` form cannot live in this crate: cargo defines it only
/// while compiling the owning package's integration tests and benches, never
/// for a library. A path derived from the test executable is no option
/// either, because cargo's layout of the build directory decides where that
/// executable sits.
///
/// # Panics
///
/// Panics if the variable is missing, which means the caller is not an
/// integration test of `agent-gossip`.
#[must_use]
pub fn bin() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_agent-gossip")
        .map(PathBuf::from)
        .expect("only an integration test of agent-gossip has the path of its binary")
}
