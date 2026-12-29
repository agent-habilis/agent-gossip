//! The built task runner against a stand-in for cargo, so no command does real work.

use std::fs::File;
use std::io::{BufRead as _, BufReader, Read as _};
use std::path::PathBuf;
use std::process::{self, Child, Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard, mpsc};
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
    // Else `quick` walks, and can remove, a build folder of this repository.
    command.env("CARGO_TARGET_DIR", fake.dir.join("target"));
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

#[test]
fn a_cleanup_that_fails_warns_and_quick_goes_on() {
    let _turn = turn();
    let fake = FakeCargo::new("cleanup");
    fs::create_dir(fake.dir.join("target")).expect("the new folder is writable");
    // A file in the place of the folder makes the size walk fail.
    fs::write(fake.dir.join("target/quick-clippy"), "").expect("the new folder is writable");
    let output = command(&fake, &["quick"])
        .output()
        .expect("cargo builds the runner before this test");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "a cleanup is no check: {errors}");
    assert_eq!(
        errors.matches("quick-clippy").count(),
        1,
        "1 warning names the folder: {errors}"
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
    let mut runner = Group::spawn(&mut quick);
    wait_for_the_tests_to_start(&mut runner);
    fs::write(fake.dir.join("cargo.go"), "").expect("the new folder is writable");
    wait_for("end of the runner", || {
        runner.0.try_wait().expect("the runner is a child")
    });
    let mut errors = String::new();
    let mut stderr = runner.0.stderr.take().expect("piped above");
    stderr
        .read_to_string(&mut errors)
        .expect("cargo writes text");
    assert!(
        errors.contains("diagnostic of clippy"),
        "its output: {errors}"
    );
    assert!(errors.contains("clippy ("), "its name: {errors}");
}

/// Reads the stdout of the runner up to the line of the tests, and then closes it.
fn wait_for_the_tests_to_start(runner: &mut Group) {
    let stdout = runner.0.stdout.take().expect("the caller pipes it");
    let (sender, started) = mpsc::channel();
    // A read has no time limit, so it gets a thread of its own.
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout).lines();
        let found = reader.any(|line| line.is_ok_and(|text| text.contains("unit tests")));
        // The stdout closes before the caller learns of the line.
        drop(reader);
        sender.send(found).ok();
    });
    assert_eq!(
        started.recv_timeout(Duration::from_secs(20)),
        Ok(true),
        "the runner says that the tests start"
    );
}

#[test]
fn a_closed_stderr_hides_no_output_of_clippy() {
    let _turn = turn();
    let fake = FakeCargo::new("closed-stderr");
    let mut quick = command(&fake, &["quick"]);
    quick.env("FAKE_RED", "clippy").env("FAKE_WAIT", "1");
    // More than a pipe holds, as the environment of a person can be: the fake prints it.
    let filler = "x".repeat(100_000);
    quick.env("FILLER_1", &filler).env("FILLER_2", &filler);
    quick.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut runner = Group::spawn(&mut quick);
    drop(runner.0.stderr.take());
    let mut stdout = runner.0.stdout.take().expect("piped above");
    // Read while the runner writes: a full pipe stops it.
    let reader = thread::spawn(move || {
        let mut printed = String::new();
        stdout
            .read_to_string(&mut printed)
            .expect("cargo writes text");
        printed
    });
    fs::write(fake.dir.join("cargo.go"), "").expect("the new folder is writable");
    wait_for("end of the runner", || {
        runner.0.try_wait().expect("the runner is a child")
    });
    let printed = reader.join().expect("the thread only reads");
    assert!(
        printed.contains("called clippy"),
        "a closed stderr must not stop the replay"
    );
}

#[test]
fn a_second_quick_removes_no_folder_that_another_one_uses() {
    let _turn = turn();
    let fake = FakeCargo::new("in-use");
    let folder = fake.dir.join("target/quick-clippy");
    fs::create_dir_all(&folder).expect("the new folder is writable");
    let large = folder.join("unit");
    // Larger than the limit, with no block on the disk.
    File::create(&large)
        .and_then(|file| file.set_len(4 << 30))
        .expect("the new folder is writable");
    // As another `quick` holds it while its clippy runs.
    let lock = File::create(fake.dir.join("target/quick-clippy.lock"))
        .expect("the new folder is writable");
    lock.lock_shared().expect("no other process has this file");
    let run_quick = || {
        let mut quick = command(&fake, &["quick"]);
        quick.stdout(Stdio::null()).stderr(Stdio::null());
        let mut runner = Group::spawn(&mut quick);
        wait_for(
            "end of the runner, which must not wait for the lock",
            || runner.0.try_wait().expect("the runner is a child"),
        );
    };
    run_quick();
    assert!(large.exists(), "the folder went while another run used it");
    drop(lock);
    run_quick();
    assert!(!large.exists(), "a folder past its limit stayed");
}

#[test]
fn a_failed_cleanup_leaves_the_folder_locked_while_clippy_runs() {
    let _turn = turn();
    let fake = FakeCargo::new("locked");
    fs::create_dir(fake.dir.join("target")).expect("the new folder is writable");
    // A file in the place of the folder makes the size walk fail.
    fs::write(fake.dir.join("target/quick-clippy"), "").expect("the new folder is writable");
    let mut quick = command(&fake, &["quick"]);
    quick.env("FAKE_STAY", "1");
    quick.stdout(Stdio::null()).stderr(Stdio::null());
    let _runner = Group::spawn(&mut quick);
    wait_for("clippy", || {
        fs::read_to_string(fake.dir.join("cargo.clippy.pid")).ok()
    });
    let lock = File::create(fake.dir.join("target/quick-clippy.lock"))
        .expect("the new folder is writable");
    assert!(
        lock.try_lock().is_err(),
        "a later run could remove the folder under this clippy"
    );
}

/// The process group of a runner, ended also when an assertion fails.
struct Group(Child);

impl Group {
    fn spawn(command: &mut Command) -> Self {
        use std::os::unix::process::CommandExt as _;

        let spawned = command.process_group(0).spawn();
        Self(spawned.expect("cargo builds the runner before this test"))
    }
}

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
fn a_signal_to_the_group_ends_clippy_and_the_tests_that_run_at_the_same_time() {
    let _turn = turn();
    let fake = FakeCargo::new("ctrl-c");
    let mut quick = command(&fake, &["quick"]);
    quick.env("FAKE_STAY", "1");
    quick.stdout(Stdio::null()).stderr(Stdio::null());
    let mut runner = Group::spawn(&mut quick);
    let pid_of = |step: &str| {
        let text = fs::read_to_string(fake.dir.join(format!("cargo.{step}.pid"))).ok()?;
        text.strip_suffix('\n').map(str::to_owned)
    };
    // Both ids exist only while both steps run.
    let steps = [
        wait_for("clippy", || pid_of("clippy")),
        wait_for("tests", || pid_of("test")),
    ];
    // A terminal sends Ctrl-C to the whole group. TERM stands in for it, because a shell with no job
    // control starts a background job with SIGINT ignored.
    assert!(
        signal("TERM", &format!("-{}", runner.0.id())),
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
