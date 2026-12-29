use crate::TaskOutcome;
use crate::selection::Selection;
use crate::util::{Invocation, output};

const ADVERSARIAL: &str = "adversarial";

pub(crate) fn run(selection: &Selection) -> TaskOutcome {
    // `--test` narrows the run and keeps `--workspace`, so that cargo resolves the features of a
    // full run and builds nothing again.
    let (run_workspace, only, run_adversarial) = match selection {
        Selection::Everything => (true, Vec::new(), true),
        Selection::Nothing => (false, Vec::new(), false),
        Selection::TestTargets(names) => {
            let others = names.iter().filter(|name| *name != ADVERSARIAL);
            let only: Vec<&str> = others.flat_map(|name| ["--test", name]).collect();
            (
                !only.is_empty(),
                only,
                names.iter().any(|name| name == ADVERSARIAL),
            )
        }
    };
    // `--profile ci` (release-derived, LTO off) rather than dev, for two reasons.
    //
    // Speed: debug-built curve/AEAD/hash math is ~10x slower and every test here
    // is handshake-bound, so the profile — not parallelism — is what dominates
    // wall time.
    //
    // Fidelity: it makes a local run match GitHub CI, which already uses this
    // profile. `profile.ci` has `debug_assertions` off, which flips
    // `logging::log_filter`'s base level from `info` to `error`; that divergence
    // once let a log-asserting test pass locally while failing 100% in CI.
    //
    // The trade: the one `debug_assert!` (in `lookup`) no longer fires here.
    //
    // No `cargo build` before the runs: `cargo test` builds the `agent-gossip`
    // bin that the subprocess layer execs, and a plain `cargo build` resolves
    // other features (the dev-dependencies add `test-fixtures` to the engine),
    // so it compiled the engine and the app a second time for nothing.
    //
    // Two runs at different parallelism: the suites want opposite thread counts.
    // The subprocess reliability tests (`gossip_network.rs`: SIGSTOP storms,
    // beacon migration, backfill, flap storms) oversubscribe the host at -j4
    // and starve each other's heal-cadence-gated recovery, so they want -j2. The
    // in-process adversarial suite is the reverse — it needs the worker threads
    // higher parallelism provides to keep its mesh responsive, and flakes at -j2.
    // So: everything except adversarial at 2, then adversarial alone at 4 (it is
    // `required-features`-gated, so the first run skips it).
    //
    // These run **sequentially, and must stay that way.** Splitting them across
    // concurrent processes was tried and reverted: it is not merely -j4 by another
    // name, it is worse — `gossip_network` alongside the other 30 binaries (many
    // of which spawn their own daemons) starved
    // `test_flap_storm_all_rosters_recover` into a real failure. GitHub CI shards
    // these binaries only because each shard gets its own *machine*; locally every
    // leg shares one host. Nor can `gossip_network` be split within itself:
    // `serial_guard()` is a process-local mutex, so two processes of the same
    // binary would each take their own gate and not serialize at all.
    //
    // `--workspace`, the same set as the CI test job: it covers the
    // shared test harness (`agent-gossip-test-fixtures`) and the task runner. The engine is a git
    // dependency now and its own repo runs its tests.
    // `--no-fail-fast` because cargo otherwise stops at the first failing binary
    // and leaves every later one unreported, which reads as "only one thing broke".
    //
    // Both runs always happen and a red in either fails the task at the end. A
    // `?` after the first run once returned early on a red there, so the
    // adversarial binary never ran and its own red stayed hidden.
    output::status("Running", "tests (ci profile)");
    let workspace: Option<TaskOutcome> = run_workspace.then(|| {
        Invocation::cargo(["test", "--workspace", "--profile", "ci", "--no-fail-fast"])
            .args(only)
            .args(["--", "--test-threads=2"])
            .quiet()
            .run()
    });
    let adversarial: Option<TaskOutcome> = run_adversarial.then(|| {
        Invocation::cargo([
            "test",
            "-p",
            "agent-gossip",
            "--features",
            "adversarial",
            "--test",
            ADVERSARIAL,
            "--profile",
            "ci",
            "--no-fail-fast",
            "--",
            "--test-threads=4",
        ])
        .quiet()
        .run()
    });

    let mut failed = Vec::new();
    if workspace.is_some_and(|run| run.is_err()) {
        failed.push("workspace");
    }
    if adversarial.is_some_and(|run| run.is_err()) {
        failed.push("adversarial");
    }
    if !failed.is_empty() {
        return Err(format!("test run failed: {}", failed.join(", ")).into());
    }

    crate::util::sweep_stale_artifacts();
    Ok(())
}
