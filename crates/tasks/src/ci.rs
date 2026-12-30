use crate::TaskOutcome;
use crate::selection::Selection;
use crate::util::{Invocation, output, repo_root};

pub(crate) fn run(selection: &Selection) -> TaskOutcome {
    if *selection == Selection::Nothing {
        output::status("Skipping", "no step reads a changed file");
        return Ok(());
    }

    let probe = Invocation::new("bun").args(["--version"]).silent();
    if probe.run().is_err() {
        return Err("`cargo task ci` needs bun: https://bun.sh".into());
    }

    output::status("Checking", "formatting");
    crate::fmt::check()?;

    output::status("Running", "clippy");
    crate::lint::run()?;

    output::status("Checking", "that no release build gets arbitrary");
    Invocation::new("bun")
        .args([repo_root().join("scripts/release-graph/release-graph.ts")])
        .run()?;

    // A change of test files only reaches no bench, no doc and no plugin.
    if *selection != Selection::Everything {
        return crate::test::run(selection);
    }

    // `-D warnings` turns the `[workspace.lints.rustdoc]` levels and every other rustdoc warning
    // into an error. `--document-private-items` so a broken link in the doc of a private item
    // fails too: most items of this workspace are private, and rustdoc skips them otherwise.
    // The two features bring in the `harness` shims, whose docs rustdoc skips without them.
    output::status("Running", "rustdoc");
    Invocation::cargo([
        "doc",
        "--workspace",
        "--no-deps",
        "--document-private-items",
        "--features",
        "agent-gossip/bench,agent-gossip/adversarial",
    ])
    .env("RUSTDOCFLAGS", "-D warnings")
    .quiet()
    .run()?;

    // One implementation, not a second copy: `test` owns the profile choice, the
    // per-leg thread counts, and the concurrent split. Forking those here is
    // exactly how the two drifted before.
    //
    // The reliability invariants (ungraceful SIGKILL death, sleep/wake heal
    // recovery, state backfill) run every time — they live in
    // `tests/gossip_network.rs` with shortened eviction timers.
    crate::plugin_test::run_if_claude_present()?;

    crate::test::run(selection)
}
