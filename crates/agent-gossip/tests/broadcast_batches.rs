//! A broadcast that is split into many frames goes out in batches.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use agent_gossip::{MessageBody, OutputEvent};
use agent_gossip_test_fixtures::{InProcNode, MSG_TIMEOUT};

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
