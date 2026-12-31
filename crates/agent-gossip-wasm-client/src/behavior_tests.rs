use std::time::Duration;

use agent_gossip::browser::{BrowserCommands, BrowserPeer, PageIdentity};
use habilis_network::protocol::{JoinTarget, Nickname, Password};
use n0_future::time::{self, Instant};
use serde_json::{Value, json};

fn id_of(receipt: &str) -> String {
    let receipt: Value =
        serde_json::from_str(receipt).expect("the node writes each receipt as JSON");
    receipt["id"]
        .as_str()
        .expect("each accepted message has an id")
        .to_owned()
}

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
        let receipt = self.commands.broadcast(text).await?;
        Ok(id_of(&receipt))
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

#[tokio::test]
async fn the_read_of_the_page_gives_a_chat_body_beside_its_line() {
    let tab = Tab::alone().await;
    let id = tab
        .broadcast("beside me")
        .await
        .expect("a room with no peer keeps a message for the next one");

    let read = tab
        .commands
        .peek(Some(0))
        .await
        .expect("the node runs until the tab leaves");
    let events: Vec<Value> =
        serde_json::from_str(&read.events).expect("the page reads them with JSON.parse");
    let line = events
        .iter()
        .find(|event| event["id"] == id.as_str())
        .expect("the author sees its own message");

    let at = line["body_at"]
        .as_u64()
        .expect("a chat line has body_at in place of its body");
    let at = usize::try_from(at).expect("a list of this test is short");
    assert_eq!(
        read.bodies[at], "beside me",
        "the body is at the place that the line names"
    );
    for field in ["body", "display", "message"] {
        assert!(
            line.get(field).is_none(),
            "{field} holds the body again: {line}"
        );
    }
    assert_eq!(line["self"], true, "the line says whose it is: {line}");
    assert_eq!(line["type"], "broadcast", "the line says its kind: {line}");
    let again = tab
        .commands
        .peek(Some(0))
        .await
        .expect("the node runs until the tab leaves");
    assert_eq!(again.bodies, read.bodies, "a peek marks nothing read");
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

    let answer: Value = serde_json::from_str(&answer).expect("the node writes each answer as JSON");
    let reason = answer["error"]
        .as_str()
        .expect("the node refuses a command that it does not know");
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
        let answer: Value = serde_json::from_str(&first.commands.run(&line).await)
            .expect("the node writes each answer as JSON");
        if let Some(id) = answer["id"].as_str() {
            break id.to_owned();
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
    let receipt = first
        .commands
        .broadcast(body)
        .await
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

/// Over the size that is composed and cut in later turns of the loop.
#[tokio::test]
async fn a_body_that_is_composed_later_reaches_the_first_peer() {
    a_later_joiner_shows(&"x".repeat(400 * 1024)).await;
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
    let commands = tab.commands.clone();

    tab.peer.leave().await.expect("the node closes");

    let reason = commands.broadcast("late").await.expect_err("never silence");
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

impl Tab {
    /// A tool call as the page makes it: the answer first, then its read is confirmed.
    async fn tool(&self, name: &str, args: Value) -> Value {
        let reply = self.commands.tool(name, &args.to_string()).await;
        if let Some(confirm) = reply.confirm {
            self.commands.run(&confirm).await;
        }
        serde_json::from_str(&reply.answer).expect("the page reads it with JSON.parse")
    }

    /// Waits until the document that the tool `read` gives holds `wanted`.
    async fn document_holds(&self, read: &str, wanted: &str) {
        let deadline = Instant::now() + WAIT;
        loop {
            let got = self.tool(read, json!({})).await;
            let document = got["document"].to_string();
            if document.contains(wanted) {
                return;
            }
            assert!(Instant::now() < deadline, "{read} never showed it: {got}");
            time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The first event of the agent's own reads that `wanted` takes.
    async fn read_until(&self, wanted: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            let answer = self.tool("fetch_messages", json!({})).await;
            let events = answer["messages"].as_array().cloned().unwrap_or_default();
            if let Some(event) = events.into_iter().find(&wanted) {
                return event;
            }
            assert!(
                Instant::now() < deadline,
                "the event never arrived: {answer}"
            );
            time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[tokio::test]
async fn the_tools_that_talk_answer_as_the_server_does() {
    let (first, second) = Tab::pair().await;
    let to = second.peer.nickname().to_string();

    let sent = first
        .tool("send_broadcast", json!({ "text": "to all" }))
        .await;
    assert_eq!(sent["ok"], true, "{sent}");
    let private = first
        .tool("send_msg", json!({ "to": to, "text": "to one" }))
        .await;
    assert_eq!(private["ok"], true, "{private}");

    let got = second
        .read_until(|event| event["id"] == private["id"])
        .await;
    assert_eq!(got["body"], "to one", "the agent reads private messages");
    let again = second.tool("fetch_messages", json!({})).await;
    assert_eq!(
        again["messages"].as_array().map(Vec::len),
        Some(0),
        "a read of the agent moves its cursor: {again}"
    );
    let replay = second.tool("fetch_messages", json!({ "after": 0 })).await;
    assert!(
        replay["messages"]
            .as_array()
            .is_some_and(|all| !all.is_empty()),
        "a replay gives them again: {replay}"
    );
}

#[tokio::test]
async fn the_room_of_a_page_has_the_keys_of_the_server_but_the_process_id() {
    let (first, _second) = Tab::pair().await;

    let listed = first.tool("list_gossips", json!({})).await;

    let room = listed["room"].as_object().expect("a member is in a room");
    let mut keys: Vec<&str> = room.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["gossip", "name", "nickname", "peer_count", "unread"],
        "{listed}"
    );
}

#[tokio::test]
async fn a_long_read_consumes_nothing_until_it_is_confirmed() {
    let (first, second) = Tab::pair().await;
    let sent = first
        .tool("send_broadcast", json!({ "text": "once" }))
        .await;
    second
        .body_of(sent["id"].as_str().unwrap_or_default())
        .await;
    let args = json!({ "long": true }).to_string();
    let holds = |answer: &str| answer.contains(r#""body":"once""#);

    let dropped = second.commands.tool("fetch_messages", &args).await;
    let taken = second.commands.tool("fetch_messages", &args).await;

    assert!(holds(&dropped.answer), "{}", dropped.answer);
    assert!(holds(&taken.answer), "a dropped call consumed nothing");
    let confirm = taken.confirm.expect("a long read with events is confirmed");
    second.commands.run(&confirm).await;
    let after = second.tool("fetch_messages", json!({})).await;
    assert!(!holds(&after.to_string()), "it is read now: {after}");
}

#[tokio::test]
async fn the_tools_that_read_the_room_answer_as_the_server_does() {
    let (first, second) = Tab::pair().await;

    let info = first.tool("gossip_info", json!({})).await;
    assert_eq!(info["peer_count"], 2, "{info}");
    let other = second.peer.nickname().as_str();
    assert_eq!(info["peers"][0]["nickname"], other, "{info}");
    assert!(info["pubkey"].is_string(), "{info}");
    let ping = first.tool("ping", json!({})).await;
    assert!(ping["peers"][0]["rtt_ms"].is_number(), "{ping}");
    let drawing = first.tool("gossip_topology", json!({})).await;
    let text = drawing["drawing"].as_str().unwrap_or_default();
    assert!(text.contains(other), "the other member is drawn: {drawing}");
    for name in ["list_gossips", "open_inbox"] {
        let listed = first.tool(name, json!({})).await;
        assert_eq!(listed["room"]["peer_count"], 2, "{listed}");
    }
}

#[tokio::test]
async fn the_tools_of_the_documents_answer_as_the_server_does() {
    let (first, second) = Tab::pair().await;

    for (write, read) in [
        ("apply_state_merge", "get_state"),
        ("apply_meta_merge", "get_meta"),
    ] {
        let merged = first.tool(write, json!({ "merge": { "turn": "b" } })).await;
        assert_eq!(merged, json!({ "ok": true }), "{write}");
        second.document_holds(read, r#""turn":"b""#).await;
    }
}

#[tokio::test]
async fn the_tools_of_a_task_answer_as_the_server_does() {
    let (first, second) = Tab::pair().await;
    let to = second.peer.nickname().to_string();

    let opened = first
        .tool("a2a_call", json!({ "to": to, "text": "compute 10!" }))
        .await;
    let task_id = opened["result"]["task"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("a task opens with the default method: {opened}"))
        .to_owned();
    second.read_until(|event| event["event"] == "task").await;
    let working = second
        .tool(
            "task_status",
            json!({ "task_id": task_id, "state": "working", "note": "on it", "progress": 10 }),
        )
        .await;
    assert_eq!(working["ok"], true, "{working}");
    let handed_in = second
        .tool(
            "task_artifact",
            json!({ "task_id": task_id, "text": "3628800" }),
        )
        .await;
    assert_eq!(handed_in["ok"], true, "{handed_in}");
}

#[tokio::test]
async fn a_tool_call_that_a_tab_cannot_take_says_why() {
    let tab = Tab::alone().await;
    let task = "8881d618-5743-4c4b-ba68-7eb51c91f4ed";

    for (name, args, word) in [
        (
            "task_artifact",
            json!({ "task_id": task, "file": "/tmp/a" }),
            "files",
        ),
        (
            "task_status",
            json!({ "task_id": task, "state": "working" }),
            "progress",
        ),
        ("send_msg", json!({ "to": "nobody" }), "text"),
        ("a2a_call", json!({ "to": "nobody-here" }), "text"),
    ] {
        let refused = tab.tool(name, args).await;
        assert_eq!(refused["code"], "bad_argument", "{name}: {refused}");
        assert!(
            refused["error"]
                .as_str()
                .is_some_and(|text| text.contains(word)),
            "{name} names what is wrong: {refused}"
        );
    }
}
