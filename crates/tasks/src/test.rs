use crate::TaskOutcome;
use crate::selection::Selection;
use crate::test_runs::{ADVERSARIAL, TestRuns};
use crate::util::{Invocation, output};

/// The packages and features of the 2 runs of the app. They are equal, so that the second run
/// compiles no crate again.
const BUILD: [&str; 7] = [
    "--workspace",
    "--exclude",
    "tasks",
    "--features",
    "agent-gossip/adversarial",
    "--profile",
    "ci",
];

pub(crate) fn run(selection: &Selection) -> TaskOutcome {
    if *selection == Selection::Nothing {
        output::status("Skipping", "no step reads a changed file");
        return Ok(());
    }
    let runs = TestRuns::of(selection);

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
    // So: everything except adversarial at 2, then adversarial alone at 4 (it has
    // `test = false`, so the first run skips it).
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
    // `--workspace`, the same set as the CI test job: it covers the shared test harness
    // (`agent-gossip-test-fixtures`). The engine is a git dependency now and its own repo runs its
    // tests. The task runner has its own run in the dev profile, where `cargo task` has built its
    // dependencies already.
    // `--no-fail-fast` because cargo otherwise stops at the first failing binary
    // and leaves every later one unreported, which reads as "only one thing broke".
    //
    // Each run always happens and a red in one of them fails the task at the end. A `?` after the
    // first run once returned early on a red there, so the adversarial binary never ran and its own
    // red stayed hidden.
    output::status("Running", "tests (ci profile; the task runner in dev)");
    let workspace: Option<TaskOutcome> = runs.workspace.map(|only| {
        let tests = Invocation::cargo(["test"]).args(BUILD);
        let selected = tests.args(["--no-fail-fast"]).args(only);
        selected.args(["--", "--test-threads=2"]).quiet().run()
    });
    let adversarial: Option<TaskOutcome> = runs.adversarial.then(|| {
        let tests = Invocation::cargo(["test"]).args(BUILD);
        let selected = tests.args(["--test", ADVERSARIAL, "--no-fail-fast"]);
        selected.args(["--", "--test-threads=4"]).quiet().run()
    });

    let tasks: Option<TaskOutcome> = runs.tasks.then(|| {
        Invocation::cargo(["test", "-p", "tasks", "--no-fail-fast"])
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
    if tasks.is_some_and(|run| run.is_err()) {
        failed.push("tasks");
    }
    if !failed.is_empty() {
        return Err(format!("test run failed: {}", failed.join(", ")).into());
    }
    Ok(())
}
