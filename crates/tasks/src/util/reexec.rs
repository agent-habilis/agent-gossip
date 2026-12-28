use std::env;

use super::{Invocation, output, repo_root};
use crate::TaskOutcome;

/// Run this same `cargo task` invocation again, with `feature` of the `tasks` crate on. Only a task
/// that needs the feature pays for its dependencies.
pub(crate) fn with_feature(feature: &str) -> TaskOutcome {
    output::rerun(feature);
    let runner = Invocation::cargo(["run", "--quiet", "--manifest-path"])
        .args([repo_root().join("Cargo.toml")])
        .args(["--package", "tasks", "--features", feature, "--"]);
    runner.args(env::args_os().skip(1)).quiet().run()
}
