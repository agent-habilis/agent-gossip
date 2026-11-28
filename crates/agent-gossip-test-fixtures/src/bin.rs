use std::path::PathBuf;

/// The freshly built `agent-gossip` binary under test (never a stale release
/// build, whose output formats may differ).
///
/// Resolved from the *running* test executable rather than
/// `env!("CARGO_BIN_EXE_agent-gossip")`: cargo defines that variable only while
/// compiling the owning package's integration tests and benches, never for a
/// library — not even a path dev-dependency of that same package — so the
/// compile-time form cannot live in this crate. libtest puts the test binary
/// at `<target>/<profile>/deps/<name>-<hash>` in the old layout and at
/// `<target>/<profile>/build/<package>/<hash>/out/<name>-<hash>` in the new
/// one, so the app is the nearest ancestor directory that holds a file named
/// `agent-gossip`: the profile directory in both.
///
/// # Panics
///
/// Panics if the OS cannot report the path of the running executable, or if no
/// ancestor of it holds the binary.
#[must_use]
pub fn bin() -> PathBuf {
    let exe = std::env::current_exe().expect("path of the running test executable");
    let ancestors = exe.ancestors().skip(1);
    let mut candidates = ancestors.map(|dir| dir.join("agent-gossip"));
    let found: Option<PathBuf> = candidates.find(|candidate| candidate.is_file());
    found.expect("the test build produced the agent-gossip binary above the test executable")
}
