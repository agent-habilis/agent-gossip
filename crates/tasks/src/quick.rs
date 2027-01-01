use std::path::Path;
use std::{fs, io, thread};

use crate::TaskOutcome;
use crate::util::{self, Invocation, output};

/// The fast profile of the edit loop, not the one of the gate.
const PROFILE: &str = "dev";

const TEST_DIR: &str = "crates/agent-gossip/tests";

/// Clippy has its own build folder, because cargo lets 1 command at a time use a folder.
pub(crate) const CLIPPY_TARGET: &str = "quick-clippy";

/// The test programs that start no daemon. They are file names, so that `--changed` sees that a
/// crate reads these files and runs the tests of the task runner for an edit of one of them.
const QUICK_PROGRAMS: &[&str] = &[
    "a2a_artifact_args.rs",
    "a2a_call_args.rs",
    "a2a_status_args.rs",
    "command_help.rs",
    "engine_pin_agreement.rs",
    "git_stamp.rs",
    "install_contract.rs",
    "log_pins.rs",
    "man_contract.rs",
    "merge_help.rs",
    "self_migrate.rs",
];

/// Lint and test what an edit of the app reaches first. It is not the gate, so the last line of
/// its output, also of a failure, names what did not run.
pub(crate) fn run(filter: Option<&str>) -> TaskOutcome {
    let note = note(test_programs()? - QUICK_PROGRAMS.len(), filter);
    match steps(filter) {
        Ok(()) => {
            output::status("quick", &note);
            Ok(())
        }
        Err(error) => Err(format!("{error}\nquick {note}").into()),
    }
}

/// Both steps always run, so that a red in one hides no red in the other.
fn steps(filter: Option<&str>) -> TaskOutcome {
    use std::io::Write as _;

    let folder = util::workspace()?.target.join(CLIPPY_TARGET);
    output::status(
        "Running",
        "clippy of the libraries and binaries too; its output comes at the end",
    );
    let (tested, (stdout, stderr, lint)) = thread::scope(|scope| {
        let lint = scope.spawn(|| clippy(&folder).hold());
        let tested = test(filter).map_err(|error| error.to_string());
        (
            tested,
            lint.join().expect("the thread only waits for cargo"),
        )
    });
    let mut failed = Vec::new();
    for (step, run) in [("clippy", lint), ("tests", tested)] {
        if let Err(error) = run {
            failed.push(format!("{step} ({error})"));
        }
    }
    // A reader can leave, as `head` does. That must hide no output and no red step.
    output::status_on_stderr("Ran", "clippy of the libraries and binaries");
    let shown = anstream::stderr().write_all(&stderr);
    let written = anstream::stdout().write_all(&stdout);
    if !failed.is_empty() {
        return Err(format!("quick failed: {}", failed.join(", ")).into());
    }
    Ok(shown.and(written)?)
}

fn clippy(folder: &Path) -> Invocation {
    let clippy = Invocation::cargo(["clippy", "--workspace", "--lib", "--bins"]);
    // The output goes to a pipe, so cargo must be told to keep the color.
    clippy
        .args(["--profile", PROFILE, "--color", "always", "--target-dir"])
        .args([folder])
        .args(["--", "-D", "warnings"])
        .quiet()
}

fn test(filter: Option<&str>) -> TaskOutcome {
    output::status("Running", "unit tests and the programs with no daemon");
    if let Some(name) = filter {
        // libtest passes when a filter matches nothing, which reads as a green test.
        let listed = tests(&[name, "--list"]).read()?;
        if !lists_a_test(&listed) {
            return Err(format!("no test of quick has `{name}` in its name").into());
        }
    }
    let selected: Vec<&str> = filter.into_iter().collect();
    tests(&selected).run()
}

fn tests(libtest_args: &[&str]) -> Invocation {
    let programs = QUICK_PROGRAMS
        .iter()
        .flat_map(|file| ["--test", file.trim_end_matches(".rs")]);
    let cargo = Invocation::cargo(["test", "--workspace", "--lib", "--profile", PROFILE]);
    let selected = cargo.args(["--no-fail-fast"]).args(programs);
    selected.args(["--"]).args(libtest_args).quiet()
}

/// A daemon starts from a fixture, or from `test_cmd` with a command that stays.
#[cfg(test)]
fn starts_a_daemon(source: &str) -> bool {
    let fixtures = ["Node::", "InProcNode", "serial_guard"];
    let code: String = source.split_whitespace().collect();
    let stays = |command: &&str| {
        let calls = [format!("[\"{command}\""), format!("arg(\"{command}\")")];
        calls.iter().any(|call| code.contains(call))
    };
    let by_fixture = fixtures.iter().any(|fixture| source.contains(fixture));
    let by_command = source.contains("test_cmd") && ["create", "join", "topic"].iter().any(stays);
    by_fixture || by_command
}

pub(crate) fn lists_a_test(list: &str) -> bool {
    list.lines().any(|line| line.ends_with(": test"))
}

fn test_programs() -> Result<usize, io::Error> {
    let entries = fs::read_dir(util::repo_root().join(TEST_DIR))?;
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

fn note(other_programs: usize, filter: Option<&str>) -> String {
    let filtered = filter.map_or_else(String::new, |name| {
        format!("each test without `{name}` in its name, ")
    });
    format!(
        "is not the gate: {filtered}fmt, clippy of tests, benches and features, doc, plugins, \
         tasks tests and {other_programs} other test programs did not run; run cargo task ci \
         before a push"
    )
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{self as quick};
    use crate::util;

    #[test]
    fn each_quick_program_exists_and_starts_no_daemon() {
        for file in quick::QUICK_PROGRAMS {
            let path = util::repo_root().join(quick::TEST_DIR).join(file);
            let source = fs::read_to_string(&path).expect("each listed program has its file");
            assert!(
                !quick::starts_a_daemon(&source),
                "{file} can leave a process behind, and quick sets no time limit"
            );
        }
    }

    #[test]
    fn a_program_that_starts_a_daemon_with_test_cmd_is_refused() {
        let directory = util::repo_root().join(quick::TEST_DIR).join("directory.rs");
        let source = fs::read_to_string(directory).expect("the program with 2 daemons");
        assert!(
            quick::starts_a_daemon(&source),
            "the list would else take a program that leaves processes behind"
        );
    }

    #[test]
    fn a_filter_that_matches_no_test_lists_none() {
        assert!(!quick::lists_a_test("\n0 tests, 0 benchmarks\n"), "no name");
        assert!(
            quick::lists_a_test("roster::counts: test\n\n1 test, 0 benchmarks\n"),
            "1 name"
        );
    }

    #[test]
    fn the_note_names_what_did_not_run() {
        assert_eq!(
            quick::note(37, None),
            "is not the gate: fmt, clippy of tests, benches and features, doc, plugins, tasks \
             tests and 37 other test programs did not run; run cargo task ci before a push",
            "the last line of a run without a filter"
        );
        assert!(
            quick::note(37, Some("roster"))
                .starts_with("is not the gate: each test without `roster` in its name, fmt"),
            "a filter leaves out tests too"
        );
    }
}
