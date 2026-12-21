//! A session whose daemon runs but whose registry file is gone reports the room as lost.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

use agent_gossip_test_fixtures::{runtime_base, test_cmd};

/// A stand-in for the agent process: the owner of the member, and the pid that names its session.
struct Anchor(Child);

impl Anchor {
    fn start() -> Self {
        let child = Command::new("sleep")
            .arg("600")
            .spawn()
            .expect("sleep is on every Unix host");
        Self(child)
    }

    fn pid(&self) -> String {
        self.0.id().to_string()
    }
}

impl Drop for Anchor {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A daemon held stopped. The refresh of a daemon restores a deleted registry file on its 10 s tick, so a test
/// that deletes the file and then reads the lost room depends on the phase of that tick while the daemon runs.
/// A stopped daemon runs no tick, and its control socket still takes a connection, which the kernel queues.
struct Stopped(u32);

impl Stopped {
    fn hold(pid: u32) -> Self {
        assert!(
            signal("-STOP", pid),
            "the daemon {pid} runs and the test owns it"
        );
        Self(pid)
    }
}

impl Drop for Stopped {
    fn drop(&mut self) {
        let _ = signal("-CONT", self.0);
    }
}

fn signal(name: &str, pid: u32) -> bool {
    Command::new("kill")
        .args([name, &pid.to_string()])
        .status()
        .is_ok_and(|status| status.success())
}

fn run(args: &[&str]) -> (bool, String, String) {
    let output = test_cmd()
        .args(args)
        .output()
        .expect("the binary under test starts");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// Start a member as the skill does: the session file of the anchor is its state file, and the anchor owns it.
fn start_member(anchor: &Anchor, name: &str) -> (String, String) {
    start_member_owned_by(anchor, anchor, name)
}

/// Start a member whose state file is the session file of `anchor` and whose owner is `owner`.
fn start_member_owned_by(anchor: &Anchor, owner: &Anchor, name: &str) -> (String, String) {
    let (named, state_file, why) = run(&["session-file", "--session-pid", &anchor.pid()]);
    assert!(named, "the anchor is a live process: {why}");
    let state_file = state_file.trim().to_owned();
    std::fs::create_dir_all(
        PathBuf::from(&state_file)
            .parent()
            .expect("a file path has a parent"),
    )
    .expect("the runtime base is writable");
    let mut create: Command = test_cmd();
    create
        .args(["create", "--name", name, "--lookup", "loopback"])
        .args(["--owner-pid", &owner.pid(), "--state-file", &state_file])
        .stdout(Stdio::null());
    let launched = create.status().expect("the launcher starts");
    assert!(
        launched.success(),
        "the launcher detaches the daemon and exits 0"
    );
    let (ready, identity, ready_error) = run(&["ready", "--state-file", &state_file]);
    assert!(ready, "the daemon serves: {ready_error}");
    let identity: serde_json::Value = serde_json::from_str(&identity).expect("ready prints JSON");
    let field = |key: &str| {
        identity[key]
            .as_str()
            .expect("ready names the member")
            .to_owned()
    };
    (field("gossip"), field("nickname"))
}

fn session(anchor: &Anchor) -> (bool, serde_json::Value) {
    let (ok, report, why) = run(&["session", "--session-pid", &anchor.pid()]);
    let report =
        serde_json::from_str(&report).unwrap_or_else(|_| panic!("session prints JSON: {why}"));
    (ok, report)
}

fn daemon_pid(report: &serde_json::Value) -> u32 {
    let pid = report["sessions"][0]["pid"]
        .as_u64()
        .unwrap_or_else(|| panic!("a live room names its daemon: {report}"));
    u32::try_from(pid).expect("a pid fits in 32 bits")
}

fn lock_file(nickname: &str) -> PathBuf {
    let locks = runtime_base().join("locks");
    let suffix = format!("-{nickname}.lock");
    let mut entries = std::fs::read_dir(&locks).expect("a running daemon has a registry");
    entries
        .find_map(|entry| {
            let path = entry.expect("the registry lists").path();
            path.to_string_lossy().ends_with(&suffix).then_some(path)
        })
        .expect("the daemon wrote its registry file")
}

#[test]
fn a_session_whose_registry_file_is_gone_reports_the_room_as_lost() {
    let anchor = Anchor::start();
    let (gossip, nickname) = start_member(&anchor, "lost-room");
    let (listed, live_report) = session(&anchor);
    assert!(listed, "a live room is listed");
    assert_eq!(
        live_report["sessions"][0]["nickname"],
        nickname.as_str(),
        "{live_report}"
    );

    let stopped = Stopped::hold(daemon_pid(&live_report));
    std::fs::remove_file(lock_file(&nickname)).expect("the test may delete the registry file");

    let (ok, report) = session(&anchor);
    assert!(!ok, "a lost room is an error, not an empty list: {report}");
    assert_eq!(report["ok"], false, "{report}");
    assert_eq!(report["reason"], "room_lost", "{report}");
    assert_eq!(report["gossip"], gossip.as_str(), "{report}");
    assert_eq!(report["nickname"], nickname.as_str(), "{report}");
    let hint = report["hint"].as_str().unwrap_or_default();
    assert!(
        hint.contains("is refused") && !hint.contains("twin"),
        "the engine refuses a join of a live nickname, and the hint says so: {report}"
    );

    drop(stopped);
    let (left, _, why) = run(&["leave", "--session-pid", &anchor.pid()]);
    assert!(left, "leave runs: {why}");
}

/// The engine refuses the twin before it writes a file, so the join ends at once.
const TWIN_REFUSAL: std::time::Duration = std::time::Duration::from_secs(20);

#[test]
fn a_join_of_a_lost_room_is_refused_and_starts_no_twin() {
    let anchor = Anchor::start();
    let (gossip, nickname) = start_member(&anchor, "lost-twin");
    let (_, live_report) = session(&anchor);
    let _stopped = Stopped::hold(daemon_pid(&live_report));
    std::fs::remove_file(lock_file(&nickname)).expect("the test may delete the registry file");

    let mut join: Command = test_cmd();
    join.args(["join", "--nickname", &nickname, &gossip])
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut twin: Child = join.spawn().expect("the binary under test starts");
    let deadline = std::time::Instant::now() + TWIN_REFUSAL;
    let status = loop {
        if let Some(status) = twin.try_wait().expect("the twin can be waited on") {
            break Some(status);
        }
        if std::time::Instant::now() >= deadline {
            let _ = twin.kill();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    let mut why = String::new();
    std::io::Read::read_to_string(&mut twin.stderr.take().expect("stderr is piped"), &mut why)
        .expect("stderr is text");
    let status = status.unwrap_or_else(|| panic!("the twin of a live member started: {why}"));
    assert!(
        !status.success(),
        "the live daemon holds the nickname, so the engine stops the start: {why}"
    );
    assert!(
        why.contains(&format!(
            "another daemon already runs as {nickname} on mesh"
        )),
        "the refusal says why: {why}"
    );

    let (_, report) = session(&anchor);
    assert_eq!(
        report["reason"], "room_lost",
        "the first daemon still serves: {report}"
    );
}

/// The flags --state-file and --owner-pid are independent, so a daemon can write the session file of one
/// process and be owned by another. Its registry file is there, so its room is not lost.
#[test]
fn a_room_that_a_daemon_of_another_owner_serves_is_not_lost() {
    let anchor = Anchor::start();
    let owner = Anchor::start();
    let (_, nickname) = start_member_owned_by(&anchor, &owner, "other-owner");

    let (_, report) = session(&anchor);
    assert_ne!(
        report["reason"], "room_lost",
        "the registry file of {nickname} is there, so the room is not lost: {report}"
    );

    let (left, _, why) = run(&["leave", "--session-pid", &owner.pid()]);
    assert!(left, "leave runs: {why}");
}

/// A session can own more than 1 room. A lost room is an error, but the report still lists the rooms that
/// commands find, so that a reattach can offer them.
#[test]
fn a_lost_room_does_not_hide_the_live_rooms_of_the_session() {
    let anchor = Anchor::start();
    let other_file = Anchor::start();
    let (_, lost) = start_member(&anchor, "lost-one");
    let (live_gossip, live) = start_member_owned_by(&other_file, &anchor, "live-one");
    let (_, before) = session(&anchor);
    let lost_pid = before["sessions"]
        .as_array()
        .and_then(|rooms| rooms.iter().find(|room| room["nickname"] == lost.as_str()))
        .and_then(|room| room["pid"].as_u64())
        .unwrap_or_else(|| panic!("both rooms are listed before the delete: {before}"));

    let stopped = Stopped::hold(u32::try_from(lost_pid).expect("a pid fits in 32 bits"));
    std::fs::remove_file(lock_file(&lost)).expect("the test may delete the registry file");
    let (ok, report) = session(&anchor);
    drop(stopped);

    assert!(!ok, "a lost room is still an error: {report}");
    assert_eq!(report["reason"], "room_lost", "{report}");
    assert_eq!(report["nickname"], lost.as_str(), "{report}");
    assert_eq!(report["sessions"][0]["nickname"], live.as_str(), "{report}");
    assert_eq!(
        report["sessions"][0]["gossip"],
        live_gossip.as_str(),
        "{report}"
    );
    let hint = report["hint"].as_str().unwrap_or_default();
    assert!(
        hint.contains("within 10 s") && hint.contains("run session again"),
        "the engine restores the registry file on its refresh, and the hint says so: {report}"
    );

    let (left, _, why) = run(&["leave", "--session-pid", &anchor.pid()]);
    assert!(left, "leave runs: {why}");
}
