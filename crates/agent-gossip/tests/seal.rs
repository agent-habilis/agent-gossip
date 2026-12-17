//! End-to-end sealing (in-process, via the `InProcNode` harness): a directed
//! A2A frame is encrypted to its recipient, so a third peer (a relay) forwards
//! it but never surfaces its content, while the addressee decrypts it through
//! the real event loop. Broadcast stays public — every member reads it. The
//! sealed-box crypto itself (round-trip, wrong key, tamper) is unit-tested in
//! `src/protocol/seal.rs`.

use std::time::Duration;

use agent_gossip::MAX_MESSAGE_SIZE;
use agent_gossip_test_fixtures as common;
use common::{InProcNode, MSG_TIMEOUT};

/// A passworded gossip seals the state frames. The seal key of a peer comes in its signed
/// `PeerInfo`, which a password does not change, so a directed msg must work with a password too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_msg_works_on_a_passworded_gossip() {
    const SECRET: &str = "just between us, behind a password";

    let alice = InProcNode::create_with_password("msgpw", "hunter2").await;
    let mut bob = InProcNode::try_join_with_password(&alice.mesh, "msgpw-bob", "hunter2")
        .await
        .expect("the right password joins");

    // A msg is sealed to its recipient, so its seal key must have arrived.
    alice.await_peer_card("msgpw-bob").await;
    bob.await_peer_card(&alice.nickname).await;

    alice.message("msgpw-bob", SECRET).await;
    assert!(
        bob.wait_body(SECRET, MSG_TIMEOUT).await,
        "the addressee must surface the msg on a passworded gossip"
    );

    alice.leave().await;
    bob.leave().await;
}

// A msg that fits 1 frame and a msg in shards return on different paths.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sender_gets_its_own_msg_back_as_plain_text() {
    const SHORT: &str = "just between us, in one frame";

    let alice = InProcNode::create("msgback").await;
    let bob = InProcNode::join(&alice.mesh, "msgback-bob").await;
    alice.await_peer_card("msgback-bob").await;

    let long = "in shards ".repeat(MAX_MESSAGE_SIZE);
    for text in [SHORT, long.as_str()] {
        let sent = alice
            .try_msg("msgback-bob", text)
            .await
            .expect("the seal key of the recipient has arrived");
        assert!(
            sent.body.as_str().contains(text),
            "the sender cannot open what it sealed to the recipient, {} bytes",
            text.len()
        );
    }

    alice.leave().await;
    bob.leave().await;
}

/// The privacy contract for chat: a `msg` A→B is surfaced by exactly its two
/// parties. B renders it, A sees its own echo, and C — a live relay that
/// carries the frame — never surfaces it at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_msg_is_surfaced_only_by_its_two_parties() {
    const SECRET: &str = "just between us";

    let mut alice = InProcNode::create("msgpriv").await;
    let mut bob = InProcNode::join(&alice.mesh, "msgpriv-bob").await;
    let mut carol = InProcNode::join(&alice.mesh, "msgpriv-carol").await;

    // Warm the mesh; a broadcast reaching everyone proves C is a live relay,
    // so its silence later is about the msg and not about a dead link.
    common::warm_up(&alice, &mut [&mut bob, &mut carol]).await;

    // A msg is sealed to its recipient, so its seal key must have arrived.
    alice.await_peer_card("msgpriv-bob").await;

    alice.message("msgpriv-bob", SECRET).await;

    // B is the addressee: it decrypts and renders the msg as a chat line.
    assert!(
        bob.wait_body(SECRET, MSG_TIMEOUT).await,
        "the addressee must surface the msg"
    );
    let received = bob
        .msg_events()
        .into_iter()
        .find(|event| event["body"] == SECRET)
        .expect("bob surfaced the msg as a chat event");
    assert_eq!(received["type"], "msg", "the received frame is a msg");
    assert_eq!(received["to"], "msgpriv-bob", "the msg names its recipient");
    assert_eq!(
        received["self"], false,
        "the received frame comes from a peer, not from us"
    );
    assert_eq!(
        received["is_visible"], true,
        "a msg is printed, not context"
    );
    assert_eq!(
        received["display"],
        format!("💬️ `<{}>` → `<msgpriv-bob>`: {SECRET}", alice.nickname),
        "the arrow form is what marks a line private on screen"
    );

    // A sees its own echo — the send confirmation.
    let echoed = alice
        .msg_events()
        .into_iter()
        .find(|event| event["body"] == SECRET)
        .expect("the sender surfaced its own msg echo");
    assert_eq!(echoed["self"], true, "the echo is marked as ours");
    assert_eq!(
        echoed["to"], "msgpriv-bob",
        "the echo is addressed to the private recipient"
    );

    // C relays the frame but is not a party to it. Assert on the *content*
    // rather than on an empty window: presence beats and a late copy of the
    // warmup broadcast legitimately land here, and asserting emptiness would
    // fail the leg for the wrong reason.
    let carol_saw_secret = carol
        .message_events()
        .into_iter()
        .any(|event| event["body"] == SECRET);
    assert!(
        !carol_saw_secret,
        "a relay must never surface a msg it is not party to"
    );

    // Belt and braces: the same holds after giving the frame time to arrive.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let carol_saw_secret_later = carol
        .message_events()
        .into_iter()
        .any(|event| event["body"] == SECRET);
    assert!(
        !carol_saw_secret_later,
        "the msg must not surface on a relay even after it has settled"
    );

    alice.leave().await;
    bob.leave().await;
    carol.leave().await;
}
