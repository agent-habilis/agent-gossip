use crate::TaskOutcome;
use crate::util::{Invocation, repo_root};

/// The first run needs no hosts file: the `smoke` scenarios, every node on this machine.
const DEFAULT_ARGS: [&str; 2] = ["smoke", "--local"];

/// Run `e2e/run.ts`. The suite builds agent-gossip from this tree for the platform of each host and
/// copies it there, so this task only passes the args on.
pub(crate) fn run(args: &[String]) -> TaskOutcome {
    let args: Vec<String> = if args.is_empty() {
        DEFAULT_ARGS.map(String::from).to_vec()
    } else {
        args.to_vec()
    };
    let suite = repo_root().join("e2e").join("run.ts");
    let bun = Invocation::new("bun").args([suite]).args(&args);
    bun.run()
        .map_err(|error| format!("{error} (the e2e suite needs bun: https://bun.sh)").into())
}
