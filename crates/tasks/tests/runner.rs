//! The built task runner against a stand-in for cargo, so no command does real work.

use std::path::PathBuf;
use std::process::{self, Command, Output};
use std::sync::Mutex;
use std::{env, fs};

/// Prints its arguments and its environment; its clippy fails.
const FAKE_CARGO: &str = "#!/bin/sh\necho \"called $1\"\n/usr/bin/env\n[ \"$1\" != clippy ]\n";

/// A new folder that holds only the stand-in, removed on drop.
struct FakeCargo {
    dir: PathBuf,
}

impl FakeCargo {
    fn new(name: &str) -> Self {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = env::temp_dir().join(format!("tasks-fake-cargo-{}-{name}", process::id()));
        fs::create_dir(&dir).expect("an old folder could hold another cargo");
        let fake = Self { dir };
        let cargo = fake.dir.join("cargo");
        fs::write(&cargo, FAKE_CARGO).expect("the new folder is writable");
        fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755))
            .expect("this process owns the file");
        fake
    }
}

impl Drop for FakeCargo {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.dir));
    }
}

fn runner(task: &str) -> Output {
    // A fork that runs while a script is open for writing makes the start of the script fail.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _turn = ONE_AT_A_TIME
        .lock()
        .expect("no assert runs while a test has the turn");
    let fake = FakeCargo::new(task);
    let mut command = Command::new(env!("CARGO_BIN_EXE_tasks"));
    command.arg(task);
    // No other folder: with a stand-in that does not start, the real cargo would change the tree.
    command.env("PATH", &fake.dir);
    command.env("CARGO_PKG_NAME", "tasks");
    command.env("CARGO_MANIFEST_DIR", &fake.dir);
    command
        .output()
        .expect("cargo builds the runner before this test")
}

#[test]
fn a_child_of_the_runner_sees_no_variable_of_cargo_run() {
    let output = runner("fmt");
    let seen = String::from_utf8_lossy(&output.stdout);
    assert!(seen.contains("called fmt"), "the stand-in ran: {seen}");
    for name in ["CARGO_PKG_NAME=", "CARGO_MANIFEST_DIR="] {
        assert!(
            !seen.contains(name),
            "ring builds again when {name} differs, so main restarts before the first command"
        );
    }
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
