//! A broadcast that is split into many frames goes out in batches.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use agent_gossip::{MAX_MESSAGE_SIZE, OutputEvent};
use agent_gossip_test_fixtures::{
    InProcNode, MSG_TIMEOUT, Node, cli_message_checked, ipc_raw, trace_log, wait_until,
};
use futures_util::future::join_all;
use habilis_network::protocol::MessageBody;

/// About 300 shards, so several batches.
const LARGE: usize = 1024 * 1024;

/// About 20 batches, so a request that is sent right after the broadcast cannot miss all of them.
const MANY_BATCHES: usize = 4 * LARGE;

/// Over 1024 shards: more than the pending buffer of the engine holds.
const OVER_THE_BUFFER: usize = 5 * 1024 * 1024;

fn large(mark: char) -> String {
    mark.to_string().repeat(LARGE)
}

/// A creator and a joiner that can send each other a private message.
async fn pair(name: &str) -> (InProcNode, InProcNode) {
    let creator = InProcNode::create(name).await;
    let joiner = InProcNode::join(&creator.mesh, "joiner").await;
    let meshed = tokio::time::timeout(MSG_TIMEOUT, async {
        while creator.try_msg("joiner", "warm").await.is_err() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(meshed.is_ok(), "no private message in {MSG_TIMEOUT:?}");
    (creator, joiner)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_answers_while_a_large_broadcast_goes_out() {
    let (creator, mut joiner) = pair("batch-answers").await;
    let body = "a".repeat(MANY_BATCHES);
    let turn = AtomicUsize::new(0);
    let (broadcast_turn, msg_turn) = tokio::join!(
        async {
            creator.broadcast(&body).await;
            turn.fetch_add(1, Ordering::SeqCst)
        },
        // `join!` polls in order, so the loop gets this request after the broadcast.
        async {
            creator.message("joiner", "between").await;
            turn.fetch_add(1, Ordering::SeqCst)
        },
    );
    assert!(
        msg_turn < broadcast_turn,
        "the message waited for the whole broadcast"
    );
    // A frame that a full queue dropped comes back by a repair request, so the bound is wide.
    assert!(
        joiner.wait_body(&body, MSG_TIMEOUT * 4).await,
        "the large body did not arrive whole"
    );
    creator.leave().await;
    joiner.leave().await;
}

/// The order in which the node sends, which its own echoes show. A short broadcast may pass a split
/// one that waits for room, so only 2 split ones have a fixed order.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_large_broadcast_stays_behind_the_first() {
    let (mut creator, joiner) = pair("batch-order").await;
    let (one, other) = (large('b'), large('c'));
    let (first, second) = tokio::join!(creator.broadcast(&one), creator.broadcast(&other));
    let echoed: Vec<_> = creator
        .events()
        .iter()
        .filter_map(|event| {
            if let OutputEvent::Message {
                message,
                is_self: true,
                ..
            } = event
            {
                Some(message.id.clone())
            } else {
                None
            }
        })
        .filter(|id| *id == first || *id == second)
        .collect();
    assert_eq!(echoed, [first, second], "the order of the two sends");
    creator.leave().await;
    joiner.leave().await;
}

/// A creator alone broadcasts, and a peer joins in a later second, past the join horizon of a frame
/// that was signed at once.
async fn a_later_joiner_shows(name: &str, body: &str) {
    let mut creator = InProcNode::create(name).await;
    let id = creator.broadcast(body).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let mut joiner = InProcNode::join(&creator.mesh, "joiner").await;
    assert!(
        joiner.wait_body(body, MSG_TIMEOUT).await,
        "the broadcast of the empty room never reached its first peer"
    );
    let echoes = creator
        .events()
        .iter()
        .filter(|event| {
            matches!(event, OutputEvent::Message { message, is_self: true, .. } if message.id == id)
        })
        .count();
    assert_eq!(echoes, 1, "the send that waited does not echo again");
    creator.leave().await;
    joiner.leave().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_frame_of_an_empty_room_reaches_the_first_peer() {
    a_later_joiner_shows("alone-frame", "anyone?").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_split_body_of_an_empty_room_reaches_the_first_peer() {
    a_later_joiner_shows("alone-shards", &"s".repeat(10 * 1024)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_body_of_an_empty_room_reaches_the_first_peer() {
    a_later_joiner_shows("alone-large", &large('l')).await;
}

/// More than the pending buffer of the engine holds: the broadcasts wait in the queue of the app.
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_room_keeps_a_large_broadcast_and_what_follows_it() {
    let creator = InProcNode::create("batch-alone").await;
    let body = "c".repeat(OVER_THE_BUFFER);
    creator.broadcast(&body).await;
    creator.broadcast("next").await;
    let mut joiner = InProcNode::join(&creator.mesh, "joiner").await;
    assert!(
        joiner.wait_body("next", MSG_TIMEOUT).await,
        "the waiting broadcast reaches the first peer"
    );
    assert!(
        joiner.wait_body(&body, MSG_TIMEOUT * 4).await,
        "the large one before it arrives whole"
    );
    assert_eq!(joiner.inbound().count(), 2, "each arrives once");
    creator.leave().await;
    joiner.leave().await;
}

/// A room that everyone left is an empty room again, so what is sent then waits for the next peer.
#[tokio::test(flavor = "multi_thread")]
async fn a_room_that_is_empty_again_keeps_each_broadcast_for_the_next_peer() {
    let (creator, joiner) = pair("batch-again").await;
    joiner.leave().await;
    // The link goes down after the goodbye, so the first broadcasts may still say that they went.
    let waits = tokio::time::timeout(MSG_TIMEOUT, async {
        while !said_that_it_waits(&creator).await {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(
        waits.is_ok(),
        "no broadcast waited for a peer in {MSG_TIMEOUT:?}"
    );
    let body = large('g');
    creator.broadcast(&body).await;
    // Past the join horizon of a frame that was signed at once.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let mut later = InProcNode::join(&creator.mesh, "later").await;
    assert!(
        later.wait_body(&body, MSG_TIMEOUT * 4).await,
        "the broadcast of the room that was empty again never reached its next peer"
    );
    creator.leave().await;
    later.leave().await;
}

async fn said_that_it_waits(node: &InProcNode) -> bool {
    let probe = MessageBody::try_new("probe").expect("a short text is a legal body");
    let accepted = node.session.broadcast(probe).await;
    accepted.is_ok_and(|accepted| accepted.waits_for_peer)
}

/// The field tells a script that the message is not on the wire yet.
#[test]
fn a_daemon_alone_says_that_its_broadcast_waits_for_a_peer() {
    let (daemon, mesh) = Node::create_args("batch-waits", &[], &[]);
    assert!(daemon.wait_ready(&mesh), "the daemon listens");
    let line = serde_json::json!({"command": "broadcast", "mesh": mesh, "body": "anyone?"});
    let reply = ipc_raw(&mesh, &daemon.nickname, &line.to_string());
    let reply: serde_json::Value =
        serde_json::from_str(&reply).expect("the daemon answers each command in JSON");
    assert_eq!(reply["ok"], true, "it is accepted: {reply}");
    assert_eq!(reply["waits_for_peer"], true, "no peer is there: {reply}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_broadcast_completes_while_requests_fill_the_session_channel() {
    let (creator, joiner) = pair("batch-full").await;
    let body = large('e');
    // Several times the 64 requests that the channel holds.
    let requests = join_all((0..500).map(|_| creator.session.peers()));
    let both = async { tokio::join!(creator.broadcast(&body), requests) };
    let (_id, peers) = tokio::time::timeout(MSG_TIMEOUT, both)
        .await
        .expect("the broadcast got each of its batches");
    assert!(peers.iter().all(Result::is_ok), "each request was served");
    creator.leave().await;
    joiner.leave().await;
}

/// The leave of a daemon answers the caller of a broadcast that is still going out.
#[test]
fn a_leave_during_a_large_broadcast_is_an_error_for_its_caller() {
    let (mut daemon, mesh) = Node::create_args("batch-leave", &[], &[]);
    assert!(daemon.wait_ready(&mesh), "the daemon listens");
    let joiner = Node::join(&mesh, "witness");
    assert!(joiner.wait_ready(&mesh), "the peer listens");
    drop(cli_message_checked(&mesh, &daemon.nickname, "warm"));
    let nickname = daemon.nickname.clone();
    let frames_out = {
        let (mesh, nickname) = (mesh.clone(), nickname.clone());
        move || {
            trace_log(&mesh, &nickname)
                .matches("msg dir=\"out\"")
                .count()
        }
    };
    // The log line of the warm broadcast can come after its reply. Counted late, it would pass for
    // a frame of the large one, which the node may not even have read yet.
    assert!(
        wait_until(&frames_out, 1, MSG_TIMEOUT) >= 1,
        "no log of the warm frame"
    );
    let before = frames_out();
    let body = "z".repeat(63 * 1024 * 1024);
    // No frame is over `MAX_MESSAGE_SIZE`, so the whole body takes more frames than this.
    let fewer_than_all = body.len() / MAX_MESSAGE_SIZE;
    let line = serde_json::json!({"command": "broadcast", "mesh": mesh, "body": body}).to_string();
    let sender = { std::thread::spawn(move || ipc_raw(&mesh, &nickname, &line)) };
    let started = wait_until(&frames_out, before + 1, MSG_TIMEOUT);
    assert!(started > before, "no frame of the broadcast went out");
    // The signal waits while the node is stopped, so the leave is taken mid-send.
    daemon.stop();
    let at_stop = frames_out() - before;
    assert!(
        at_stop < fewer_than_all,
        "the body was out before the stop: {at_stop} frames"
    );
    daemon.sigint();
    daemon.cont();
    let reply = sender.join().expect("the daemon answers before it ends");
    assert!(
        reply.contains("left the gossip"),
        "{}",
        &reply[..reply.len().min(300)]
    );
    daemon.wait_exit();
    let sent = frames_out() - before;
    assert!(
        sent < fewer_than_all,
        "the whole body went out before the leave: {sent} frames"
    );
    assert!(
        joiner
            .messages()
            .all(|message| !message.body.starts_with('z')),
        "the peer got no whole message"
    );
}

/// The job that started for a peer that left stops, and waits for the next one.
#[test]
fn a_peer_that_leaves_mid_send_makes_the_body_start_over() {
    let (daemon, mesh) = Node::create_args("batch-mid", &[], &[]);
    assert!(daemon.wait_ready(&mesh), "the daemon listens");
    let mut first = Node::join(&mesh, "first");
    assert!(first.wait_ready(&mesh), "the peer listens");
    drop(cli_message_checked(&mesh, &daemon.nickname, "warm"));
    let frames_in = || trace_log(&mesh, "first").matches("msg dir=\"in\"").count();
    assert!(
        wait_until(frames_in, 1, MSG_TIMEOUT) >= 1,
        "no log of the warm frame"
    );
    let before = frames_in();
    let body = "z".repeat(63 * 1024 * 1024);
    let sender = broadcast_reply(&mesh, &daemon.nickname, &body);
    // It leaves at its first shard, so the daemon hears of it long before the last one is out.
    let gained = wait_until(frames_in, before + 1, MSG_TIMEOUT);
    assert!(gained > before, "no shard of the broadcast came in");
    first.sigint();
    first.wait_exit();
    // Answered at the loss, while the body still waits.
    let mut reply = sender.join().expect("the daemon answers");
    // The record of the message holds the 63 MiB.
    if let Some(fields) = reply.as_object_mut() {
        fields.remove("message");
    }
    assert_eq!(
        reply["waits_for_peer"], true,
        "nobody has the body yet: {reply}"
    );
    let next = Node::join(&mesh, "next");
    assert!(next.wait_ready(&mesh), "the next peer listens");
    assert_eq!(
        wait_until(copies(&next, &body), 1, MSG_TIMEOUT * 4),
        1,
        "a body that waited for a peer reaches the next one"
    );
}

fn copies<'node>(node: &'node Node, body: &'node str) -> impl Fn() -> usize + 'node {
    move || {
        node.messages()
            .filter(|message| message.body == body)
            .count()
    }
}

/// Send `body` to the room of `daemon` and give the reply, which comes when each peer has it or is
/// named.
fn broadcast_reply(
    mesh: &str,
    nickname: &str,
    body: &str,
) -> std::thread::JoinHandle<serde_json::Value> {
    let line = serde_json::json!({"command": "broadcast", "mesh": mesh, "body": body}).to_string();
    let (mesh, nickname) = (mesh.to_owned(), nickname.to_owned());
    std::thread::spawn(move || {
        serde_json::from_str(&ipc_raw(&mesh, &nickname, &line))
            .expect("the daemon answers each command in JSON")
    })
}

/// A peer that takes nothing for a moment pulls what it missed, and shows the body 1 time.
#[test]
fn a_peer_that_is_away_for_a_moment_gets_a_split_body_once() {
    let (daemon, mesh) = Node::create_args("batch-away", &[], &[]);
    assert!(daemon.wait_ready(&mesh), "the daemon listens");
    let away = Node::join(&mesh, "away");
    assert!(away.wait_ready(&mesh), "the peer listens");
    drop(cli_message_checked(&mesh, &daemon.nickname, "warm"));
    let body = large('w').repeat(8);

    away.stop();
    let reply = broadcast_reply(&mesh, &daemon.nickname, &body);
    std::thread::sleep(Duration::from_secs(3));
    away.cont();
    let reply = reply.join().expect("the daemon answers");

    assert!(
        reply.get("not_reached").is_none(),
        "it came back in time: {}",
        reply["not_reached"]
    );
    assert_eq!(
        wait_until(copies(&away, &body), 1, MSG_TIMEOUT),
        1,
        "the answer says that the peer has the body"
    );
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(
        copies(&away, &body)(),
        1,
        "a late shard shows nothing again"
    );
}

#[test]
fn a_frozen_peer_is_named_and_the_other_has_the_body() {
    let (daemon, mesh) = Node::create_args("batch-frozen", &[], &[]);
    assert!(daemon.wait_ready(&mesh), "the daemon listens");
    let frozen = Node::join(&mesh, "frozen");
    assert!(frozen.wait_ready(&mesh), "the peer listens");
    let live = Node::join(&mesh, "live");
    assert!(live.wait_ready(&mesh), "the other peer listens");
    drop(cli_message_checked(&mesh, &daemon.nickname, "warm"));
    let body = large('f');

    frozen.stop();
    let sent_at = std::time::Instant::now();
    let reply = broadcast_reply(&mesh, &daemon.nickname, &body)
        .join()
        .expect("the daemon answers");
    let took = sent_at.elapsed();
    frozen.cont();

    assert_eq!(
        reply["not_reached"],
        serde_json::json!(["frozen"]),
        "{reply}"
    );
    assert!(
        took >= Duration::from_secs(10),
        "it was not given its time: {took:?}"
    );
    assert_eq!(
        wait_until(copies(&live, &body), 1, MSG_TIMEOUT),
        1,
        "the answer says that the other peer has the body"
    );
}
