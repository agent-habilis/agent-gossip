use crate::TaskOutcome;
use crate::test_runs::ADVERSARIAL;
use crate::util::Invocation;

pub(crate) fn run() -> TaskOutcome {
    // `--features adversarial` so the adversarial suite + shim are linted too
    // (they are `required-features`-gated, else clippy skips them). The suite also has
    // `test = false`, so `--all-targets` skips it and a second run names it. Without the feature, code reachable only
    // under the feature (e.g. `Message::new_state`, the extra `handle_session_request`
    // arms and their gated `expect`) trips false dead-code / too-many-lines errors.
    // The feature stays qualified (`agent-gossip/adversarial`) because a
    // workspace-wide invocation makes a bare feature name ambiguous.
    //
    // `agent-gossip/bench` for the bench shim and the divan benches, which no other step compiles.
    // A change to the engine API broke them unseen once. An item that only the bench shim uses is
    // not dead code here: the CI `test` job fails on it, because it builds the lib without `bench`
    // and with `-D warnings`.
    //
    // `tasks/app` and `tasks/cross` for the same reason: the code behind them is linted only here
    // and in the CI clippy job.
    //
    // `--workspace`: clippy lints only the packages it is given. Naming the app
    // left the engine, the transport and the template crates compiled as
    // dependencies but never linted.
    for targets in [&["--all-targets"][..], &["--test", ADVERSARIAL]] {
        Invocation::cargo(["clippy", "--workspace"])
            .args(targets)
            .args([
                "--features",
                "agent-gossip/adversarial,agent-gossip/bench,tasks/app,tasks/cross",
                "--",
                "-D",
                "warnings",
            ])
            .quiet()
            .run()?;
    }
    Ok(())
}
