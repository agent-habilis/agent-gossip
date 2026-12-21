//! A file that `a2a fetch --nickname` received lives in the runtime base while its session runs.

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use agent_gossip_test_fixtures::{isolated_runtime_base, runtime_base, test_cmd};

/// A stand-in for the agent process: the owner of the members, and the pid that names its session.
struct Anchor(Child);

impl Drop for Anchor {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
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

/// Start a member as the skill does, and give its gossip id.
fn start(command: &[&str], owner: &str, state_file: &Path) -> String {
    let state_file = state_file.to_str().expect("the test makes a UTF-8 path");
    let mut launch = test_cmd();
    launch
        .args(command)
        .args(["--owner-pid", owner, "--state-file", state_file])
        .stdout(Stdio::null());
    let launched = launch.status().expect("the launcher starts");
    assert!(
        launched.success(),
        "the launcher detaches the daemon and exits 0"
    );
    let (ready, identity, why) = run(&["ready", "--state-file", state_file]);
    assert!(ready, "the daemon serves: {why}");
    let identity: serde_json::Value = serde_json::from_str(&identity).expect("ready prints JSON");
    identity["gossip"]
        .as_str()
        .expect("ready names the gossip")
        .to_owned()
}

fn accessed(file: &Path) -> SystemTime {
    std::fs::metadata(file)
        .and_then(|metadata| metadata.accessed())
        .expect("the received file is there")
}

/// A cleaner of old temp files deletes a file whose times are all old. The daemon of the session sets the access
/// time of each received file to now, as the engine does for its own files, so the files stay while the session runs.
#[test]
fn the_daemon_keeps_its_received_files_fresh() {
    let _base = isolated_runtime_base();
    let anchor = Anchor(
        Command::new("sleep")
            .arg("600")
            .spawn()
            .expect("sleep is on every Unix host"),
    );
    let owner = anchor.0.id().to_string();
    let files = runtime_base().join("files");
    std::fs::create_dir_all(&files).expect("the runtime base is writable");
    let gossip = start(
        &["create", "--name", "received", "--lookup", "loopback"],
        &owner,
        &files.join("first.json"),
    );

    let received = runtime_base()
        .join(&gossip[..16])
        .join("fetcher.recv")
        .join("report.pdf");
    std::fs::create_dir_all(received.parent().expect("a file path has a parent"))
        .expect("the mesh folder is writable");
    std::fs::write(&received, b"report").expect("the folder is writable");
    let old = SystemTime::now() - Duration::from_hours(240);
    std::fs::File::options()
        .write(true)
        .open(&received)
        .and_then(|file| {
            file.set_times(
                std::fs::FileTimes::new()
                    .set_accessed(old)
                    .set_modified(old),
            )
        })
        .expect("the test owns the file");

    start(
        &["join", &gossip, "--nickname", "fetcher"],
        &owner,
        &files.join("fetcher.json"),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while accessed(&received) < old + Duration::from_hours(24) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    let fresh = accessed(&received) >= old + Duration::from_hours(24);

    let (left, _, why) = run(&["leave", "--session-pid", &owner]);
    assert!(left, "leave runs: {why}");
    assert!(
        fresh,
        "the daemon of fetcher sets the access time of its received file to now, so a cleaner keeps it"
    );
}
