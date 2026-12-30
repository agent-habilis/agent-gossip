//! Integration tests of when a self echo appears: after a delivery, or at once for an end this
//! node decided.

use std::time::Duration;

use agent_gossip::a2a::status_update_params;
use agent_gossip::output_event::OutputEvent;
use agent_gossip_test_fixtures as common;
use common::{MSG_TIMEOUT, Node, SHORT_EVICT, meshed_pair};

fn has_self_echo(events: &[OutputEvent], text: &str) -> bool {
    events.iter().any(|event| {
        matches!(
            event,
            OutputEvent::Message { message, is_self: true, .. }
                if status_update_params::chat_text(message).as_deref() == Some(text)
        )
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn msg_to_a_live_peer_echoes_after_delivery() {
    let (mut alice, bob) = meshed_pair("echo-live", "echo-live-bob").await;

    alice.message("echo-live-bob", "arrives").await;

    assert!(
        alice
            .wait_for(MSG_TIMEOUT, |events| has_self_echo(events, "arrives"))
            .await,
        "a delivered msg must echo"
    );

    alice.leave().await;
    bob.leave().await;
}

/// The rule of the manual: a msg that is sent after the ok answer to the one before arrives after it. A body of many
/// frames goes before a short one in each pair, so an answer that came before the last frame would let the short one
/// pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn msgs_that_wait_for_the_answer_to_the_one_before_keep_their_order() {
    const PAIRS: usize = 20;
    let (alice, mut bob) = meshed_pair("msg-order", "msg-order-bob").await;
    let many_frames = "x".repeat(20_000);
    let mut sent: Vec<String> = Vec::new();
    for pair in 0..PAIRS {
        for (name, rest) in [("long", many_frames.as_str()), ("short", "")] {
            let head = format!("{pair}-{name}");
            alice
                .message("msg-order-bob", &format!("{head} {rest}."))
                .await;
            sent.push(head);
        }
    }

    assert!(
        bob.wait_inbound(sent.len(), MSG_TIMEOUT).await,
        "each msg arrives"
    );

    let read: Vec<String> = bob
        .msg_events()
        .filter_map(|event| {
            let body = event["body"].as_str()?;
            body.split(' ').next().map(str::to_owned)
        })
        .collect();
    assert_eq!(read, sent, "the order at the reader");
    alice.leave().await;
    bob.leave().await;
}

#[test]
fn msg_whose_dial_fails_leaves_no_self_echo() {
    let _serial = common::serial_guard();
    let (alice, mesh) = Node::create_flags("echo-dead", &SHORT_EVICT);
    let bob = Node::join_flags(&mesh, "echo-dead-bob", &SHORT_EVICT);
    assert!(
        alice.wait_ready(&mesh),
        "without a ready first peer the test cannot tell a failed dial from a slow start"
    );
    assert!(
        bob.wait_ready(&mesh),
        "without a ready second peer the test cannot tell a failed dial from a slow start"
    );
    common::await_peer_card_cli(&mesh, &alice.nickname, &bob.nickname);

    bob.kill();
    // Whether the first sends find a closed connection depends on timing. Send
    // until one fails: the failure is the case under test, and a send that
    // still goes out over the old connection may rightly echo.
    for attempt in 0..45 {
        let body = format!("into the void {attempt}");
        let sent = common::cli_msg_raw(&mesh, &alice.nickname, &bob.nickname, &body);
        if sent.status.success() {
            std::thread::sleep(Duration::from_secs(2));
            continue;
        }
        let reason = String::from_utf8_lossy(&sent.stderr).to_string();
        assert!(
            reason.contains("not delivered") && !reason.contains("not confirmed"),
            "a send to a killed peer is certainly not delivered, and the CLI says so: {reason}"
        );
        let polled = common::cli_poll(&mesh, &alice.nickname, None);
        assert!(
            !polled.contains(&body),
            "a msg that was not delivered must not echo as sent: {polled}"
        );
        return;
    }
    panic!("no send to the killed peer failed in 90 seconds");
}

/// The deadline of a send is the backstop of the node, not the task timeout. A short `--task-timeout-secs` is how
/// long a task waits for its peer to work, and it must not answer for the engine: a peer that never says that it
/// holds the frame is certainly not delivered, and the engine says so after its own wait. A backstop under that wait
/// would end the send as not confirmed first, and the CLI would say that the frame may have arrived.
#[test]
fn a_send_to_a_paused_peer_says_not_delivered_when_the_task_timeout_is_short() {
    let _serial = common::serial_guard();
    let flags = [("--alive-timeout-secs", "60"), ("--task-timeout-secs", "3")];
    let (alice, mesh) = Node::create_flags("echo-short-task", &flags);
    let bob = Node::join_flags(&mesh, "echo-short-task-bob", &flags);
    assert!(
        alice.wait_ready(&mesh),
        "without a ready first peer the test cannot tell a failed send from a slow start"
    );
    assert!(
        bob.wait_ready(&mesh),
        "without a ready second peer the test cannot tell a failed send from a slow start"
    );
    common::await_peer_card_cli(&mesh, &alice.nickname, &bob.nickname);

    bob.stop();
    let mut reason = None;
    for attempt in 0..30 {
        let body = format!("to the paused peer {attempt}");
        let sent = common::cli_msg_raw(&mesh, &alice.nickname, &bob.nickname, &body);
        if !sent.status.success() {
            reason = Some(String::from_utf8_lossy(&sent.stderr).to_string());
            break;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    bob.cont();

    let reason = reason.expect("a stopped process holds no frame, so 1 of the 30 sends must fail");
    assert!(
        reason.contains("not delivered") && !reason.contains("not confirmed"),
        "the engine says not delivered for a peer that never holds the frame, and a task timeout of 3 s must not turn it into not confirmed: {reason}"
    );
}

/// A send that reported an error must not reach the peer later through
/// anti-entropy: the user was told it failed, and may send it again.
#[test]
fn a_msg_whose_send_failed_never_arrives_later() {
    let _serial = common::serial_guard();
    let flags = [
        ("--alive-timeout-secs", "60"),
        ("--backfill-interval-secs", "2"),
    ];
    let (alice, mesh) = Node::create_flags("echo-late", &flags);
    let bob = Node::join_flags(&mesh, "echo-late-bob", &flags);
    assert!(
        alice.wait_ready(&mesh),
        "without a ready first peer the test cannot tell a failed send from a slow start"
    );
    assert!(
        bob.wait_ready(&mesh),
        "without a ready second peer the test cannot tell a failed send from a slow start"
    );
    common::await_peer_card_cli(&mesh, &alice.nickname, &bob.nickname);

    bob.stop();
    let mut failed = None;
    for attempt in 0..30 {
        let body = format!("reported as failed {attempt}");
        let sent = common::cli_msg_raw(&mesh, &alice.nickname, &bob.nickname, &body);
        if !sent.status.success() {
            let reason = String::from_utf8_lossy(&sent.stderr).to_string();
            assert!(
                reason.contains("not delivered") && !reason.contains("not confirmed"),
                "a paused peer never says that it holds the frame, so the send is certainly not delivered: {reason}"
            );
            failed = Some(body);
            break;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    bob.cont();
    let failed = failed.expect("no send to the stopped peer failed in 60 seconds");

    let marker = "sent after the resume";
    let relink_deadline = std::time::Instant::now() + Duration::from_mins(1);
    while !common::cli_msg_raw(&mesh, &alice.nickname, &bob.nickname, marker)
        .status
        .success()
    {
        assert!(
            std::time::Instant::now() < relink_deadline,
            "alice never reached bob again"
        );
        std::thread::sleep(Duration::from_secs(2));
    }
    // Several anti-entropy rounds after the link is back: a retained frame
    // would be re-sent to bob within them.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut served = String::new();
    while std::time::Instant::now() < deadline {
        served.push_str(&common::cli_poll(&mesh, &bob.nickname, None));
        assert!(
            !served.contains(&failed),
            "a msg reported as failed arrived later: {served}"
        );
        std::thread::sleep(Duration::from_secs(1));
    }
    assert!(
        served.contains(marker),
        "the marker never arrived: {served}"
    );
}

/// A cancel is the decision of the canceller: its record ends at the call, whether or not the leg
/// reaches the worker, and the owed end sends the leg again later. So its own `canceled` echo is
/// served at once, even with the worker paused, or the task list of the canceller never ends the row.
#[test]
fn a_cancel_to_a_paused_worker_still_echoes_its_end() {
    let _serial = common::serial_guard();
    let flags = [("--alive-timeout-secs", "60"), ("--task-timeout-secs", "3")];
    let (alice, mesh) = Node::create_flags("echo-cancel", &flags);
    let bob = Node::join_flags(&mesh, "echo-cancel-bob", &flags);
    assert!(
        alice.wait_ready(&mesh),
        "without a ready first peer the test cannot tell a lost echo from a slow start"
    );
    assert!(
        bob.wait_ready(&mesh),
        "without a ready second peer the test cannot tell a lost echo from a slow start"
    );
    let task_id = common::cli_task_create(&mesh, &alice.nickname, &bob.nickname, "never mind");

    bob.stop();
    let params = serde_json::json!({ "id": task_id }).to_string();
    let canceled = common::test_cmd()
        .args([
            "a2a",
            "call",
            "--gossip",
            &mesh,
            "--nickname",
            &alice.nickname,
        ])
        .args([
            "--to",
            &bob.nickname,
            "--method",
            "CancelTask",
            "--params",
            &params,
        ])
        .output()
        .expect("a2a call command failed to spawn");
    let polled = common::cli_poll(&mesh, &alice.nickname, None);
    bob.cont();

    let reply = String::from_utf8_lossy(&canceled.stdout);
    assert!(
        reply.contains("TASK_STATE_CANCELED"),
        "the canceller's own record answers the call, reached or not: {reply}"
    );
    let events: Vec<serde_json::Value> =
        serde_json::from_str(&polled).expect("poll returns a JSON array");
    let own_ends = events
        .iter()
        .filter(|event| {
            event["event"] == "task"
                && event["task_id"] == task_id.as_str()
                && event["state"] == "canceled"
                && event["self"] == true
        })
        .count();
    assert_eq!(
        own_ends, 1,
        "the cancel ends the row once, at the call: {polled}"
    );
}
