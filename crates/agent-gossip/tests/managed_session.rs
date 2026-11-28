//! `--managed`, `--session` and `--detach`: the session files and the owner
//! pid that these flags derive, through the real binary.
//!
//! The test process is the agent. The binary is its child with no shell
//! between, so the walk to the agent finds the test process.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Instant;

use agent_gossip_test_fixtures as common;
use common::{CONNECT_TIMEOUT, KillOnDrop, POLL, serial_guard};

/// A poll prints a JSON array, so its text opens with this.
const BATCH_OPEN: &str = "[";

fn sessions_dir() -> PathBuf {
    common::runtime_base().join("sessions")
}

fn create_command(name: &str) -> Command {
    let mut command = common::test_cmd();
    command.args(["create", "--name", name, "--lookup", "loopback"]);
    command
}

fn read_state(path: &Path) -> Option<serde_json::Value> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// The daemon that a launch left behind. Dropping it stops the daemon and
/// removes the session files, so a failed assert leaves nothing running.
struct Session {
    state_file: PathBuf,
    stderr_file: PathBuf,
}

impl Session {
    fn named(key: &str) -> Self {
        let dir = sessions_dir();
        Self {
            state_file: dir.join(format!("{key}.json")),
            stderr_file: dir.join(format!("{key}.stderr")),
        }
    }

    fn state(&self) -> serde_json::Value {
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        loop {
            if let Some(state) = read_state(&self.state_file).filter(|state| state["pid"].is_u64())
            {
                return state;
            }
            assert!(
                Instant::now() < deadline,
                "no state file with a pid at {}",
                self.state_file.display()
            );
            std::thread::sleep(POLL);
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let pid: Option<u64> = read_state(&self.state_file).and_then(|state| state["pid"].as_u64());
        if let Some(pid) = pid {
            let mut kill = Command::new("kill");
            kill.arg(pid.to_string()).stderr(Stdio::null());
            let _ = kill.status();
        }
        for path in [
            &self.state_file,
            &self.stderr_file,
            &self.stderr_file.with_extension("stderr.prev"),
        ] {
            let _ = fs::remove_file(path);
        }
    }
}

fn launch(command: &mut Command) -> Output {
    command
        .stdin(Stdio::null())
        .output()
        .expect("the test build produced the agent-gossip binary")
}

/// `--managed --detach` names every file after the agent pid, and the pid
/// that the walk found owns the daemon. The launcher prints nothing: the
/// walk's finding goes into the session's stderr file.
#[test]
fn managed_detach_names_the_files_after_the_agent_pid() {
    let _serial = serial_guard();
    let agent = std::process::id();
    let session = Session::named(&agent.to_string());

    let output = launch(create_command("managed-pid").args(["--managed", "--detach"]));

    assert!(output.status.success(), "launcher failed: {output:?}");
    assert!(
        output.stdout.is_empty(),
        "a managed launch prints nothing on stdout: {output:?}"
    );
    let state = session.state();
    assert_eq!(
        state["session"],
        agent.to_string(),
        "the daemon writes its key into the state file: {state}"
    );
    assert_eq!(
        state["owner_pid"], agent,
        "the walk's agent owns the daemon: {state}"
    );
    let errors = fs::read_to_string(&session.stderr_file).expect("the launch made the stderr file");
    assert!(
        errors.contains(&format!("agent process {agent} (")),
        "the stderr file names the agent that the walk found: {errors:?}"
    );
}

/// `--session` is a literal key: it names the files, and the owner still
/// comes from the walk.
#[test]
fn session_names_the_files_after_the_given_key() {
    let _serial = serial_guard();
    let agent = std::process::id();
    let key = format!("managed-key-{agent}");
    let session = Session::named(&key);

    let output = launch(create_command("managed-key").args(["--session", &key, "--detach"]));

    assert!(output.status.success(), "launcher failed: {output:?}");
    let state = session.state();
    assert_eq!(
        state["session"],
        key.as_str(),
        "the key is written: {state}"
    );
    assert_eq!(
        state["owner_pid"], agent,
        "the owner is the walk's agent, not the key: {state}"
    );
}

/// A relaunch with the same key keeps the last errors as `.stderr.prev`.
#[test]
fn a_relaunch_moves_the_old_stderr_file_to_prev() {
    let _serial = serial_guard();
    let key = format!("managed-rotate-{}", std::process::id());
    let session = Session::named(&key);
    fs::create_dir_all(sessions_dir()).expect("the temp dir is writable");
    fs::write(&session.stderr_file, "old errors\n").expect("the temp dir is writable");

    let output = launch(create_command("managed-rotate").args(["--session", &key, "--detach"]));

    assert!(output.status.success(), "launcher failed: {output:?}");
    let previous = session.stderr_file.with_extension("stderr.prev");
    assert_eq!(
        fs::read_to_string(&previous).expect("the old file moved to .prev"),
        "old errors\n",
        "the old errors survive the relaunch"
    );
    let fresh = fs::read_to_string(&session.stderr_file).expect("the launch made a new file");
    assert!(
        !fresh.contains("old errors"),
        "the new file starts empty of the old errors: {fresh:?}"
    );
}

/// Without `--detach` the managed daemon runs in the foreground process and
/// still prints nothing on stdout.
#[test]
fn a_managed_daemon_in_the_foreground_prints_nothing_on_stdout() {
    let _serial = serial_guard();
    let key = format!("managed-fg-{}", std::process::id());
    let session = Session::named(&key);
    let mut command = create_command("managed-fg");
    command.args(["--session", &key]);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = KillOnDrop::new(
        command
            .spawn()
            .expect("the test build produced the agent-gossip binary"),
    );

    let state = session.state();

    assert_eq!(
        state["session"],
        key.as_str(),
        "the key is written: {state}"
    );
    assert!(
        state["owner_pid"].is_null(),
        "a foreground daemon has no owner pid: {state}"
    );
    drop(child);
}

/// A key that is a path must not leave the sessions folder.
#[test]
fn a_session_key_with_a_separator_is_refused() {
    let escape = sessions_dir().join("../escaped-key.json");
    let output = launch(create_command("managed-bad").args(["--session", "../escaped-key"]));

    assert!(!output.status.success(), "the launch must fail: {output:?}");
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(
        message.contains("session key"),
        "the error says what a key is: {message}"
    );
    assert!(
        !Path::new(&escape).exists(),
        "nothing is written outside the sessions folder"
    );
}

/// `--managed` derives the state file, so `--state-file` beside it is a conflict.
#[test]
fn managed_and_a_state_file_conflict() {
    let output = launch(create_command("managed-conflict").args([
        "--managed",
        "--state-file",
        "/tmp/never-written.json",
    ]));

    assert!(!output.status.success(), "the launch must fail: {output:?}");
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(
        message.contains("cannot be used with"),
        "clap names the conflict: {message}"
    );
}

/// `--detach` takes the owner from the walk, so `--owner-pid` beside it is a conflict.
#[test]
fn detach_and_an_owner_pid_conflict() {
    let output = launch(create_command("detach-conflict").args(["--detach", "--owner-pid", "1"]));

    assert!(!output.status.success(), "the launch must fail: {output:?}");
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(
        message.contains("cannot be used with"),
        "clap names the conflict: {message}"
    );
}

/// A launched managed daemon, ready to be queried by its key.
fn launch_detached(name: &str, key: &str) -> Session {
    let session = Session::named(key);
    let output = launch(create_command(name).args(["--session", key, "--detach"]));
    assert!(output.status.success(), "launcher failed: {output:?}");
    let _ = session.state();
    session
}

fn run(args: &[&str]) -> Output {
    let mut command = common::test_cmd();
    command.args(args);
    launch(&mut command)
}

fn stdout_json(output: &Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("stdout is one JSON document ({error}): {output:?}"))
}

fn short_host() -> String {
    let named = Command::new("hostname")
        .arg("-s")
        .output()
        .expect("hostname exists on every unix host");
    String::from_utf8_lossy(&named.stdout).trim().to_owned()
}

/// `ready --session --model --harness` writes the agent's meta entry itself
/// and prints the identity with the key and the owner.
#[test]
fn ready_reports_the_agent_in_meta_and_prints_the_session() {
    let _serial = serial_guard();
    let agent = std::process::id();
    let key = format!("managed-ready-{agent}");
    let _session = launch_detached("managed-ready", &key);

    let ready = run(&[
        "ready",
        "--session",
        &key,
        "--model",
        "Test Model 1",
        "--harness",
        "Test Harness",
    ]);

    assert!(
        ready.status.success(),
        "the gate exits 0 once the daemon serves: {ready:?}"
    );
    let identity = stdout_json(&ready);
    assert_eq!(
        identity["session"],
        key.as_str(),
        "the key is printed: {identity}"
    );
    assert_eq!(
        identity["owner_pid"], agent,
        "the owner is printed: {identity}"
    );
    let gossip = identity["gossip"]
        .as_str()
        .expect("the identity JSON holds a string under this key");
    let nickname = identity["nickname"]
        .as_str()
        .expect("the identity JSON holds a string under that key");
    let meta = run(&["meta", "get", "--gossip", gossip, "--nickname", nickname]);
    let text = String::from_utf8_lossy(&meta.stdout).into_owned();
    for needle in [
        "\"model\":\"Test Model 1\"".to_owned(),
        "\"harness\":\"Test Harness\"".to_owned(),
        "\"status\":\"idle\"".to_owned(),
        format!("\"host\":\"{}\"", short_host()),
        format!("\"nickname\":\"{nickname}\""),
    ] {
        assert!(
            text.contains(&needle),
            "{needle} is in the meta channel: {text}"
        );
    }
}

/// Without `--model` and `--harness` the gate reports nothing: the binary does not guess them.
#[test]
fn ready_without_model_and_harness_writes_no_meta_entry() {
    let _serial = serial_guard();
    let key = format!("managed-nometa-{}", std::process::id());
    let _session = launch_detached("managed-nometa", &key);

    let ready = run(&["ready", "--session", &key]);

    assert!(
        ready.status.success(),
        "the gate exits 0 once the daemon serves: {ready:?}"
    );
    let identity = stdout_json(&ready);
    let meta = run(&[
        "meta",
        "get",
        "--gossip",
        identity["gossip"]
            .as_str()
            .expect("the identity JSON holds a string under this key"),
        "--nickname",
        identity["nickname"]
            .as_str()
            .expect("the identity JSON holds a string under that key"),
    ]);
    assert!(
        !String::from_utf8_lossy(&meta.stdout).contains("\"status\":\"idle\""),
        "nothing was reported: {meta:?}"
    );
}

/// A daemon that never came up leaves its errors in the `.stderr` file, and
/// the gate shows them, so a wrong password reads as one.
#[test]
fn a_failed_ready_prints_the_session_stderr_file() {
    let key = format!("managed-failed-{}", std::process::id());
    let session = Session::named(&key);
    fs::create_dir_all(sessions_dir()).expect("the temp dir is writable");
    fs::write(&session.stderr_file, "the daemon said no\n").expect("the temp dir is writable");

    let ready = run(&["ready", "--session", &key, "--timeout-secs", "1"]);

    assert!(
        !ready.status.success(),
        "the gate exits non-zero when no daemon serves: {ready:?}"
    );
    assert!(
        String::from_utf8_lossy(&ready.stderr).contains("the daemon said no"),
        "the gate shows the daemon's errors: {ready:?}"
    );
}

/// The bell needs only its exit: `--quiet` prints nothing on either stream.
#[test]
fn poll_quiet_prints_nothing_and_poll_without_it_prints_the_batch() {
    let _serial = serial_guard();
    let key = format!("managed-poll-{}", std::process::id());
    let _session = launch_detached("managed-poll", &key);

    let quiet = run(&["poll", "--session", &key, "--quiet"]);
    let loud = run(&["poll", "--session", &key]);

    assert!(
        quiet.status.success(),
        "a poll of a live daemon exits 0: {quiet:?}"
    );
    assert!(
        quiet.stdout.is_empty() && quiet.stderr.is_empty(),
        "both streams stay empty for the bell: {quiet:?}"
    );
    assert!(
        String::from_utf8_lossy(&loud.stdout)
            .trim_start()
            .starts_with(BATCH_OPEN),
        "without --quiet the JSON array reaches stdout: {loud:?}"
    );
}

/// `poll --managed` finds the daemon that `create --managed` made for the same agent.
#[test]
fn poll_managed_finds_the_daemon_of_the_same_agent() {
    let _serial = serial_guard();
    let agent = std::process::id();
    let session = Session::named(&agent.to_string());
    let launched = launch(create_command("managed-poll-pid").args(["--managed", "--detach"]));
    assert!(launched.status.success(), "launcher failed: {launched:?}");
    let _ = session.state();

    let polled = run(&["poll", "--managed"]);

    assert!(
        polled.status.success(),
        "a poll of a live daemon exits 0: {polled:?}"
    );
    assert!(
        String::from_utf8_lossy(&polled.stdout)
            .trim_start()
            .starts_with(BATCH_OPEN),
        "the pid key reached the same daemon: {polled:?}"
    );
}

#[test]
fn ready_needs_a_target_and_refuses_two() {
    let none = run(&["ready"]);
    assert!(
        !none.status.success(),
        "a gate with nothing to wait for is a usage error: {none:?}"
    );
    let both = run(&["ready", "--session", "k", "--state-file", "/tmp/never.json"]);
    assert!(
        String::from_utf8_lossy(&both.stderr).contains("cannot be used with"),
        "two targets: {both:?}"
    );
}
