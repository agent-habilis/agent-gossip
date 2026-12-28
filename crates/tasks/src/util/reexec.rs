use std::env;
use std::ffi::OsStr;

use super::{Invocation, output, repo_root};
use crate::TaskOutcome;

/// Run this same `cargo task` invocation again, with `feature` of the `tasks` crate on. Only a task
/// that needs the feature pays for its dependencies.
pub(crate) fn with_feature(feature: &str) -> TaskOutcome {
    output::rerun(feature);
    let runner = Invocation::cargo(["run", "--quiet", "--manifest-path"])
        .args([repo_root().join("Cargo.toml")])
        .args(["--package", "tasks", "--features", feature]);
    // A cross build starts `current_exe()` again after it fetched zig, and no cargo lock is held at
    // that time. In the shared target directory another `cargo task` could replace that file.
    let runner = if feature == "cross" {
        let target_dir = repo_root().join("target/tooling/runner");
        runner.args([OsStr::new("--target-dir"), target_dir.as_os_str()])
    } else {
        runner
    };
    let task_args = env::args_os().skip(1);
    runner.args(["--"]).args(task_args).quiet().run()
}
