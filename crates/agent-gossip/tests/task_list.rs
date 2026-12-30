//! The task list a daemon keeps beside its state file for a status line.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use agent_gossip_test_fixtures as common;
use common::Node;

fn state_file_in(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ag-tasklist-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the test temp directory is writable");
    dir.join("session.json")
}

/// The `tasks` rows of the list the state file names, once the state file names one.
fn task_rows(state_file: &Path) -> Option<Vec<serde_json::Value>> {
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(state_file).ok()?).ok()?;
    let tasks_file = state["tasks_file"].as_str()?;
    let list: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(tasks_file).ok()?).ok()?;
    list["tasks"].as_array().cloned()
}

/// The task list the state file names, once the state file names one.
fn task_list(state_file: &Path) -> Option<serde_json::Value> {
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(state_file).ok()?).ok()?;
    let tasks_file = state["tasks_file"].as_str()?;
    serde_json::from_str(&std::fs::read_to_string(tasks_file).ok()?).ok()
}

/// The `role` of an agent's own meta entry is in its list as soon as the merge answers, cleaned,
/// and no other key of the entry puts one there.
#[test]
fn the_role_of_the_own_meta_entry_is_in_the_task_list() {
    let _serial = common::serial_guard();
    let state_file = state_file_in("role");
    let path = state_file.display().to_string();
    let (alice, mesh) = Node::create_flags("itest-role", &[("--state-file", &path)]);
    assert!(alice.wait_ready(&mesh), "the daemon must serve a merge");
    let merge = |entry: serde_json::Value| {
        let output = common::cli_channel_merge(
            agent_gossip::Channel::Meta,
            &mesh,
            &alice.nickname,
            &entry.to_string(),
        );
        assert!(output.status.success(), "meta merge failed: {output:?}");
        task_list(&state_file).map(|list| list["role"].clone())
    };

    let null = Some(serde_json::Value::Null);
    assert_eq!(
        merge(serde_json::json!({ "model": "x", "host": "y" })),
        null,
        "only the role key is a role"
    );
    assert_eq!(
        merge(serde_json::json!({ "role": "reviews\u{7} the docs" })),
        Some("reviews the docs".into()),
        "a control character would garble the header"
    );
    assert_eq!(
        merge(serde_json::json!({ "role": "x".repeat(500) })),
        Some("x".repeat(120).into()),
        "a role is one short text"
    );
    assert_eq!(
        merge(serde_json::json!({ "role": null })),
        null,
        "a cleared role leaves the list"
    );
    drop(alice);
    if let Some(dir) = state_file.parent() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// 2 daemons whose state file names differ only in their end keep a list each.
#[test]
fn two_runs_with_near_state_file_names_keep_a_task_list_each() {
    let _serial = common::serial_guard();
    let first_state = state_file_in("near").with_file_name("alice.state.json");
    let second_state = first_state.with_file_name("alice.json");
    let first_path = first_state.display().to_string();
    let second_path = second_state.display().to_string();
    let (first, mesh) = Node::create_flags("itest-nearnames", &[("--state-file", &first_path)]);
    let second = Node::join_flags(&mesh, "nearnames-second", &[("--state-file", &second_path)]);
    assert!(first.wait_ready(&mesh), "the first daemon must serve");
    assert!(second.wait_ready(&mesh), "the second daemon must serve");

    for (node, role) in [(&first, "first"), (&second, "second")] {
        let output = common::cli_channel_merge(
            agent_gossip::Channel::Meta,
            &mesh,
            &node.nickname,
            &serde_json::json!({ "role": role }).to_string(),
        );
        assert!(output.status.success(), "meta merge failed: {output:?}");
    }

    let role_of = |state_file: &Path| task_list(state_file).map(|list| list["role"].clone());
    assert_eq!(
        role_of(&second_state),
        Some("second".into()),
        "the list of the second daemon"
    );
    assert_eq!(
        role_of(&first_state),
        Some("first".into()),
        "the second daemon wrote over the list of the first"
    );
    drop((first, second));
    if let Some(dir) = first_state.parent() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// A task the daemon is a party to shows in its list as soon as it opens, on both sides, with the
/// peer, the direction and the label a status line draws.
#[test]
fn an_open_task_is_in_the_task_list_of_both_daemons() {
    let _serial = common::serial_guard();
    let alice_state = state_file_in("alice");
    let bob_state = state_file_in("bob");
    let alice_path = alice_state.display().to_string();
    let bob_path = bob_state.display().to_string();
    let (alice, mesh) = Node::create_flags("itest-tasklist", &[("--state-file", &alice_path)]);
    let bob = Node::join_flags(&mesh, "tasklist-bob", &[("--state-file", &bob_path)]);
    assert!(
        alice.wait_ready(&mesh),
        "the sender must serve to open a task"
    );
    assert!(
        bob.wait_ready(&mesh),
        "the worker must serve to take a task"
    );

    let task_id = common::cli_task_create(&mesh, &alice.nickname, &bob.nickname, "count files");

    let deadline = Instant::now() + Duration::from_secs(20);
    let mut seen = (None, None);
    while Instant::now() < deadline {
        seen = (task_rows(&alice_state), task_rows(&bob_state));
        let id = task_id.as_str();
        let has_task = |rows: &Option<Vec<serde_json::Value>>| {
            rows.as_deref()
                .is_some_and(|rows| rows.iter().any(|row| row["id"] == id))
        };
        if has_task(&seen.0) && has_task(&seen.1) {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let (sent, received) = seen;
    let sent = sent.expect("alice's state file names a task list holding the task");
    let received = received.expect("bob's state file names a task list holding the task");
    let alice_row = sent
        .iter()
        .find(|row| row["id"] == task_id.as_str())
        .expect("the sender lists the task it sent");
    let bob_row = received
        .iter()
        .find(|row| row["id"] == task_id.as_str())
        .expect("the worker lists the task it took");
    assert_eq!(alice_row["direction"], "sent", "the sender's row");
    assert_eq!(
        alice_row["peer"],
        bob.nickname.as_str(),
        "the sender names the worker"
    );
    assert_eq!(bob_row["direction"], "received", "the worker's row");
    assert_eq!(
        bob_row["peer"],
        alice.nickname.as_str(),
        "the worker names the sender"
    );
    assert!(
        alice_row["state"].as_str().is_some() && alice_row["updated"].as_u64().is_some(),
        "each row has a state and a time: {alice_row}"
    );
    // The daemons write into these folders until they stop.
    drop((alice, bob));
    for state_file in [&alice_state, &bob_state] {
        if let Some(dir) = state_file.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
