use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::{env, fs, io, thread};

use crate::TaskOutcome;
use crate::util::{self, Invocation, output};

/// The fast profile of the edit loop, not the one of the gate.
const PROFILE: &str = "dev";

const TEST_DIR: &str = "crates/agent-gossip/tests";

/// Clippy has its own build folder, because cargo lets 1 command at a time use a folder.
const CLIPPY_TARGET: &str = "quick-clippy";

/// Past this size the folder goes, because no cleanup removes old builds from it. The limit is a
/// size, not an age: the first check in a new folder takes about 85 s.
const CLIPPY_TARGET_MAX_BYTES: u64 = 3 << 30;

/// The test programs that start no daemon. They are file names, so that `--changed` sees that a
/// crate reads these files and runs the tests of the task runner for an edit of one of them.
const QUICK_PROGRAMS: &[&str] = &[
    "a2a_artifact_args.rs",
    "a2a_call_args.rs",
    "a2a_status_args.rs",
    "command_help.rs",
    "engine_pin_agreement.rs",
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

    let folder = clippy_target();
    output::status(
        "Running",
        "clippy of the libraries and binaries too; its output comes at the end",
    );
    let (tested, (stdout, stderr, lint)) = thread::scope(|scope| {
        let lint = scope.spawn(|| clean_and_lint(&folder));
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

/// In the target folder that cargo uses, so that `CARGO_TARGET_DIR` moves this folder too.
fn clippy_target() -> PathBuf {
    let target = env::var_os("CARGO_TARGET_DIR").map_or_else(|| "target".into(), PathBuf::from);
    util::repo_root().join(target).join(CLIPPY_TARGET)
}

fn remove_if_larger(folder: &Path, max_bytes: u64) -> io::Result<()> {
    if folder.exists() && size(folder)? > max_bytes {
        fs::remove_dir_all(folder)?;
    }
    Ok(())
}

/// The bytes of the files in `folder` and below it. A link counts as itself.
fn size(folder: &Path) -> io::Result<u64> {
    let mut bytes = 0;
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        bytes += if metadata.is_dir() {
            size(&entry.path())?
        } else {
            metadata.len()
        };
    }
    Ok(bytes)
}

/// Clippy, after the cleanup of its folder.
fn clean_and_lint(folder: &Path) -> (Vec<u8>, Vec<u8>, Result<(), String>) {
    // Held until clippy ends.
    let in_use = clean_unused(folder);
    if let Err(error) = &in_use {
        warn_no_cleanup(folder, error);
    }
    clippy(folder).hold()
}

/// A cleanup is no check, so its failure stops nothing.
fn warn_no_cleanup(folder: &Path, error: &io::Error) {
    let folder = folder.display();
    output::status_on_stderr("Warning", &format!("no cleanup of {folder}: {error}"));
}

/// Removes a folder past its size if no `quick` uses it, and returns the lock that says that
/// this run uses it. The lock is beside the folder.
fn clean_unused(folder: &Path) -> io::Result<File> {
    folder.parent().map_or(Ok(()), fs::create_dir_all)?;
    let lock = File::create(folder.with_extension("lock"))?;
    match lock.try_lock() {
        Ok(()) => {
            // Not `?`: this run uses the folder also when the removal fails.
            if let Err(error) = remove_if_larger(folder, CLIPPY_TARGET_MAX_BYTES) {
                warn_no_cleanup(folder, &error);
            }
            lock.unlock()?;
        }
        Err(TryLockError::WouldBlock) => {}
        Err(TryLockError::Error(error)) => return Err(error),
    }
    // Waits only while another run removes the folder.
    lock.lock_shared()?;
    Ok(lock)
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
    fn a_folder_past_its_size_is_removed_and_a_smaller_one_stays() {
        let folder = std::env::temp_dir().join(format!("tasks-size-{}", std::process::id()));
        fs::create_dir_all(folder.join("deep/er")).expect("the temp folder is writable");
        fs::write(folder.join("deep/er/unit"), [0; 100]).expect("the new folder is writable");
        fs::write(folder.join("unit"), [0; 100]).expect("the new folder is writable");

        quick::remove_if_larger(&folder, 200).expect("the folder is ours");
        assert!(folder.exists(), "200 bytes are not past 200");
        quick::remove_if_larger(&folder, 199).expect("the folder is ours");
        assert!(!folder.exists(), "the files in the folders below count too");
        quick::remove_if_larger(&folder, 199).expect("a first run has no folder");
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
