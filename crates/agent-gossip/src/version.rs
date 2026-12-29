/// This build's stamp: **this** crate's version plus the engine's git stamp.
///
/// For example `"0.7.2 (90103e5 dirty:false)"` for a release build. A dev and a ci build say
/// `"0.7.2 (dev)"`. Every version surface reads it —
/// `--version`, `doctor`, the `ready` event, MCP `gossip_version`, and the A2A
/// card peers see — so they can never disagree.
///
/// Not the engine's ready-made `VERSION`, and not its `GIT_STAMP` either. Its
/// version leads with the *engine* crate's number, which shipped as a
/// stale-looking `0.5.0` on a `0.7.2` binary; and since the engine moved to the
/// separate `habilis-network` repo, its stamp names a commit that does not exist in this
/// history. Both halves are this crate's own: the number from `CARGO_PKG_VERSION`,
/// the stamp from `build.rs` (see `emit_git_stamp`).
#[must_use]
pub fn version() -> &'static str {
    #[cfg(commit_stamp)]
    let version = concat!(
        env!("CARGO_PKG_VERSION"),
        " (",
        env!("VERGEN_GIT_SHA"),
        " dirty:",
        env!("VERGEN_GIT_DIRTY"),
        ")"
    );
    #[cfg(not(commit_stamp))]
    let version = concat!(env!("CARGO_PKG_VERSION"), " (dev)");
    version
}

#[cfg(test)]
mod tests {
    use super::version;

    fn after_the_number() -> Option<&'static str> {
        version().strip_prefix(env!("CARGO_PKG_VERSION"))
    }

    #[cfg(commit_stamp)]
    #[test]
    fn a_build_that_can_ship_names_its_commit() {
        let stamp = after_the_number();
        assert!(
            stamp.is_some_and(|stamp| stamp.contains(" dirty:")),
            "a released binary is traced by its commit: {stamp:?}"
        );
    }

    #[cfg(not(commit_stamp))]
    #[test]
    fn a_dev_build_names_no_commit() {
        assert_eq!(
            after_the_number(),
            Some(" (dev)"),
            "a commit in the stamp compiles the crate again after each commit"
        );
    }
}
