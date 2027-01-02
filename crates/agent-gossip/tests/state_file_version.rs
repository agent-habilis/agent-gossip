//! The state file of a daemon records the version of its binary.

use agent_gossip_test_fixtures as common;
use common::Node;

/// A daemon whose event loop no longer runs answers no command, so the file is the one place
/// where `doctor` and each command can still read which binary it runs.
#[test]
fn the_state_file_records_the_version_of_the_daemon() {
    let _serial = common::serial_guard();
    let dir = std::env::temp_dir().join(format!("ag-state-version-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the test temp directory is writable");
    let state_file = dir.join("session.json");
    let path = state_file.display().to_string();
    let (alice, mesh) = Node::create_flags("itest-state-version", &[("--state-file", &path)]);
    assert!(
        alice.wait_ready(&mesh),
        "a ready daemon has written its state file"
    );

    let raw = std::fs::read_to_string(&state_file).expect("a serving daemon keeps this file");
    let state: serde_json::Value = serde_json::from_str(&raw).expect("the daemon writes JSON");
    drop(alice);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        state["version"],
        agent_gossip::version(),
        "the test and the daemon are one build, so the daemon records the same text"
    );
}
