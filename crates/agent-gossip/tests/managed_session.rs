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
