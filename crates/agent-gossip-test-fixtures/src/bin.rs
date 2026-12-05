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
/// `agent-gossip`: the profile directory in both. The search stops at the
/// target folder, which cargo marks with a `.rustc_info.json` or a
/// `CACHEDIR.TAG` file, so a binary of the same name outside the build is never
/// taken.
///
/// # Panics
///
/// Panics if the OS cannot report the path of the running executable, or if no
/// directory of the target folder above it holds the binary.
#[must_use]
pub fn bin() -> PathBuf {
    let exe = std::env::current_exe().expect("path of the running test executable");
    let mut found: Option<PathBuf> = None;
    for dir in exe.ancestors().skip(1) {
        let candidate = dir.join("agent-gossip");
        if candidate.is_file() {
            found = Some(candidate);
            break;
        }
        if is_target_folder(dir) {
            break;
        }
    }
    found.expect("the test build produced the agent-gossip binary in the target folder")
}

fn is_target_folder(dir: &std::path::Path) -> bool {
    dir.join(".rustc_info.json").is_file() || dir.join("CACHEDIR.TAG").is_file()
}
