use std::fs;

use crate::TaskOutcome;
use crate::util::{self, Invocation, output};

/// The fast profile of the edit loop, not the one of the gate.
const PROFILE: &str = "dev";

/// The integration test binaries that start no daemon and wait for no timer.
const QUICK_BINARIES: &[&str] = &[
    "command_help",
    "engine_pin_agreement",
    "log_pins",
    "merge_help",
];

/// Lint and test what an edit of the app reaches first. It is not the gate, so the last line of
/// its output, also of a failure, names what did not run.
pub(crate) fn run(filter: Option<&str>) -> TaskOutcome {
    let note = note(test_binaries()? - QUICK_BINARIES.len(), filter);
    match steps(filter) {
        Ok(()) => {
            output::status("quick:", &note);
            Ok(())
        }
        Err(error) => Err(format!("{error}\nquick: {note}").into()),
    }
}

fn steps(filter: Option<&str>) -> TaskOutcome {
    output::status("Running", "clippy of the libraries and binaries");
    let clippy = Invocation::cargo(["clippy", "--workspace", "--lib", "--bins"]);
    clippy
        .args(["--profile", PROFILE, "--", "-D", "warnings"])
        .quiet()
        .run()?;

    output::status("Running", "unit tests and the binaries with no daemon");
    let binaries = QUICK_BINARIES.iter().flat_map(|name| ["--test", name]);
    let tests = Invocation::cargo(["test", "--workspace", "--lib", "--profile", PROFILE]);
    let selected = tests.args(binaries).args(["--"]).args(filter);
    selected.quiet().run()
}

fn test_binaries() -> Result<usize, std::io::Error> {
    let entries = fs::read_dir(util::repo_root().join("crates/agent-gossip/tests"))?;
    let mut count = 0;
    for entry in entries {
        if entry?
            .path()
            .extension()
            .is_some_and(|extension| extension == "rs")
        {
            count += 1;
        }
    }
    Ok(count)
}

fn note(not_run: usize, filter: Option<&str>) -> String {
    let unit = filter.map_or_else(String::new, |name| {
        format!(" and each unit test outside `{name}`")
    });
    format!("{not_run} test binaries{unit} not run, run `cargo task ci` before a push")
}

#[cfg(test)]
mod tests {
    use super::{self as quick};

    #[test]
    fn the_note_names_what_did_not_run() {
        assert_eq!(
            quick::note(39, None),
            "39 test binaries not run, run `cargo task ci` before a push",
            "the last line of a run without a filter"
        );
        assert_eq!(
            quick::note(39, Some("roster")),
            "39 test binaries and each unit test outside `roster` not run, run `cargo task ci` before a push",
            "a filter leaves out unit tests too"
        );
    }
}
