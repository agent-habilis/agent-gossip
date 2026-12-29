//! The built task runner against a stand-in for cargo, so no command does real work.

use std::path::PathBuf;
use std::process::{self, Command, Output};
use std::sync::OnceLock;
use std::{env, fs};

/// Prints its arguments and its environment; its clippy fails.
const FAKE_CARGO: &str = "#!/bin/sh\necho \"called $1\"\nenv\n[ \"$1\" != clippy ]\n";

/// The folder of the stand-in. It is written once, before any test starts a process: a fork that
/// runs while a script is open for writing makes the start of the script fail.
fn fake_cargo_dir() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = env::temp_dir().join(format!("tasks-fake-cargo-{}", process::id()));
        fs::create_dir_all(&dir).expect("the temporary folder is writable");
        let cargo = dir.join("cargo");
        fs::write(&cargo, FAKE_CARGO).expect("the new folder is writable");
        fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755))
            .expect("this process owns the file");
        dir
    })
}

fn runner(task: &str) -> Output {
    let old = env::var_os("PATH").expect("cargo test runs with a PATH");
    let mut dirs = vec![fake_cargo_dir().clone()];
    dirs.extend(env::split_paths(&old));
    let with_stand_in =
        env::join_paths(dirs).expect("each folder comes from a PATH or the temp folder");
    let mut command = Command::new(env!("CARGO_BIN_EXE_tasks"));
    command.arg(task);
    command.env("PATH", with_stand_in);
    command.env("CARGO_PKG_NAME", "tasks");
    command
        .output()
        .expect("cargo builds the runner before this test")
}

#[test]
fn a_child_of_the_runner_sees_no_variable_of_cargo_run() {
    let output = runner("fmt");
    let seen = String::from_utf8_lossy(&output.stdout);
    assert!(seen.contains("called fmt"), "the stand-in ran: {seen}");
    assert!(
        !seen.contains("CARGO_PKG_NAME="),
        "main restarts the runner before the first command"
    );
}

#[test]
fn quick_runs_the_tests_after_a_red_clippy_and_fails() {
    let output = runner("quick");
    let seen = String::from_utf8_lossy(&output.stdout);
    assert!(
        seen.contains("called test"),
        "one red hides no other: {seen}"
    );
    assert!(!output.status.success(), "a red clippy is still red");
}
