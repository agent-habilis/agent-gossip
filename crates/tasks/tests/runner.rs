//! The built task runner against a stand-in for cargo, so no command does real work.

use std::io::{BufRead as _, BufReader};
use std::path::PathBuf;
use std::process::{self, Child, Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

/// Prints its arguments and its environment, and 1 line on stderr. The subcommand that `FAKE_RED`
/// names fails. With `FAKE_STAY` set, it notes its process id beside itself and stays. With
/// `FAKE_WAIT` set, `test` waits for the file `go` beside it.
const FAKE_CARGO: &str = "#!/bin/sh\n\
    if [ -n \"$FAKE_STAY\" ]; then echo $$ > \"$0.$1.pid\"; exec /bin/sleep 60; fi\n\
    if [ -n \"$FAKE_WAIT\" ] && [ $1 = test ]; then while [ ! -e \"$0.go\" ]; do /bin/sleep 0.02; done; fi\n\
    echo \"diagnostic of $1\" >&2\n\
    echo \"called $1\"\n\
    /usr/bin/env\n\
    [ \"$1\" != \"$FAKE_RED\" ]\n";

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

fn command(fake: &FakeCargo, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tasks"));
    command.args(args);
    // No other folder: with a stand-in that does not start, the real cargo would change the tree.
    command.env("PATH", &fake.dir);
    command.env("CARGO_PKG_NAME", "tasks");
    command.env("CARGO_MANIFEST_DIR", &fake.dir);
    command
}

/// A fork that runs while a script is open for writing makes the start of the script fail.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn turn() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME
        .lock()
        .expect("a red test that had the turn makes the others red")
}

fn runner(args: &[&str], red: &str) -> Output {
    let _turn = turn();
    let fake = FakeCargo::new(&format!("{red}-{}", args.join("-")));
    command(&fake, args)
        .env("FAKE_RED", red)
        .output()
        .expect("cargo builds the runner before this test")
}

/// The lines that a test reads. The rest of the environment can hold a token, so no failure
/// message prints it.
fn calls_and_variables(output: &Output) -> String {
    let printed = String::from_utf8_lossy(&output.stdout);
    let kept = ["called ", "CARGO_PKG_NAME=", "CARGO_MANIFEST_DIR="];
    let is_kept = |line: &&str| kept.iter().any(|start| line.starts_with(start));
    let lines: Vec<&str> = printed.lines().filter(is_kept).collect();
    lines.join("\n")
}

#[test]
fn a_child_of_the_runner_sees_no_variable_of_cargo_run() {
    let seen = calls_and_variables(&runner(&["fmt"], ""));
    assert_eq!(
        seen, "called fmt",
        "ring builds again when a variable differs, so main restarts before the first command"
    );
}

/// Runs `quick` with 1 red step and returns what failed, after it saw both steps run.
fn quick_with_a_red(step: &str) -> String {
    let output = runner(&["quick"], step);
    let seen = calls_and_variables(&output);
    assert_eq!(
        seen, "called test\ncalled clippy",
        "one red hides no other, and clippy is held back until the tests end"
    );
    assert!(!output.status.success(), "a red {step} is still red");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn a_red_clippy_with_green_tests_fails_and_names_clippy_only() {
    let errors = quick_with_a_red("clippy");
    assert!(errors.contains("clippy ("), "the red step: {errors}");
    assert!(
        errors.contains("diagnostic of clippy"),
        "a red step with no diagnostic helps nobody: {errors}"
    );
    assert!(!errors.contains("tests ("), "the green step: {errors}");
}

#[test]
fn red_tests_with_a_green_clippy_fail_and_name_the_tests_only() {
    let errors = quick_with_a_red("test");
    assert!(errors.contains("tests ("), "the red step: {errors}");
    assert!(!errors.contains("clippy ("), "the green step: {errors}");
}

#[test]
fn quick_says_at_its_start_that_the_clippy_output_comes_at_the_end() {
    let output = runner(&["quick"], "");
    let printed = String::from_utf8_lossy(&output.stdout);
    let before_the_steps = printed.split("called ").next().unwrap_or_default();
    assert!(
        before_the_steps.contains("its output comes at the end"),
        "a silent clippy looks like no clippy: {before_the_steps}"
    );
}

/// As in `cargo task quick | head`: the reader of stdout leaves while the tests run.
#[test]
fn a_closed_stdout_hides_no_red_clippy() {
    let _turn = turn();
    let fake = FakeCargo::new("closed-stdout");
    let mut quick = command(&fake, &["quick"]);
    quick.env("FAKE_RED", "clippy").env("FAKE_WAIT", "1");
    quick.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut runner = quick
        .spawn()
        .expect("cargo builds the runner before this test");
    let stdout = runner.stdout.take().expect("piped above");
    let started = BufReader::new(stdout)
        .lines()
        .map_while(Result::ok)
        .any(|line| line.contains("unit tests"));
    assert!(started, "the runner says that the tests start");
    fs::write(fake.dir.join("cargo.go"), "").expect("the new folder is writable");
    let output = runner.wait_with_output().expect("the runner is a child");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(
        errors.contains("diagnostic of clippy"),
        "its output: {errors}"
    );
    assert!(errors.contains("clippy ("), "its name: {errors}");
}

/// The process group of a runner, ended also when an assertion fails.
struct Group(Child);

impl Drop for Group {
    fn drop(&mut self) {
        signal("KILL", &format!("-{}", self.0.id()));
        drop(self.0.wait());
    }
}

fn wait_for<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(found) = probe() {
            return found;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "no {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn signal(name: &str, process: &str) -> bool {
    let mut kill = Command::new("/bin/kill");
    kill.args(["-s", name, "--", process]).stderr(Stdio::null());
    kill.status().expect("every unix has kill").success()
}

#[test]
fn ctrl_c_ends_clippy_and_the_tests_that_run_at_the_same_time() {
    use std::os::unix::process::CommandExt as _;

    let _turn = turn();
    let fake = FakeCargo::new("ctrl-c");
    let mut quick = command(&fake, &["quick"]);
    quick.env("FAKE_STAY", "1").process_group(0);
    quick.stdout(Stdio::null()).stderr(Stdio::null());
    let mut runner = Group(
        quick
            .spawn()
            .expect("cargo builds the runner before this test"),
    );
    let pid_of = |step: &str| {
        let text = fs::read_to_string(fake.dir.join(format!("cargo.{step}.pid"))).ok()?;
        text.strip_suffix('\n').map(str::to_owned)
    };
    // Both ids exist only while both steps run.
    let steps = [
        wait_for("clippy", || pid_of("clippy")),
        wait_for("tests", || pid_of("test")),
    ];
    // A terminal sends Ctrl-C to the whole process group.
    assert!(
        signal("INT", &format!("-{}", runner.0.id())),
        "the group exists"
    );
    wait_for("end of the runner", || {
        runner.0.try_wait().expect("the runner is a child")
    });
    for pid in steps {
        wait_for("end of a step", || (!signal("0", &pid)).then_some(()));
    }
}

#[test]
fn a_filter_with_no_match_fails_and_a_red_clippy_does_not_hide_it() {
    let output = runner(&["quick", "nothing_has_this_name"], "clippy");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "libtest would pass with 0 tests");
    for part in [
        "clippy (",
        "tests (no test of quick has `nothing_has_this_name`",
    ] {
        assert!(errors.contains(part), "both reds need their name: {errors}");
    }
}
