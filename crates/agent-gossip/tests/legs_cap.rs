//! Integration tests for the caps on the own legs that wait for their send.

use std::time::{Duration, Instant};

use agent_gossip::MAX_MESSAGE_SIZE;
use agent_gossip_test_fixtures as common;
use common::Node;

/// A cap of 0 makes the first leg refuse, so the test needs no peer that hangs. The refusal comes
/// from the real send path of the daemon: `a2a status` reaches it through the event loop. The
/// opening of a call is not an own leg (the initiator opens its record when it dispatches the
/// call), so the leg here is the status of a worker.
#[test]
fn a_task_leg_past_the_own_legs_cap_is_refused_with_the_reason() {
    let _serial = common::serial_guard();
    let (alice, mesh) = Node::create_named("itest-own-cap");
    let capped = Node::join_flags(&mesh, "own-cap-bob", &[("--own-legs-cap", "0")]);
    let open = Node::join(&mesh, "own-cap-carol");
    for node in [&alice, &capped, &open] {
        assert!(node.wait_ready(&mesh), "{} must be ready", node.nickname);
    }
    let task_capped = common::cli_task_create(&mesh, &alice.nickname, &capped.nickname, "build it");
    let task_open = common::cli_task_create(&mesh, &alice.nickname, &open.nickname, "build it");

    let status = |worker: &Node, task: &str| {
        let mut command = common::test_cmd();
        command
            .args([
                "a2a",
                "status",
                "--gossip",
                &mesh,
                "--nickname",
                &worker.nickname,
            ])
            .args(["--task-id", task, "--state", "working"])
            .args(["--text", "on it", "--progress", "50"]);
        command
            .output()
            .expect("the test binary must start, or no refusal can be read")
    };
    let refused = status(&capped, &task_capped);
    let error = String::from_utf8_lossy(&refused.stderr);
    assert!(
        !refused.status.success(),
        "a cap of 0 leaves no room, so the command must exit with an error"
    );
    assert!(
        error.contains("0 own task legs still wait for their send (limit 0)"),
        "the caller must get the reason, got: {error}"
    );

    // The control: a worker with the default cap sends the same leg.
    let accepted = status(&open, &task_open);
    assert!(
        accepted.status.success(),
        "a node with the default cap sends its task leg: {}",
        String::from_utf8_lossy(&accepted.stderr)
    );
}

/// Only a content leg that is split into shards waits in the list of unsent legs: a single frame
/// has its verdict at once. A cap of 0 therefore refuses a body that needs shards, and still sends
/// a body of one frame.
#[test]
fn a_content_leg_past_the_unsent_legs_cap_is_refused_with_the_reason() {
    let _serial = common::serial_guard();
    let (alice, mesh) = Node::create_flags("itest-unsent-cap", &[("--unsent-legs-cap", "0")]);
    let bob = Node::join(&mesh, "unsent-cap-bob");
    assert!(
        alice.wait_ready(&mesh),
        "the refusal comes from a daemon that serves commands"
    );
    assert!(
        bob.wait_ready(&mesh),
        "the peer must be up, or the refusal could come from a missing peer"
    );
    common::await_peer_card_cli(&mesh, &alice.nickname, &bob.nickname);
    common::await_peer_card_cli(&mesh, &bob.nickname, &alice.nickname);

    // Several times the size of one frame, so the body must be split into shards.
    let split = "abcd ".repeat(MAX_MESSAGE_SIZE);
    let refused = common::cli_msg_raw(&mesh, &alice.nickname, &bob.nickname, &split);
    let error = String::from_utf8_lossy(&refused.stderr);
    assert!(
        !refused.status.success(),
        "a cap of 0 leaves no room, so the command must exit with an error"
    );
    assert!(
        error.contains("0 own content legs still wait for their send (limit 0)"),
        "the caller must get the count limit, not the byte limit, got: {error}"
    );

    // The control: a body of one frame never waits in the list, so a cap of 0 does not refuse it.
    let single = common::cli_msg_raw(&mesh, &alice.nickname, &bob.nickname, "hello");
    assert!(
        single.status.success(),
        "a single frame takes no slot, so a cap of 0 sends it: {}",
        String::from_utf8_lossy(&single.stderr)
    );

    let accepted = common::cli_msg_raw(&mesh, &bob.nickname, &alice.nickname, &split);
    assert!(
        accepted.status.success(),
        "a node with the default cap sends its split content leg: {}",
        String::from_utf8_lossy(&accepted.stderr)
    );
}

/// A cancel is the decision of the canceller, so it holds even when its leg cannot leave: here a cap
/// of 0 refuses the leg. The canceller's task list ends the row at once, and the worker, which beats
/// on a task that is over, gets the cancel then.
#[test]
fn a_cancel_whose_leg_cannot_leave_still_ends_the_task_on_both_sides() {
    let _serial = common::serial_guard();
    let (alice, mesh) = Node::create_flags("itest-cancel-cap", &[("--own-legs-cap", "0")]);
    let bob = Node::join_flags(&mesh, "cancel-cap-bob", &[("--task-keepalive-secs", "1")]);
    for node in [&alice, &bob] {
        assert!(node.wait_ready(&mesh), "{} must be ready", node.nickname);
    }
    let task_id = common::cli_task_create(&mesh, &alice.nickname, &bob.nickname, "never mind");

    let params = serde_json::json!({ "id": task_id }).to_string();
    let mut command = common::test_cmd();
    command
        .args(["a2a", "call", "--gossip", &mesh])
        .args(["--nickname", &alice.nickname, "--to", &bob.nickname])
        .args(["--method", "CancelTask", "--params", &params]);
    let canceled = command
        .output()
        .expect("the test binary must start, or no answer can be read");
    let reply = String::from_utf8_lossy(&canceled.stdout);
    assert!(
        reply.contains("TASK_STATE_CANCELED"),
        "the refused leg does not refuse the cancel: {reply} {}",
        String::from_utf8_lossy(&canceled.stderr)
    );

    let ends = |node: &Node, own: bool| {
        let polled = common::cli_poll(&mesh, &node.nickname, Some("start"));
        let events: Vec<serde_json::Value> =
            serde_json::from_str(&polled).expect("poll returns a JSON array");
        let of_task = events
            .iter()
            .filter(|event| event["event"] == "task" && event["task_id"] == task_id.as_str());
        of_task
            .filter(|event| {
                event["state"] == "canceled" && (event["self"] == serde_json::json!(true)) == own
            })
            .count()
    };
    assert_eq!(ends(&alice, true), 1, "the row of alice ends at the call");
    let deadline = Instant::now() + common::MSG_TIMEOUT;
    while ends(&bob, false) == 0 {
        assert!(Instant::now() < deadline, "bob never heard of the cancel");
        std::thread::sleep(Duration::from_millis(200));
    }
}
