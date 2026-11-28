//! `--managed`, `--session` and `--detach`: the session files and the owner
//! pid that these flags derive, through the real binary.
//!
//! The test process is the agent. The binary is its child with no shell
//! between, so the walk to the agent finds the test process.

use std::fs::{self, DirBuilder};
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Instant;

use agent_gossip_test_fixtures as common;
use common::{CONNECT_TIMEOUT, KillOnDrop, POLL, serial_guard};
use habilis_network::util::{mesh_runtime_dir, process};

/// A poll prints a JSON array, so its text opens with this.
const BATCH_OPEN: &str = "[";

fn sessions_dir() -> PathBuf {
    common::runtime_base().join("sessions")
}

/// The engine refuses a folder that others can write to, and `create_dir_all`
/// follows the umask: 002 (the user default of Debian and Ubuntu) gives 775.
fn make_sessions_dir() {
    let mut folder = DirBuilder::new();
    folder.recursive(true).mode(0o700);
    folder
        .create(sessions_dir())
        .expect("the temp dir is writable");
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

/// A killed daemon leaves the gossip in a moment, and while it lives it still
/// belongs to this test process. The next test must not see it.
fn wait_until_gone(pid: u64) {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    while Instant::now() < deadline {
        let mut probe = Command::new("kill");
        probe.args(["-0", &pid.to_string()]).stderr(Stdio::null());
        if !probe.status().is_ok_and(|status| status.success()) {
            return;
        }
        std::thread::sleep(POLL);
    }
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
            wait_until_gone(pid);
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
/// that the walk found owns the daemon. The launcher prints nothing, and the
/// session's stderr file stays empty: `ready` names the agent.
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
        errors.is_empty(),
        "the stderr file holds errors only, or every reattach reports a daemon error: {errors:?}"
    );
    let ready = run(&["ready", "--session", &agent.to_string()]);
    let identity: serde_json::Value = serde_json::from_slice(&ready.stdout)
        .expect("ready prints its identity as one JSON object");
    assert_eq!(
        identity["agent"],
        process::comm_of(agent).unwrap_or_default(),
        "ready names the agent process that owns the daemon: {identity}"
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
    make_sessions_dir();
    fs::write(&session.stderr_file, "old errors\n").expect("the temp dir is writable");

    let output = launch(create_command("managed-rotate").args(["--session", &key, "--detach"]));

    assert!(output.status.success(), "launcher failed: {output:?}");
    let _ = session.state();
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
    let served = run(&["ready", "--session", key]);
    assert!(
        served.status.success(),
        "a test starts with a serving daemon, or `session` and `leave` race its first state write: {served:?}"
    );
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

/// A meta merge that fails must not hide the identity: the agent still needs
/// the gossip id and the nickname to go on. The daemon is killed after it
/// served once, so its state file is still fresh and the merge finds no daemon.
#[test]
fn a_failed_meta_merge_still_prints_the_identity_and_warns() {
    let _serial = serial_guard();
    let key = format!("managed-mergefail-{}", std::process::id());
    let session = launch_detached("managed-mergefail", &key);
    let first = run(&["ready", "--session", &key]);
    assert!(first.status.success(), "the daemon served once: {first:?}");
    let pid = session.state()["pid"]
        .as_u64()
        .expect("the state file holds the daemon pid");
    let mut kill = Command::new("kill");
    kill.args(["-9", &pid.to_string()]);
    assert!(
        kill.status().is_ok_and(|status| status.success()),
        "the daemon is killed so that no one answers the merge"
    );
    wait_until_gone(pid);

    let ready = run(&["ready", "--session", &key, "--model", "M", "--harness", "H"]);

    assert!(
        ready.status.success(),
        "a failed merge is a warning: the identity is still the product: {ready:?}"
    );
    let identity = stdout_json(&ready);
    assert!(
        identity["gossip"].is_string() && identity["nickname"].is_string(),
        "the identity is printed: {identity}"
    );
    assert!(
        String::from_utf8_lossy(&ready.stderr).contains("meta"),
        "stderr says that the meta entry was not written: {ready:?}"
    );
}

/// A daemon that never came up leaves its errors in the `.stderr` file, and
/// the gate shows them, so a wrong password reads as one.
#[test]
fn a_failed_ready_prints_the_session_stderr_file() {
    let key = format!("managed-failed-{}", std::process::id());
    let session = Session::named(&key);
    make_sessions_dir();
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

fn sessions_of(output: &Output) -> Vec<serde_json::Value> {
    stdout_json(output)["sessions"]
        .as_array()
        .expect("session prints a sessions array")
        .clone()
}

/// `session --session KEY` lists the daemon that holds the key, and no other.
#[test]
fn session_finds_a_daemon_by_its_key_and_only_that_one() {
    let _serial = serial_guard();
    let key = format!("managed-find-{}", std::process::id());
    let _session = launch_detached("managed-find", &key);

    let found = run(&["session", "--session", &key]);
    let other = run(&["session", "--session", "no-such-key"]);

    assert_eq!(
        sessions_of(&found).len(),
        1,
        "the key names one daemon: {found:?}"
    );
    assert!(
        sessions_of(&other).is_empty(),
        "another key names none: {other:?}"
    );
}

/// With no flag the anchor is the walk's agent, which is the pid key and the
/// owner of a `--managed --detach` daemon.
#[test]
fn session_without_a_flag_finds_the_daemon_of_the_agent() {
    let _serial = serial_guard();
    let session = Session::named(&std::process::id().to_string());
    let launched = launch(create_command("managed-default").args(["--managed", "--detach"]));
    assert!(launched.status.success(), "launcher failed: {launched:?}");
    let _ = session.state();

    let found = run(&["session"]);

    assert_eq!(
        sessions_of(&found).len(),
        1,
        "the walk's agent owns this daemon: {found:?}"
    );
}

/// `leave --session KEY` stops the daemon that holds the key and confirms it.
#[test]
fn leave_by_key_stops_that_daemon() {
    let _serial = serial_guard();
    let key = format!("managed-leave-{}", std::process::id());
    let session = launch_detached("managed-leave", &key);

    let left = run(&["leave", "--session", &key]);

    assert!(
        left.status.success(),
        "leave exits 0 after it stopped the daemon: {left:?}"
    );
    let report = stdout_json(&left);
    assert_eq!(
        report["left"][0]["confirmed"], true,
        "the daemon is gone, not only its file: {report}"
    );
    assert!(
        !session.state_file.exists(),
        "a daemon that left removes its state file"
    );
}

fn signal(pid: u64, flag: &str) {
    let mut kill = Command::new("kill");
    kill.args([flag, &pid.to_string()]);
    assert!(
        kill.status().is_ok_and(|status| status.success()),
        "kill {flag} {pid} reaches the daemon"
    );
}

/// A stopped process ignores SIGTERM, so a test that fails with a stopped
/// daemon would leave it behind. The guard resumes it when the test ends.
struct Resume(u64);

impl Drop for Resume {
    fn drop(&mut self) {
        let mut resume = Command::new("kill");
        resume
            .args(["-CONT", &self.0.to_string()])
            .stderr(Stdio::null());
        let _ = resume.status();
    }
}

/// A stopped daemon accepts the connect and never answers. `leave` cannot know
/// that it is not busy, so it keeps the state file and says how to go on: the
/// reason names the pid and `kill -9`, and after the kill `leave` succeeds.
#[test]
fn leave_names_the_way_out_for_a_daemon_that_hangs() {
    let _serial = serial_guard();
    let key = format!("managed-hung-{}", std::process::id());
    let session = launch_detached("managed-hung", &key);
    let pid = session.state()["pid"]
        .as_u64()
        .expect("the state file holds the daemon pid");
    signal(pid, "-STOP");
    let _resume = Resume(pid);

    let left = run(&["leave", "--session", &key]);

    assert_eq!(
        left.status.code(),
        Some(1),
        "a daemon that does not answer can be alive: {left:?}"
    );
    let report = stdout_json(&left);
    let reason = report["unknown"][0]["reason"]
        .as_str()
        .expect("the unknown entry carries a reason");
    assert!(
        reason.contains(&format!("kill -9 {pid}")) && reason.contains("run leave again"),
        "the reason names the pid and the way out: {reason}"
    );
    assert!(
        session.state_file.exists(),
        "leave keeps the state file of a daemon that can be alive"
    );

    signal(pid, "-9");
    wait_until_gone(pid);
    let again = run(&["leave", "--session", &key]);

    assert!(
        again.status.success(),
        "after the kill, leave finds no daemon and exits 0: {again:?}"
    );
}

/// Opens a folder that a test closed, so the daemon can remove its socket and
/// the test can remove the folder.
struct Reopen(PathBuf);

impl Drop for Reopen {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
    }
}

/// A closed gossip folder hides its sockets from the list of daemons. The state
/// file still names the daemon, so `doctor` tries that socket and shows a line.
#[test]
fn doctor_shows_a_daemon_in_a_closed_gossip_folder() {
    let _serial = serial_guard();
    let key = format!("managed-closed-{}", std::process::id());
    let _session = launch_detached("managed-closed", &key);
    let ready = run(&["ready", "--session", &key]);
    let gossip = stdout_json(&ready)["gossip"]
        .as_str()
        .expect("ready prints the gossip id")
        .to_owned();
    let folder = mesh_runtime_dir(&common::runtime_base(), &gossip);
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o000))
        .expect("the test owns the gossip folder");
    let _reopen = Reopen(folder.clone());
    if fs::read_dir(&folder).is_ok() {
        eprintln!("skipped: this user reads a folder of mode 000 (root), so nothing is denied");
        return;
    }

    let report = run(&["doctor", "--no-probe"]);

    let text = String::from_utf8_lossy(&report.stdout);
    assert!(
        text.contains("denied access to the daemon socket"),
        "doctor must show the daemon that a closed folder hides: {report:?}"
    );
}

/// The Stop hook of a turn with no bell armed refuses the stop, for the key it
/// is given by flag.
#[test]
fn bell_check_by_key_refuses_a_stop_with_no_bell() {
    let _serial = serial_guard();
    let key = format!("managed-bell-{}", std::process::id());
    let _session = launch_detached("managed-bell", &key);

    let checked = run(&["bell-check", "--session", &key, "--grace-ms", "0"]);

    assert_eq!(
        checked.status.code(),
        Some(3),
        "a session with no bell blocks the stop: {checked:?}"
    );
    assert!(
        String::from_utf8_lossy(&checked.stdout).contains("gossip bell not armed"),
        "the refusal says why: {checked:?}"
    );
}

/// Run `bell-check --protocol antigravity` the way agy runs a hook: through a
/// shell that stays alive, so the command's parent is a shell and not the agent.
fn antigravity_check(extra: &[&str], stdin: &str) -> Output {
    let mut command = Command::new("sh");
    command.args(["-c", "\"$0\" \"$@\"; code=$?; exit $code"]);
    command.arg(common::bin());
    command.args(["bell-check", "--protocol", "antigravity", "--grace-ms", "0"]);
    command.args(extra);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("sh exists on every unix host");
    let mut pipe = child.stdin.take().expect("stdin is piped");
    std::io::Write::write_all(&mut pipe, stdin.as_bytes()).expect("the hook payload is written");
    drop(pipe);
    child.wait_with_output().expect("bell-check exits")
}

/// A process that is no descendant of this test: a shell starts it in the
/// background and exits, so init adopts it. Dropping it kills it.
struct UnrelatedOwner(u32);

impl UnrelatedOwner {
    fn start() -> Self {
        let started = Command::new("sh")
            .args(["-c", "sleep 600 >/dev/null 2>&1 & echo $!"])
            .output()
            .expect("sh exists on every unix host");
        let pid = String::from_utf8_lossy(&started.stdout)
            .trim()
            .parse()
            .expect("the shell prints the pid of the background sleep");
        Self(pid)
    }
}

impl Drop for UnrelatedOwner {
    fn drop(&mut self) {
        let mut kill = Command::new("kill");
        kill.arg(self.0.to_string()).stderr(Stdio::null());
        let _ = kill.status();
    }
}

/// A daemon that an unrelated process owns, so only its key can find it from here.
fn launch_owned_by_another_process(name: &str, key: &str) -> (Session, UnrelatedOwner) {
    let owner = UnrelatedOwner::start();
    let session = Session::named(key);
    let output =
        launch(create_command(name).args(["--session", key, "--owner-pid", &owner.0.to_string()]));
    assert!(output.status.success(), "launcher failed: {output:?}");
    let _ = session.state();
    (session, owner)
}

/// agy gives its Stop hook the conversation id on stdin. That id is the key
/// when the hook names no session, so the hook finds the daemon of its own
/// conversation even when another process owns that daemon.
#[test]
fn the_agy_hook_takes_its_key_from_the_conversation_id_on_stdin() {
    let _serial = serial_guard();
    let key = format!("managed-conv-{}", std::process::id());
    let (_session, _owner) = launch_owned_by_another_process("managed-conv", &key);
    let payload = format!(r#"{{"terminationReason":"NO_TOOL_CALL","conversationId":"{key}"}}"#);

    let checked = antigravity_check(&[], &payload);

    assert!(
        String::from_utf8_lossy(&checked.stdout).contains("\"decision\":\"continue\""),
        "the hook refuses the stop for the daemon with this key: {checked:?}"
    );
}

/// A conversation id that no daemon holds must not leave the gossip deaf: the
/// hook falls back to the daemons that the agent owns and that hold the pid
/// key, found by the walk past the shell that runs the hook.
#[test]
fn the_agy_hook_falls_back_to_the_agent_when_no_daemon_has_the_key() {
    let _serial = serial_guard();
    let agent = std::process::id();
    let _session = Session::named(&agent.to_string());
    let output = launch(create_command("managed-fallback").args(["--managed", "--detach"]));
    assert!(output.status.success(), "launcher failed: {output:?}");
    let served = run(&["ready", "--managed"]);
    assert!(
        served.status.success(),
        "the daemon serves before the hook runs: {served:?}"
    );
    let payload =
        r#"{"terminationReason":"NO_TOOL_CALL","conversationId":"a-conversation-with-no-daemon"}"#;

    let checked = antigravity_check(&[], payload);

    assert!(
        String::from_utf8_lossy(&checked.stdout).contains("\"decision\":\"continue\""),
        "the daemon with the pid key still gets its bell checked: {checked:?}"
    );
}

/// A self subagent of agy has its own conversation id and the same agent
/// process. A daemon that the agent owns under the key of another conversation
/// must not refuse its stop.
#[test]
fn the_agy_hook_ignores_a_daemon_that_holds_the_key_of_another_conversation() {
    let _serial = serial_guard();
    let key = format!("managed-foreign-{}", std::process::id());
    let _session = launch_detached("managed-foreign", &key);
    let served = run(&["ready", "--session", &key]);
    assert!(
        served.status.success(),
        "the daemon serves before the hook runs: {served:?}"
    );
    let payload =
        r#"{"terminationReason":"NO_TOOL_CALL","conversationId":"a-conversation-with-no-daemon"}"#;

    let checked = antigravity_check(&[], payload);

    assert_eq!(
        String::from_utf8_lossy(&checked.stdout).trim(),
        "{}",
        "a daemon of conversation A must not refuse the stop of conversation B: {checked:?}"
    );
}

/// A daemon that belongs to another agent is not this hook's business.
#[test]
fn the_agy_hook_ignores_a_daemon_of_another_conversation() {
    let _serial = serial_guard();
    let key = format!("managed-other-{}", std::process::id());
    let (_session, _owner) = launch_owned_by_another_process("managed-other", &key);
    let payload =
        r#"{"terminationReason":"NO_TOOL_CALL","conversationId":"a-conversation-with-no-daemon"}"#;

    let checked = antigravity_check(&[], payload);

    assert_eq!(
        String::from_utf8_lossy(&checked.stdout).trim(),
        "{}",
        "nothing of this agent lacks a bell: {checked:?}"
    );
}

#[test]
fn a_key_and_a_pid_cannot_both_name_the_session() {
    for command in ["session", "leave", "bell-check"] {
        let both = run(&[command, "--session", "k", "--session-pid", "1"]);
        assert!(
            String::from_utf8_lossy(&both.stderr).contains("cannot be used with"),
            "{command} takes one anchor: {both:?}"
        );
    }
}
