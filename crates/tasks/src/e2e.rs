use crate::TaskOutcome;
use crate::util::{Invocation, output, repo_root};

/// The first run needs no hosts file: the `smoke` scenarios, every node on this machine.
const DEFAULT_ARGS: [&str; 2] = ["smoke", "--local"];

/// Build the binary of this tree, then run `e2e/run.ts`. A `--local` run gets that binary through
/// `--bin`, so it tests this tree and not the `agent-gossip` on `PATH`. A run on real hosts uses the
/// binary that each host has installed.
pub(crate) fn run(args: &[String]) -> TaskOutcome {
    let args: Vec<String> = if args.is_empty() {
        DEFAULT_ARGS.map(String::from).to_vec()
    } else {
        args.to_vec()
    };
    let root = repo_root();
    let mut suite = Invocation::new("bun")
        .args([root.join("e2e").join("run.ts")])
        .args(&args);
    if args.iter().any(|arg| arg == "--local") {
        Invocation::cargo(["build", "-p", "agent-gossip"]).run()?;
        let bin = root.join("target").join("debug").join("agent-gossip");
        output::status("Testing", &bin.display().to_string());
        suite = suite.args(["--bin".as_ref(), bin.as_os_str()]);
    }
    suite
        .run()
        .map_err(|error| format!("{error} (the e2e suite needs bun: https://bun.sh)").into())
}
