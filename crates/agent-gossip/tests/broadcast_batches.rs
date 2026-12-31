//! A broadcast that is split into many frames goes out in batches.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use agent_gossip::{MessageBody, OutputEvent};
use agent_gossip_test_fixtures::{InProcNode, MSG_TIMEOUT, Node, cli_message_checked, ipc_raw};
use futures_util::future::join_all;

/// About 300 shards, so several batches. A much larger body can fail to arrive whole over an
/// in-process pair, with or without batches, so a test that waits for it stays at this size.
const LARGE: usize = 1024 * 1024;

/// Over 1024 shards: more than the buffer of an empty room holds.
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
    let body = large('a');
    let turn = AtomicUsize::new(0);
    let (broadcast_turn, msg_turn) = tokio::join!(
        async {
            creator.broadcast(&body).await;
            turn.fetch_add(1, Ordering::SeqCst)
        },
        async {
            creator.message("joiner", "between").await;
            turn.fetch_add(1, Ordering::SeqCst)
        },
    );
    assert!(
        msg_turn < broadcast_turn,
        "the message waited for the whole broadcast"
    );
    assert!(
        joiner.wait_body(&body, MSG_TIMEOUT).await,
        "the answered broadcast is whole at the peer"
    );
    creator.leave().await;
    joiner.leave().await;
}

/// The order in which the node sends, which its own echoes show. A receiver can still complete the
/// large body after the small one: gossip keeps no order between frames.
#[tokio::test(flavor = "multi_thread")]
async fn a_small_broadcast_stays_behind_a_large_one() {
    let (mut creator, joiner) = pair("batch-order").await;
    let body = large('b');
    let (first, second) = tokio::join!(creator.broadcast(&body), creator.broadcast("after"));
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

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_room_takes_a_large_broadcast_whole_or_not_at_all() {
    let creator = InProcNode::create("batch-alone").await;
    let refused = creator
        .session
        .broadcast(MessageBody::try_new(&"c".repeat(OVER_THE_BUFFER)).expect("a legal body"))
        .await;
    assert!(
        refused.is_err_and(|error| error.to_string().contains("buffer full")),
        "more shards than the buffer holds"
    );
    creator.broadcast("next").await;
    let mut joiner = InProcNode::join(&creator.mesh, "joiner").await;
    assert!(
        joiner.wait_body("next", MSG_TIMEOUT).await,
        "the buffered broadcast reaches the first peer"
    );
    assert_eq!(
        joiner.inbound().count(),
        1,
        "no part of the refused broadcast arrived"
    );
    creator.leave().await;
    joiner.leave().await;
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
    let line = serde_json::json!({
        "command": "broadcast",
        "mesh": mesh,
        "body": "z".repeat(63 * 1024 * 1024),
    })
    .to_string();
    let sender = {
        let (mesh, nickname) = (mesh.clone(), nickname.clone());
        std::thread::spawn(move || ipc_raw(&mesh, &nickname, &line))
    };
    // Time for the daemon to read the command. A body of this size takes seconds to send.
    std::thread::sleep(Duration::from_millis(500));
    // Answered between 2 batches: the broadcast is admitted and still going out.
    let probe = serde_json::json!({"command": "meta_get", "mesh": mesh}).to_string();
    drop(ipc_raw(&mesh, &nickname, &probe));
    assert!(
        !sender.is_finished(),
        "the body is too small to leave during"
    );
    daemon.sigint();
    let reply = sender.join().expect("the daemon answers before it ends");
    assert!(
        reply.contains("left the gossip"),
        "{}",
        &reply[..reply.len().min(300)]
    );
    daemon.wait_exit();
    assert!(
        joiner
            .messages()
            .all(|message| !message.body.starts_with('z')),
        "the peer got no whole message"
    );
}
