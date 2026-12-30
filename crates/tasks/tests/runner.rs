//! The built task runner against a stand-in for cargo, so no command does real work.

use std::fs::File;
use std::io::{BufRead as _, BufReader, Read as _};
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::process::{self, Child, Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant, SystemTime};
use std::{env, fs, thread};

/// Prints its arguments and its environment, and 1 line on stderr. The subcommand that `FAKE_RED`
/// names fails. With `FAKE_STAY` set, it notes its process id beside itself and stays. With
/// `FAKE_WAIT` set, `test` waits for the file `go` beside it. `metadata` names 1 crate of an app and
/// the task runner, each with its package id, and the folder `FAKE_TARGET`, or else `target` beside the stand-in. `clean` notes
/// its arguments beside the stand-in. A folder `new` beside it is a second checkout, with its own
/// `target` and 1 more crate, and with `FAKE_NEW_UNREADABLE` set its `metadata` fails. `FAKE_NEW_TARGET` names its target folder.
/// `FAKE_TARGET_HERE` names a target folder in the folder that cargo runs in, as a relative one is.
const FAKE_CARGO: &str = "#!/bin/sh\n\
    if [ -n \"$FAKE_TARGET_HERE\" ]; then FAKE_TARGET=\"$(pwd -P)/$FAKE_TARGET_HERE\"; fi\n\
    new=\"${0%/cargo}/new\"; if [ . -ef \"$new\" ] && [ $1 = metadata ]; then [ -z \"$FAKE_NEW_UNREADABLE\" ] || exit 1; case \"$*\" in *--locked*) [ -z \"$FAKE_STALE_LOCK\" ] || exit 101;; esac; printf '{\"target_directory\":\"%s\",\"packages\":[{\"name\":\"moved\",\"id\":\"path+file:///new/moved#0.1.0\"}]}' \"${FAKE_NEW_TARGET:-${FAKE_TARGET:-$new/target}}\"; exit; fi\n\
    if [ $1 = metadata ]; then printf '{%s\"target_directory\":\"%s\",\"packages\":[{\"name\":\"app\",\"id\":\"path+file:///app#0.1.0\"},{\"name\":\"tasks\",\"id\":\"path+file:///tasks#0.1.0\"},{\"name\":\"dep\",\"id\":\"registry+dep\",\"source\":\"registry+x\"}]}' \"$FAKE_BUILD\" \"${FAKE_TARGET:-${0%/cargo}/target}\"; exit; fi\n\
    if [ $1 = clean ]; then echo \"$*\" >> \"$0.clean.log\"; echo \"$CARGO_BUILD_BUILD_DIR $*\" >> \"$0.build.log\"; [ clean != \"$FAKE_RED\" ]; exit; fi\n\
    if [ -n \"$FAKE_STAY\" ]; then echo $$ > \"$0.$1.pid\"; exec /bin/sleep 60; fi\n\
    if [ -n \"$FAKE_WAIT\" ] && [ $1 = test ]; then while [ ! -e \"$0.go\" ]; do /bin/sleep 0.02; done; fi\n\
    echo \"diagnostic of $1\" >&2\n\
    echo \"called $1\"\n\
    /usr/bin/env\n\
    [ \"$1\" != \"$FAKE_RED\" ]\n";

/// Says that each folder has `FAKE_KIB` KiB, and fails when that is not a number. As `du`, it
/// measures a link as 0 KiB unless `-H` says to follow it.
const FAKE_DU: &str = "#!/bin/sh\n\
    echo \"$2\" >> \"$0.log\"\n\
    case $1 in *H*) ;; *) [ ! -L \"$2\" ] || FAKE_KIB=0;; esac\n\
    [ \"${FAKE_KIB:-0}\" -ge 0 ] || exit 1\n\
    printf '%s\\t%s\\n' \"${FAKE_KIB:-0}\" \"$2\"\n";

/// Says that `new` beside it is a checkout of this repository, and that no other folder is one.
const FAKE_GIT: &str = "#!/bin/sh\n\
    case $2 in */stranger) exit 128;; */new) printf '/common\\n%s\\n' \"$2\";; *) printf '/common\\n/source\\n';; esac\n";

/// A new folder that holds only the stand-ins, removed on drop.
struct FakeCargo {
    dir: PathBuf,
}

impl FakeCargo {
    fn new(name: &str) -> Self {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = env::temp_dir().join(format!("tasks-fake-cargo-{}-{name}", process::id()));
        fs::create_dir(&dir).expect("an old folder could hold another cargo");
        let fake = Self { dir };
        for (program_name, script) in [("cargo", FAKE_CARGO), ("du", FAKE_DU), ("git", FAKE_GIT)] {
            let program = fake.dir.join(program_name);
            fs::write(&program, script).expect("the new folder is writable");
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755))
                .expect("this process owns the file");
        }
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
fn a_ci_run_with_no_bun_fails_before_it_builds() {
    let output = runner(&["ci"], "none");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(
        errors.contains("needs bun"),
        "the error names what is missing: {errors}"
    );
    let calls = calls_and_variables(&output);
    assert!(
        !calls.contains("called clippy"),
        "a run that cannot end well builds nothing: {calls}"
    );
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

/// 30 GiB, past the limit of the target folder.
const PAST_THE_LIMIT: &str = "31457280";

/// What `task` asked cargo to clean.
fn cleans(fake: &FakeCargo, task: &str, kib: &str) -> (Output, String) {
    // Each start of this helper comes long enough after the last one to measure the folder.
    drop(fs::remove_file(fake.dir.join("target/tasks.checked")));
    let mut run = command(fake, &[task]);
    let output = run
        .env("FAKE_KIB", kib)
        .output()
        .expect("cargo builds the runner before this test");
    let log = fs::read_to_string(fake.dir.join("cargo.clean.log")).unwrap_or_default();
    drop(fs::remove_file(fake.dir.join("cargo.clean.log")));
    (output, log)
}

#[test]
fn a_target_past_its_limit_loses_the_crates_of_the_workspace_but_not_the_runner() {
    let _turn = turn();
    for task in ["quick", "test"] {
        let fake = FakeCargo::new(&format!("past-{task}"));
        let (output, log) = cleans(&fake, task, PAST_THE_LIMIT);
        assert!(output.status.success(), "{task} goes on after the cleanup");
        let target = fake.dir.join("target").display().to_string();
        assert_eq!(
            log,
            format!(
                "clean --quiet --profile dev --target-dir {target} -p path+file:///app#0.1.0\n\
                 clean --quiet --profile ci --target-dir {target} -p path+file:///app#0.1.0\n\
                 clean --quiet --profile dev --target-dir {target}/quick-clippy -p path+file:///app#0.1.0\n"
            ),
            "the dependencies stay, and the runner does not remove itself"
        );
        let printed = String::from_utf8_lossy(&output.stdout);
        assert!(
            printed.contains("target folder: 30.0 GiB before, 30.0 GiB after"),
            "1 line with both sizes"
        );
    }
}

#[test]
fn a_target_folder_that_hangs_on_the_folder_of_the_caller_is_the_one_cleaned() {
    let _turn = turn();
    let fake = FakeCargo::new("caller");
    let caller = fake.dir.join("caller");
    fs::create_dir(&caller).expect("the new folder is writable");
    let mut run = command(&fake, &["quick"]);
    run.current_dir(&caller).env("FAKE_TARGET_HERE", "local");
    let output = run
        .env("FAKE_KIB", PAST_THE_LIMIT)
        .output()
        .expect("cargo builds the runner before this test");
    assert!(output.status.success(), "quick goes on after the cleanup");
    let log = fs::read_to_string(fake.dir.join("cargo.clean.log")).expect("cargo cleaned");
    let target = caller.canonicalize().expect("it is there").join("local");
    let asked = format!("--target-dir {} -p", target.display());
    assert!(log.contains(&asked), "{asked}: {log}");
}

#[test]
fn a_target_at_its_limit_is_left_alone() {
    let _turn = turn();
    let fake = FakeCargo::new("at-limit");
    let (output, log) = cleans(&fake, "quick", "20971520");
    assert!(output.status.success(), "nothing to do is no error");
    assert_eq!(log, "", "20 GiB is not past 20 GiB");
}

#[test]
fn a_target_that_another_task_uses_is_left_alone() {
    let _turn = turn();
    let fake = FakeCargo::new("in-use");
    fs::create_dir(fake.dir.join("target")).expect("the new folder is writable");
    // As another task holds it while its programs run.
    let lock = File::create(fake.dir.join("target/tasks.lock")).expect("the folder is writable");
    lock.lock_shared().expect("no other process has this file");
    let (_, held) = cleans(&fake, "quick", PAST_THE_LIMIT);
    assert_eq!(held, "", "a cleanup under a test run removes its programs");
    drop(lock);
    let (_, free) = cleans(&fake, "quick", PAST_THE_LIMIT);
    assert_ne!(free, "", "a folder past its limit stayed");
}

#[test]
fn a_cleanup_that_fails_warns_once_and_the_task_goes_on() {
    let _turn = turn();
    let fake = FakeCargo::new("no-size");
    let (output, log) = cleans(&fake, "quick", "-1");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "a cleanup is no check: {errors}");
    assert_eq!(
        errors.matches("no cleanup").count(),
        1,
        "1 warning: {errors}"
    );
    assert_eq!(log, "", "an unknown size removes nothing");
}

#[test]
fn a_task_holds_the_target_while_its_programs_run_also_after_a_failed_cleanup() {
    let _turn = turn();
    let fake = FakeCargo::new("locked");
    let mut quick = command(&fake, &["quick"]);
    quick.env("FAKE_STAY", "1").env("FAKE_KIB", "-1");
    quick.stdout(Stdio::null()).stderr(Stdio::null());
    let _runner = Group::spawn(&mut quick);
    wait_for("clippy", || {
        fs::read_to_string(fake.dir.join("cargo.clippy.pid")).ok()
    });
    let lock = File::create(fake.dir.join("target/tasks.lock")).expect("the folder is writable");
    assert!(
        lock.try_lock().is_err(),
        "a later task could remove a program under this one"
    );
}

#[test]
fn the_folder_that_cargo_names_is_the_one_that_is_cleaned() {
    let _turn = turn();
    let fake = FakeCargo::new("moved");
    // As `build.target-dir` in a config of cargo moves it, with no variable.
    let moved = fake.dir.join("elsewhere");
    let mut quick = command(&fake, &["quick"]);
    quick
        .env("FAKE_TARGET", &moved)
        .env("FAKE_KIB", PAST_THE_LIMIT);
    let output = quick
        .output()
        .expect("cargo builds the runner before this test");
    assert!(output.status.success(), "a moved folder is no error");
    let log = fs::read_to_string(fake.dir.join("cargo.clean.log")).unwrap_or_default();
    let named = format!("--target-dir {} -p path+file:///app#0.1.0", moved.display());
    assert!(log.contains(&named), "cargo says where it builds: {log}");
}

#[test]
fn a_task_that_starts_programs_holds_the_target_and_cleans_nothing() {
    let _turn = turn();
    for (task, cargo_task) in [
        ("property", "test"),
        ("bench", "bench"),
        ("coverage", "llvm-cov"),
        ("run", "run"),
    ] {
        let fake = FakeCargo::new(&format!("holds-{task}"));
        let mut run = command(&fake, &[task]);
        run.env("FAKE_STAY", "1").env("FAKE_KIB", PAST_THE_LIMIT);
        run.stdout(Stdio::null()).stderr(Stdio::null());
        let _runner = Group::spawn(&mut run);
        wait_for("cargo", || {
            fs::read_to_string(fake.dir.join(format!("cargo.{cargo_task}.pid"))).ok()
        });
        let lock = File::create(fake.dir.join("target/tasks.lock"));
        assert!(
            lock.is_ok_and(|held| held.try_lock().is_err()),
            "a cleanup could remove a program under {task}"
        );
        assert!(
            !fake.dir.join("cargo.clean.log").exists(),
            "{task} removes nothing"
        );
    }
}

#[test]
fn an_e2e_run_holds_the_target_while_the_suite_uses_the_build() {
    use std::os::unix::fs::PermissionsExt as _;

    let _turn = turn();
    let fake = FakeCargo::new("holds-e2e");
    let bun = fake.dir.join("bun");
    let script = "#!/bin/sh\n\
        [ $1 = --version ] && exit 0\n\
        echo \"$CARGO_TARGET_DIR\" > \"${0%/bun}/suite.folder\"\n\
        echo $$ > \"${0%/bun}/suite.pid\"\n\
        exec /bin/sleep 60\n";
    fs::write(&bun, script).expect("the new folder is writable");
    fs::set_permissions(&bun, fs::Permissions::from_mode(0o755))
        .expect("this process owns the file");
    // As `build.target-dir` in a config of cargo moves it, with no such value in the variable.
    let moved = fake.dir.join("elsewhere");
    let mut run = command(&fake, &["e2e"]);
    run.env("FAKE_TARGET", &moved);
    run.stdout(Stdio::null()).stderr(Stdio::null());
    let _runner = Group::spawn(&mut run);
    wait_for("the suite", || {
        fs::read_to_string(fake.dir.join("suite.pid")).ok()
    });
    let built_in = fs::read_to_string(fake.dir.join("suite.folder")).unwrap_or_default();
    assert_eq!(
        built_in.trim(),
        moved.display().to_string(),
        "a suite that builds elsewhere is not under the lock"
    );
    let lock = File::create(moved.join("tasks.lock"));
    assert!(
        lock.is_ok_and(|held| held.try_lock().is_err()),
        "a cleanup could remove the binary under the suite"
    );
}

#[test]
fn a_folder_that_another_task_uses_still_gets_the_size_warning() {
    let _turn = turn();
    let fake = FakeCargo::new("in-use-large");
    fs::create_dir(fake.dir.join("target")).expect("the new folder is writable");
    let lock = File::create(fake.dir.join("target/tasks.lock")).expect("the folder is writable");
    lock.lock_shared().expect("no other process has this file");
    let (output, log) = cleans(&fake, "quick", &(45_u64 << 20).to_string());
    let printed = String::from_utf8_lossy(&output.stdout);
    assert!(
        printed.contains("45.0 GiB"),
        "tasks that overlap would else never name the size: {printed}"
    );
    assert_eq!(log, "", "the folder is in use");
}

#[test]
fn a_cleanup_names_the_size_and_the_limit_before_it_starts() {
    let _turn = turn();
    let fake = FakeCargo::new("says-first");
    let mut quick = command(&fake, &["quick"]);
    quick
        .env("FAKE_KIB", PAST_THE_LIMIT)
        .env("FAKE_RED", "clean");
    let output = quick
        .output()
        .expect("cargo builds the runner before this test");
    let printed = String::from_utf8_lossy(&output.stdout);
    assert!(
        printed.contains("target folder: 30.0 GiB, past the limit of 20.0 GiB"),
        "a person who stops a slow cleanup must know what it is"
    );
    let errors = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        errors.matches("no cleanup").count(),
        1,
        "1 warning: {errors}"
    );
}

#[test]
fn a_folder_that_stays_large_is_cleaned_again_only_after_5_gib_more() {
    let _turn = turn();
    let fake = FakeCargo::new("stays-large");
    let (first, log) = cleans(&fake, "quick", PAST_THE_LIMIT);
    assert_ne!(log, "", "past 20 GiB");
    assert!(
        String::from_utf8_lossy(&first.stdout).contains("`cargo task clean`"),
        "the rest of the folder is for this command"
    );
    let gib = |count: u64| (count << 20).to_string();
    let cleaned: Vec<bool> = [30, 36, 10, 22]
        .iter()
        .map(|size| !cleans(&fake, "quick", &gib(*size)).1.is_empty())
        .collect();
    assert_eq!(
        cleaned,
        [false, true, false, true],
        "no growth, 6 GiB more, a small folder, and then past 20 GiB again"
    );
}

#[test]
fn a_folder_past_twice_its_limit_is_named_at_each_start() {
    let _turn = turn();
    let fake = FakeCargo::new("twice");
    let gib = |count: u64| (count << 20).to_string();
    for start in ["with a cleanup", "without one"] {
        let (output, _) = cleans(&fake, "quick", &gib(45));
        let printed = String::from_utf8_lossy(&output.stdout);
        let lines: Vec<&str> = printed
            .lines()
            .filter(|line| line.contains("`cargo task clean`"))
            .collect();
        assert!(output.status.success(), "the size stops no task {start}");
        assert_eq!(lines.len(), 1, "1 line {start}: {printed}");
        assert!(lines[0].contains("45.0 GiB"), "with the size: {}", lines[0]);
    }
}

#[test]
fn a_folder_that_a_person_made_smaller_moves_the_next_cleanup_down() {
    let _turn = turn();
    let fake = FakeCargo::new("smaller");
    let gib = |count: u64| (count << 20).to_string();
    let cleaned: Vec<bool> = [30, 22, 28]
        .iter()
        .map(|size| !cleans(&fake, "quick", &gib(*size)).1.is_empty())
        .collect();
    assert_eq!(
        cleaned,
        [true, false, true],
        "after 22 GiB, 28 GiB is 6 GiB of growth"
    );
}

#[test]
fn a_cleanup_that_left_less_than_the_limit_does_not_move_it() {
    let _turn = turn();
    let fake = FakeCargo::new("left-small");
    let gib = |count: u64| (count << 20).to_string();
    let target = fake.dir.join("target");
    fs::create_dir(&target).expect("the folder of the fake is new");
    fs::write(target.join("tasks.cleaned"), gib(16)).expect("the new folder is writable");
    let (_, log) = cleans(&fake, "quick", &gib(21));
    assert_ne!(log, "", "21 GiB is past the limit of 20 GiB");
}

#[test]
fn a_target_folder_that_is_a_link_is_measured_behind_the_link() {
    let _turn = turn();
    let fake = FakeCargo::new("linked-target");
    fs::create_dir(fake.dir.join("elsewhere")).expect("the folder of the fake is new");
    symlink("elsewhere", fake.dir.join("target")).expect("the folder of the fake is new");
    let (_, log) = cleans(&fake, "quick", &(21_u64 << 20).to_string());
    assert_ne!(log, "", "21 GiB behind a link is past the limit of 20 GiB");
}

/// A start with no change to the record of the last check, and how often it ran `du`.
fn measures_of_a_start(fake: &FakeCargo) -> usize {
    let mut quick = command(fake, &["quick"]);
    quick.env("FAKE_KIB", "1");
    let output = quick.output();
    assert!(
        output.is_ok_and(|output| output.status.success()),
        "the task runs"
    );
    let log = fake.dir.join("du.log");
    let measured = fs::read_to_string(&log).unwrap_or_default();
    let count = measured.lines().count();
    drop(fs::remove_file(log));
    count
}

#[test]
fn a_start_soon_after_a_check_measures_no_folder() {
    let _turn = turn();
    let fake = FakeCargo::new("young");
    assert_eq!(measures_of_a_start(&fake), 1, "no record yet");
    assert_eq!(measures_of_a_start(&fake), 0, "the check is young");
}

#[test]
fn an_old_check_or_one_from_the_future_is_done_again() {
    let _turn = turn();
    let fake = FakeCargo::new("old-check");
    measures_of_a_start(&fake);
    let now = SystemTime::now();
    for (when, at) in [
        ("31 minutes ago", now - Duration::from_mins(31)),
        ("in 1 hour", now + Duration::from_hours(1)),
    ] {
        let record = File::options()
            .write(true)
            .open(fake.dir.join("target/tasks.checked"));
        let moved = record.and_then(|record| record.set_modified(at));
        moved.expect("the last start left the record");
        assert_eq!(measures_of_a_start(&fake), 1, "checked {when}");
        assert_eq!(measures_of_a_start(&fake), 0, "that check counts from now");
    }
}

#[test]
fn a_record_that_cannot_be_written_warns_and_the_cleanup_still_runs() {
    let _turn = turn();
    let fake = FakeCargo::new("no-record");
    // A folder with that name, and its change time is new, as after a full disk.
    let record = fake.dir.join("target/tasks.checked");
    fs::create_dir_all(record).expect("the folder of the fake is new");
    let mut quick = command(&fake, &["quick"]);
    quick.env("FAKE_KIB", PAST_THE_LIMIT);
    let output = quick
        .output()
        .expect("cargo builds the runner before this test");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "a cleanup is no check: {errors}");
    assert!(errors.contains("the time of this check"), "{errors}");
    assert!(
        !errors.contains("no cleanup"),
        "a person would else remove the folder by hand: {errors}"
    );
    assert!(
        fake.dir.join("cargo.clean.log").exists(),
        "a full disk is when the cleanup is needed most"
    );
}

#[test]
fn a_held_lock_moves_the_next_check_to_5_minutes_later() {
    let _turn = turn();
    let fake = FakeCargo::new("held");
    fs::create_dir(fake.dir.join("target")).expect("the folder of the fake is new");
    let lock = File::create(fake.dir.join("target/tasks.lock")).expect("the folder is writable");
    lock.lock_shared().expect("no other process has this file");
    measures_of_a_start(&fake);
    drop(lock);
    let pass = |minutes: u64| {
        let record = File::options()
            .write(true)
            .open(fake.dir.join("target/tasks.checked"))
            .expect("the last start left the record");
        let at = record.metadata().and_then(|data| data.modified());
        let earlier = at.expect("a file has a change time") - Duration::from_mins(minutes);
        record.set_modified(earlier).expect("the file is open");
    };
    pass(4);
    assert_eq!(measures_of_a_start(&fake), 0, "4 minutes is too soon");
    pass(2);
    assert_eq!(
        measures_of_a_start(&fake),
        1,
        "no cleanup ran, so 6 minutes is enough"
    );
}

/// What a build of this checkout leaves, and a second checkout to warm.
fn warm_fake(name: &str) -> (FakeCargo, PathBuf) {
    let fake = FakeCargo::new(name);
    symlink("/bin/cp", fake.dir.join("cp")).expect("the folder is writable");
    for file in BUILT.iter().chain(&KEPT) {
        let file = fake.dir.join(file);
        let folder = file.parent().expect("each file is in a folder");
        fs::create_dir_all(folder).expect("the folder is writable");
        fs::write(&file, "").expect("the folder is writable");
    }
    let new = fake.dir.join("new");
    fs::create_dir(&new).expect("the folder is writable");
    (fake, new)
}

/// Each of these could count as a build of the new checkout.
const BUILT: [&str; 15] = [
    "target/debug/incremental/build_script_build-x/state",
    "target/ci/incremental/build_script_build-x/state",
    "target/release/incremental/build_script_build-x/state",
    "target/quick-clippy/debug/incremental/build_script_build-x/state",
    "target/debug/agent-gossip",
    "target/ci/agent-gossip",
    "target/release/agent-gossip",
    "target/quick-clippy/debug/agent-gossip",
    "target/doc/agent_gossip/index.html",
    "target/llvm-cov-target/debug/build/built",
    "target/tooling/runner/debug/tasks",
    "target/x86_64-unknown-linux-gnu/release/agent-gossip",
    "target/tasks.cleaned",
    "target/tasks.checked",
    "target/quick-clippy.lock",
];

const KEPT: [&str; 4] = [
    "target/debug/build/built",
    "target/ci/build/built",
    "target/release/build/built",
    "target/quick-clippy/debug/build/built",
];

fn warm(fake: &FakeCargo, folder: &std::path::Path) -> Command {
    let mut command = command(fake, &["warm"]);
    command.arg(folder);
    // Each stand-in of cargo names the folder of its own checkout.
    command.env_remove("CARGO_TARGET_DIR");
    command
}

fn refused(mut command: Command) -> String {
    let output = command
        .output()
        .expect("cargo builds the runner before this test");
    let errors = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        !output.status.success(),
        "a person must see the reason: {errors}"
    );
    errors
}

#[test]
fn warm_copies_the_build_without_what_is_of_this_checkout() {
    let _turn = turn();
    let (fake, new) = warm_fake("warm");
    let output = warm(&fake, &new)
        .output()
        .expect("cargo builds the runner before this test");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "a warm of a new checkout works: {errors}"
    );
    for file in KEPT {
        assert!(new.join(file).is_file(), "{file} holds dependencies");
    }
    for file in BUILT {
        assert!(!new.join(file).exists(), "{file} is of the source");
    }
    assert!(!new.join("target.tmp").exists(), "the copy got its name");
    let removed = fs::read_to_string(fake.dir.join("cargo.clean.log")).expect("cargo cleaned");
    assert!(
        !removed.contains("registry+dep"),
        "a dependency stays: {removed}"
    );
    let log = fs::read_to_string(fake.dir.join("cargo.clean.log")).expect("cargo cleaned");
    let half = new.join("target.tmp");
    let half = half.display();
    for (profile, folder) in [
        ("dev", format!("{half}")),
        ("ci", format!("{half}")),
        ("release", format!("{half}")),
        ("dev", format!("{half}/quick-clippy")),
    ] {
        for crates in [
            "-p path+file:///app#0.1.0 -p path+file:///tasks#0.1.0",
            "-p path+file:///new/moved#0.1.0",
        ] {
            let end = format!("--profile {profile} --target-dir {folder} {crates}");
            assert!(log.contains(&end), "{end}: {log}");
        }
    }
}

#[test]
fn warm_makes_the_folder_above_a_target_folder_that_is_not_there() {
    let _turn = turn();
    let (fake, new) = warm_fake("warm-deep");
    let mut command = warm(&fake, &new);
    command.env("FAKE_NEW_TARGET", new.join("apart/target"));
    let output = command
        .output()
        .expect("cargo builds the runner before this test");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "a new folder is no error: {errors}"
    );
    for file in KEPT {
        assert!(
            new.join("apart").join(file).is_file(),
            "{file} holds dependencies"
        );
    }
}

#[test]
fn warm_that_stops_leaves_no_target_folder() {
    let _turn = turn();
    let (fake, new) = warm_fake("warm-stopped");
    let mut command = warm(&fake, &new);
    command.env("FAKE_RED", "clean");
    refused(command);
    assert!(
        !new.join("target").exists(),
        "the crates are still in the copy"
    );
}

#[test]
fn warm_keeps_a_target_folder_and_a_half_copy_that_are_there() {
    let _turn = turn();
    for (name, taken) in [("warm-taken", "target"), ("warm-half", "target.tmp")] {
        let (fake, new) = warm_fake(name);
        fs::create_dir(new.join(taken)).expect("the folder is writable");
        let errors = refused(warm(&fake, &new));
        assert!(errors.contains("delete it first"), "{errors}");
        assert!(
            !new.join(taken).join("debug").exists(),
            "nothing was copied"
        );
    }
}

#[test]
fn warm_copies_nothing_when_it_cannot_read_the_crates_of_the_new_checkout() {
    let _turn = turn();
    let (fake, new) = warm_fake("warm-unreadable");
    let mut command = warm(&fake, &new);
    command.env("FAKE_NEW_UNREADABLE", "1");
    refused(command);
    assert!(!new.join("target.tmp").exists(), "no half copy");
}

#[test]
fn warm_refuses_the_source_and_a_folder_that_is_no_checkout() {
    let _turn = turn();
    let (fake, _) = warm_fake("warm-stranger");
    let stranger = fake.dir.join("stranger");
    fs::create_dir(&stranger).expect("the folder is writable");
    let errors = refused(warm(&fake, &stranger));
    assert!(
        errors.contains("no checkout of this repository"),
        "{errors}"
    );
    assert!(
        !stranger.join("target").exists(),
        "a stranger keeps its files"
    );
    let source = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
    let of_source = refused(warm(&fake, &source));
    assert!(of_source.contains("is the source"), "{of_source}");
}

#[test]
fn warm_waits_while_a_task_uses_the_folder_that_it_copies() {
    let _turn = turn();
    let (fake, new) = warm_fake("warm-waits");
    let lock = File::create(fake.dir.join("target/tasks.lock")).expect("the folder is writable");
    lock.lock_shared().expect("no other process has this file");
    let said = fake.dir.join("stderr.log");
    let errors = File::create(&said).expect("the folder is writable");
    let mut command = warm(&fake, &new);
    command.stdout(Stdio::null()).stderr(errors);
    let mut runner = Group::spawn(&mut command);
    wait_for("word of the wait", || {
        let text = fs::read_to_string(&said).unwrap_or_default();
        text.contains("Waiting").then_some(())
    });
    assert!(!new.join("target.tmp").exists(), "no copy under a build");
    lock.unlock().expect("this test holds the lock");
    let status = wait_for("end of the runner", || {
        runner.0.try_wait().expect("the runner is a child")
    });
    assert!(
        status.success() && new.join("target/debug/build/built").is_file(),
        "it goes on after the wait"
    );
}

#[test]
fn warm_refuses_a_link_to_a_folder_before_any_copy() {
    let _turn = turn();
    for (name, link) in [
        ("warm-link-top", "target/linked"),
        ("warm-link-deep", "target/debug/build/linked"),
    ] {
        let (fake, new) = warm_fake(name);
        let outside = fake.dir.join("outside");
        fs::create_dir(&outside).expect("the folder is writable");
        symlink(&outside, fake.dir.join(link)).expect("the folder is writable");
        let errors = refused(warm(&fake, &new));
        assert!(errors.contains("is a link to a folder"), "{errors}");
        assert!(!new.join("target.tmp").exists(), "nothing was copied");
    }
}

#[test]
fn warm_of_checkouts_with_1_target_folder_has_nothing_to_do() {
    let _turn = turn();
    let (fake, new) = warm_fake("warm-shared");
    let mut command = warm(&fake, &new);
    command.env("FAKE_TARGET", fake.dir.join("target"));
    let errors = refused(command);
    assert!(errors.contains("nothing to warm"), "{errors}");
    assert!(
        !errors.contains("delete"),
        "it is the folder of the source: {errors}"
    );
}

#[test]
fn warm_refuses_a_build_folder_apart_from_the_target_folder() {
    let _turn = turn();
    let (fake, new) = warm_fake("warm-build-dir");
    let mut command = warm(&fake, &new);
    command.env("FAKE_BUILD", "\"build_directory\":\"/apart\",");
    let errors = refused(command);
    assert!(errors.contains("build folder"), "{errors}");
    assert!(!new.join("target.tmp").exists(), "nothing was copied");
}

/// A config of the new checkout can name its own target folder as the build folder, which is not
/// the folder of the copy.
#[test]
fn warm_cleans_the_builds_of_the_copy_and_of_no_other_folder() {
    let _turn = turn();
    let (fake, new) = warm_fake("warm-clean-env");
    let output = warm(&fake, &new).output().expect("the runner starts");
    assert!(output.status.success(), "a warm of a new checkout works");
    let log = fs::read_to_string(fake.dir.join("cargo.build.log")).expect("cargo cleaned");
    for line in log.lines() {
        let folder = line.split_once(' ').expect("the variable comes first").0;
        assert!(line.contains(&format!("--target-dir {folder} ")), "{line}");
    }
}

#[test]
fn warm_copies_nothing_when_a_lock_file_does_not_fit() {
    let _turn = turn();
    let (fake, new) = warm_fake("warm-stale-lock");
    let mut command = warm(&fake, &new);
    command.env("FAKE_STALE_LOCK", "1");
    refused(command);
    assert!(!new.join("target.tmp").exists(), "no half copy");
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
