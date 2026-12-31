use std::time::Duration;

use agent_gossip::browser::{BrowserCommands, BrowserPeer, PageIdentity};
use habilis_network::protocol::{JoinTarget, Nickname, Password};
use n0_future::time::{self, Instant};
use serde_json::{Value, json};

use crate::broadcast;

/// A bound on each wait, so that a lost message fails a test and does not hang it.
const WAIT: Duration = Duration::from_secs(30);

struct Tab {
    peer: BrowserPeer,
    commands: BrowserCommands,
}

impl Tab {
    fn of(peer: BrowserPeer) -> Self {
        let commands = peer.commands();
        Self { peer, commands }
    }

    async fn alone() -> Self {
        Self::of(
            BrowserPeer::create(None, PageIdentity::default())
                .await
                .expect("a relay answers"),
        )
    }

    async fn joining(other: &Tab) -> Self {
        let target: JoinTarget = other
            .peer
            .mesh_id()
            .as_str()
            .parse()
            .expect("a client hands out an id that parses");
        Self::of(
            BrowserPeer::join(target, PageIdentity::default())
                .await
                .expect("a relay answers"),
        )
    }

    /// 2 tabs that each list the other.
    async fn pair() -> (Self, Self) {
        let first = Self::alone().await;
        let second = Self::joining(&first).await;
        first.lists(second.peer.nickname()).await;
        second.lists(first.peer.nickname()).await;
        (first, second)
    }

    async fn lists(&self, nickname: &Nickname) {
        let deadline = Instant::now() + WAIT;
        while !self.commands.roster().await.any(|name| name == *nickname) {
            assert!(Instant::now() < deadline, "the peers never met");
            time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn broadcast(&self, text: &str) -> Result<String, String> {
        let line = broadcast::command_line(self.peer.mesh_id().as_str(), text);
        broadcast::sent_id(&self.commands.run(&line).await)
    }

    /// The events past `after`, as the room page reads them.
    async fn peek(&self, after: u64) -> Vec<Value> {
        let line = json!({
            "command": "poll",
            "mesh": self.peer.mesh_id().as_str(),
            "after": after,
            "peek": true,
        });
        let answer = self.commands.run(&line.to_string()).await;
        serde_json::from_str(&answer).expect("a read answers with an array of events")
    }

    /// The body of the broadcast `id`, once it arrives.
    async fn body_of(&self, id: &str) -> String {
        let deadline = Instant::now() + WAIT;
        loop {
            let events = self.peek(0).await;
            let found = events.iter().find(|event| event["id"] == id);
            if let Some(event) = found {
                return event["body"].as_str().unwrap_or_default().to_owned();
            }
            assert!(Instant::now() < deadline, "the message never arrived");
            time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[test]
fn an_identity_never_prints_its_password() {
    let mut identity = PageIdentity::default();
    identity.password = Some(Password::new("hunter2".to_owned()));

    assert!(
        !format!("{identity:?}").contains("hunter2"),
        "a log of the identity must not hold the secret"
    );
}

#[tokio::test]
async fn a_blank_password_is_refused_with_the_rule_of_the_cli() {
    let mut identity = PageIdentity::default();
    identity.password = Some(Password::new("  ".to_owned()));

    let refused = BrowserPeer::create(None, identity)
        .await
        .expect_err("anyone can guess a blank secret");

    assert_eq!(
        refused.to_string(),
        "password must not be empty",
        "the text of the CLI"
    );
}

#[tokio::test]
async fn a_line_that_is_no_command_says_so() {
    let tab = Tab::alone().await;

    let answer = tab.commands.run("{\"command\":\"dance\"}").await;

    let reason = broadcast::sent_id(&answer).expect_err("there is no such command");
    assert!(reason.starts_with("not a command: "), "got {reason}");
}

#[tokio::test]
async fn a_10_kb_message_arrives_whole_in_each_direction() {
    let (first, second) = Tab::pair().await;
    let text = "0123456789".repeat(1024);

    for (from, to) in [(&first, &second), (&second, &first)] {
        let id = from.broadcast(&text).await.expect("the send is accepted");
        assert!(
            to.body_of(&id).await == text,
            "split and put together again"
        );
    }
}

/// The room of the page shows no private message yet, and the node takes it all the same.
#[tokio::test]
async fn a_private_message_is_received_and_kept() {
    let (first, second) = Tab::pair().await;
    let line: String = json!({
        "command": "msg",
        "mesh": first.peer.mesh_id().as_str(),
        "to": second.peer.nickname().as_str(),
        "body": "psst",
    })
    .to_string();

    // The seal key of a new peer can come after its roster entry.
    let deadline = Instant::now() + WAIT;
    let id = loop {
        if let Ok(id) = broadcast::sent_id(&first.commands.run(&line).await) {
            break id;
        }
        assert!(Instant::now() < deadline, "the message was never sent");
        time::sleep(Duration::from_millis(100)).await;
    };

    assert_eq!(second.body_of(&id).await, "psst", "it is in the events");
}

#[tokio::test]
async fn a_refused_text_gives_an_error() {
    let tab = Tab::alone().await;

    let reason = tab
        .broadcast("bell \u{7}")
        .await
        .expect_err("a control byte");

    assert!(reason.contains("control"), "the page shows why: {reason}");
    assert!(
        !reason.starts_with("not a command"),
        "the line is a command, only its text is refused: {reason}"
    );
}

#[tokio::test]
async fn a_message_of_an_empty_room_is_accepted_and_kept() {
    let tab = Tab::alone().await;

    let id = tab
        .broadcast("anyone?")
        .await
        .expect("an empty room takes it");

    assert_eq!(
        tab.body_of(&id).await,
        "anyone?",
        "its author still sees it"
    );
}

/// A tab alone broadcasts, and a peer joins in a later second, past the join horizon of a frame that
/// was signed at once.
async fn a_later_joiner_shows(body: &str) {
    let first = Tab::alone().await;
    let line = broadcast::command_line(first.peer.mesh_id().as_str(), body);
    let receipt = broadcast::receipt(&first.commands.run(&line).await)
        .expect("an empty room refuses nothing this small");
    let receipt: Value = serde_json::from_str(&receipt).expect("the page reads it with JSON.parse");
    assert_eq!(
        receipt["waits_for_peer"], true,
        "no peer is there: {receipt}"
    );
    let id = receipt["id"]
        .as_str()
        .expect("the page names the message by it")
        .to_owned();
    time::sleep(Duration::from_secs(2)).await;

    let second = Tab::joining(&first).await;

    assert!(
        second.body_of(&id).await == body,
        "the first peer of the room gets it whole"
    );
}

#[tokio::test]
async fn a_frame_of_an_empty_room_reaches_the_first_peer() {
    a_later_joiner_shows("anyone?").await;
}

#[tokio::test]
async fn a_split_body_of_an_empty_room_reaches_the_first_peer() {
    a_later_joiner_shows(&"s".repeat(10 * 1024)).await;
}

#[tokio::test]
async fn a_large_body_of_an_empty_room_reaches_the_first_peer() {
    a_later_joiner_shows(&"l".repeat(1024 * 1024)).await;
}

#[tokio::test]
async fn a_tab_that_left_answers_with_an_error() {
    let tab = Tab::alone().await;
    let line = broadcast::command_line(tab.peer.mesh_id().as_str(), "late");
    let commands = tab.commands.clone();

    tab.peer.leave().await.expect("the node closes");

    let reason = broadcast::sent_id(&commands.run(&line).await).expect_err("never silence");
    assert!(reason.contains("left"), "{reason}");
}

#[tokio::test]
async fn a_peer_that_leaves_goes_out_of_the_roster() {
    let (first, second) = Tab::pair().await;
    let gone = second.peer.nickname().clone();

    second.peer.leave().await.expect("the node closes");

    let deadline = Instant::now() + WAIT;
    while first.commands.roster().await.any(|name| name == gone) {
        assert!(
            Instant::now() < deadline,
            "the roster keeps a peer that left"
        );
        time::sleep(Duration::from_millis(50)).await;
    }
}

/// A tab lives for days, so what it keeps for the page has a cap.
#[tokio::test]
async fn the_events_kept_for_the_page_have_a_cap() {
    /// The cap on the events of the ring, `tuning::SURFACED_EVENTS_CAP`.
    const KEPT: usize = 1000;
    let (first, _second) = Tab::pair().await;

    for index in 0..KEPT + 100 {
        first
            .broadcast(&index.to_string())
            .await
            .expect("the send is accepted");
    }

    let events = first.peek(1).await;
    assert_eq!(events[0]["event"], "gap", "the reader hears of the loss");
    assert!(events.len() <= KEPT + 1, "kept {}", events.len());
}
