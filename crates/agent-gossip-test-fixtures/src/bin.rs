use std::path::PathBuf;

/// The freshly built `agent-gossip` binary under test (never a stale release
/// build, whose output formats may differ).
///
/// Resolved from the *running* test executable rather than
/// `env!("CARGO_BIN_EXE_agent-gossip")`: cargo defines that variable only while
/// compiling the owning package's integration tests and benches, never for a
/// library — not even a path dev-dependency of that same package — so the
/// compile-time form cannot live in this crate. Where cargo puts a test binary
/// depends on its version: `<target>/<profile>/deps/` before the build-dir
/// layout, `<target>/<profile>/build/<package>/<hash>/out/` with it. The app
/// sits in `<target>/<profile>/`, the nearest folder above the test binary that
/// holds it.
///
/// # Panics
///
/// Panics if the variable is missing, which means the caller is not an
/// integration test of `agent-gossip`.
#[must_use]
pub fn bin() -> PathBuf {
    let exe = std::env::current_exe().expect("path of the running test executable");
    let mut folders = exe.ancestors().skip(1);
    let found = folders.find(|folder| folder.join("agent-gossip").is_file());
    let profile = found.or_else(|| exe.parent()).unwrap_or(&exe);
    profile.join("agent-gossip")
}
