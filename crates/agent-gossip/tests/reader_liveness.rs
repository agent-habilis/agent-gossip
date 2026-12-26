//! Integration tests for read receipts and the reader bell of a peer.

use std::process::Stdio;
use std::time::{Duration, Instant};

use agent_gossip_test_fixtures as common;
use common::{
    MSG_TIMEOUT, Node, POLL, assert_bell_parked, await_peer_card_cli, cli_msg_checked, cli_peers,
    cli_poll, park_bell,
};

/// Each side waits for the card of the other: a directed msg is sealed to that
/// card, so without it the first send can fail.
fn pair(name: &str) -> (Node, Node, String) {
    let (alice, mesh) = Node::create_named(name);
    let bob = Node::join(&mesh, &format!("{name}-bob"));
    assert!(alice.wait_ready(&mesh), "alice socket never appeared");
    assert!(bob.wait_ready(&mesh), "bob socket never appeared");
    await_peer_card_cli(&mesh, &alice.nickname, &bob.nickname);
    await_peer_card_cli(&mesh, &bob.nickname, &alice.nickname);
    (alice, bob, mesh)
}

fn msg_id(mesh: &str, from: &str, to: &str, body: &str) -> String {
    cli_msg_checked(mesh, from, to, body)
}

/// With `after`, the poll re-reads the ring and leaves the read cursor where
/// it is, so a test can count receipts more than once.
fn receipts(mesh: &str, nickname: &str, after: Option<&str>) -> Vec<(String, String)> {
    let events: Vec<serde_json::Value> =
        serde_json::from_str(&cli_poll(mesh, nickname, after)).expect("poll prints a JSON array");
    let text_of =
        |event: &serde_json::Value, key: &str| event[key].as_str().unwrap_or_default().to_owned();
    let receipt_events = events.iter().filter(|event| event["event"] == "receipt");
    receipt_events
        .map(|event| (text_of(event, "ref"), text_of(event, "state")))
        .collect()
}

fn wait_for_read_receipt(mesh: &str, nickname: &str, id: &str) -> bool {
    let deadline = Instant::now() + MSG_TIMEOUT;
    while Instant::now() < deadline {
        if receipts(mesh, nickname, Some("start"))
            .iter()
            .any(|(seen, state)| seen == id && state == "read")
        {
            return true;
        }
        std::thread::sleep(POLL);
    }
    false
}

/// Foreground-poll `nickname` with `after` until a served batch holds `body`.
/// The send returns on its own verdict, not on the peer's ingest, so a single
/// poll can run before the frame arrives.
fn poll_until_served(mesh: &str, nickname: &str, after: Option<&str>, body: &str) {
    let deadline = Instant::now() + MSG_TIMEOUT;
    while !cli_poll(mesh, nickname, after).contains(body) {
        assert!(
            Instant::now() < deadline,
            "{nickname} was never served {body}"
        );
        std::thread::sleep(POLL);
    }
}

fn reads_of(mesh: &str, nickname: &str, id: &str) -> usize {
    receipts(mesh, nickname, Some("start"))
        .iter()
        .filter(|(seen, state)| seen == id && state == "read")
        .count()
}

/// `None` when the row has no `reader` key: the peer did not answer in time.
fn reader_of(mesh: &str, asker: &str, target: &str) -> Option<serde_json::Value> {
    let out: serde_json::Value =
        serde_json::from_str(&cli_peers(mesh, asker)).expect("peers prints JSON");
    let rows = out["peers"].as_array()?;
    let row = rows.iter().find(|row| row["nickname"] == target)?;
    row.get("reader").cloned()
}

#[test]
fn polling_a_directed_msg_sends_the_author_a_read_receipt() {
    let (alice, bob, mesh) = pair("rl-read");
    let id = msg_id(&mesh, &alice.nickname, &bob.nickname, "ping");

    poll_until_served(&mesh, &bob.nickname, None, "ping");

    assert!(
        wait_for_read_receipt(&mesh, &alice.nickname, &id),
        "the bob poll served the message, which must tell the author it was read: {id}"
    );
}

#[test]
fn a_long_poll_alone_sends_no_read_receipt() {
    let (alice, bob, mesh) = pair("rl-bell");
    // Serve the join backlog first so the bell parks. No directed msg exists yet.
    let _ = cli_poll(&mesh, &bob.nickname, None);
    let mut bell = park_bell(&mesh, &bob.nickname);
    let id = msg_id(&mesh, &alice.nickname, &bob.nickname, "ping");
    // The directed msg rings the bell. A bell is not a reader.
    let rang: Vec<serde_json::Value> =
        serde_json::from_str(&common::wait_bell_output(&mut bell)).expect("bell prints JSON");
    let ping_event = rang.iter().find(|event| event["id"] == id.as_str());
    assert!(
        ping_event.is_some(),
        "the directed msg rings the bell, so the bell served it"
    );

    // Barrier: a msg bob sends after the bell rang. It reaches alice after any read receipt the bell
    // could have caused, since bob would have sent that receipt first.
    let _barrier = msg_id(&mesh, &bob.nickname, &alice.nickname, "barrier");
    poll_until_served(&mesh, &alice.nickname, None, "barrier");

    assert_eq!(
        reads_of(&mesh, &alice.nickname, &id),
        0,
        "a bell must not send a read receipt"
    );
}

#[test]
fn a_re_read_with_after_sends_no_second_read_receipt() {
    let (alice, bob, mesh) = pair("rl-reread");
    let id = msg_id(&mesh, &alice.nickname, &bob.nickname, "ping");
    poll_until_served(&mesh, &bob.nickname, None, "ping");
    assert!(
        wait_for_read_receipt(&mesh, &alice.nickname, &id),
        "the first message gets its read receipt"
    );

    let _ = cli_poll(&mesh, &bob.nickname, Some("start"));
    // Barrier: a later msg, read after the re-read. Its read receipt is sent
    // after any second receipt the re-read could have caused.
    let barrier = msg_id(&mesh, &alice.nickname, &bob.nickname, "barrier");
    poll_until_served(&mesh, &bob.nickname, None, "barrier");
    assert!(
        wait_for_read_receipt(&mesh, &alice.nickname, &barrier),
        "the barrier message gets its read receipt"
    );

    assert_eq!(
        reads_of(&mesh, &alice.nickname, &id),
        1,
        "a re-read must not receipt twice"
    );
}

/// The last reader row seen within 20 seconds, or the first with the bell armed.
fn last_reader_until_bell(mesh: &str, asker: &str, target: &str) -> Option<serde_json::Value> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut last = None;
    while Instant::now() < deadline {
        last = reader_of(mesh, asker, target);
        if last.as_ref().is_some_and(|reader| reader["bell"] == true) {
            break;
        }
        std::thread::sleep(POLL);
    }
    last
}

fn wait_for_reader(mesh: &str, asker: &str, target: &str) -> Option<serde_json::Value> {
    let deadline = Instant::now() + MSG_TIMEOUT;
    while Instant::now() < deadline {
        // The first call after a join can miss the key while a cold dial runs.
        if let Some(reader) = reader_of(mesh, asker, target).filter(|reader| reader["bell"] == true)
        {
            return Some(reader);
        }
        std::thread::sleep(POLL);
    }
    None
}

#[test]
fn peers_shows_the_bell_and_the_last_poll_of_a_reader() {
    let (alice, bob, mesh) = pair("rl-peers");
    let _ = cli_poll(&mesh, &bob.nickname, None);
    let mut bell = park_bell(&mesh, &bob.nickname);

    let seen = wait_for_reader(&mesh, &alice.nickname, &bob.nickname);
    bell.kill().expect("stop the bell");
    bell.wait().expect("reap the bell");

    let seen = seen.expect("alice never saw bob's bell armed");
    let ago = seen["last_poll_secs_ago"].as_u64().expect("secs ago");
    assert!(ago < 60, "last poll should be recent, got {ago}s");
}

#[test]
fn the_reader_query_leaves_the_bell_parked_and_the_poll_unchanged() {
    let (alice, bob, mesh) = pair("rl-quiet");
    let _ = cli_poll(&mesh, &bob.nickname, None);
    let mut bell = park_bell(&mesh, &bob.nickname);
    let before = poll_len(&mesh, &bob.nickname);

    let seen = wait_for_reader(&mesh, &alice.nickname, &bob.nickname);

    assert!(seen.is_some(), "alice never saw bob's bell armed");
    assert_bell_parked(&mut bell, "a reader query must not ring the bell");
    assert_eq!(
        poll_len(&mesh, &bob.nickname),
        before,
        "a reader query must add no event to bob's poll"
    );
    bell.kill().expect("stop the bell");
    bell.wait().expect("reap the bell");
}

#[test]
fn a_peer_that_does_not_answer_gets_no_reader_and_peers_stays_fast() {
    let (alice, bob, mesh) = pair("rl-mute");
    bob.stop();

    let started = Instant::now();
    let reader = reader_of(&mesh, &alice.nickname, &bob.nickname);
    let took = started.elapsed();
    bob.cont();

    assert_eq!(reader, None, "a frozen peer must get no reader key");
    assert!(
        took < Duration::from_secs(2),
        "peers must not wait on a mute peer, took {took:?}"
    );
}

/// Counts from seq 0, so the count does not depend on what was served before.
fn poll_len(mesh: &str, nickname: &str) -> usize {
    let events: Vec<serde_json::Value> =
        serde_json::from_str(&cli_poll(mesh, nickname, Some("start")))
            .expect("poll prints a JSON array");
    events.len()
}

/// An in-process agent that parks a long fetch with no cursor holds no OS lock. It reads that peer all the same, so `bell` is true.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_parked_in_process_fetch_counts_as_a_bell() {
    let bob = common::InProcNode::create("rl-mcp").await;
    let mesh = bob.mesh.clone();
    let bob_nick = bob.nickname.clone();
    let alice = {
        let mesh = mesh.clone();
        let bob_nick = bob_nick.clone();
        tokio::task::spawn_blocking(move || {
            let alice = Node::join(&mesh, "rl-mcp-alice");
            assert!(alice.wait_ready(&mesh), "alice socket never appeared");
            await_peer_card_cli(&mesh, &alice.nickname, &bob_nick);
            alice
        })
        .await
        .expect("alice joins")
    };
    // Serve the backlog, so the long fetch below parks.
    bob.session
        .fetch(None, false)
        .await
        .expect("a loopback session has a live mesh, so a parked read ends only by delivery");

    let alice_nick = alice.nickname.clone();
    // Shorter than the park cap, so the fetch is still parked when it ends.
    let query =
        tokio::task::spawn_blocking(move || last_reader_until_bell(&mesh, &alice_nick, &bob_nick));
    let seen = tokio::select! {
        _ = bob.session.fetch(None, true) => panic!("the long fetch returned before the query"),
        seen = query => seen.expect("the query ran"),
    };
    assert_eq!(
        seen.as_ref().map(|reader| reader["bell"].clone()),
        Some(serde_json::Value::Bool(true)),
        "a parked in-process fetch must read as bell:true, got {seen:?}"
    );
}

/// A plugin that is older than the program calls `poll --watch`. Its session reads no other answer, so the
/// call asks the daemon for nothing: the notice is all, and each event stays unread.
#[test]
fn a_watch_call_gets_a_restart_notice_and_reads_nothing() {
    let (alice, bob, mesh) = pair("rl-watch");
    msg_id(&mesh, &alice.nickname, &bob.nickname, "for-bob");
    poll_until_served(&mesh, &bob.nickname, Some("start"), "for-bob");

    let started = Instant::now();
    let calls = [bob.nickname.as_str(), "nobody-runs-this"].map(|nickname| {
        let mut call = common::test_cmd();
        call.args(["poll", "--gossip", &mesh, "--nickname", nickname, "--watch"]);
        call.stdout(Stdio::piped())
            .spawn()
            .expect("the test binary spawns")
    });
    let answers = calls.map(|call| call.wait_with_output().expect("the call ends"));
    let waited = started.elapsed();

    assert!(
        cli_poll(&mesh, &bob.nickname, None).contains("for-bob"),
        "the watch call took the news of the daemon"
    );
    assert!(
        waited >= Duration::from_secs(60),
        "an old plugin calls again at once, so the call waits: {waited:?}"
    );
    for answer in answers {
        assert!(
            answer.status.success(),
            "an old plugin takes the notice from a clean exit only: {answer:?}"
        );
        let line: serde_json::Value =
            serde_json::from_slice(&answer.stdout).expect("the plugin parses the whole answer");
        let events = line["events"]
            .as_array()
            .expect("the plugin walks the lines of a watch");
        assert_eq!(events.len(), 1, "the notice alone: {line}");
        assert_eq!(events[0]["event"], "events_lost", "{line}");
        let shown = events[0]["display"].as_str().unwrap_or_default();
        assert!(shown.contains("restart this session"), "{line}");
    }
}
