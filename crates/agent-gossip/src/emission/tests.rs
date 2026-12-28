//! Output-module tests: the JSON wire format (shape assertions + insta
//! snapshots + proptests). The wire serializers under test live in
//! [`super::simple_event`].

use habilis_network::embed::{JoinStall, NodeEvent, NodeSink};
use habilis_network::protocol::messages::{Authored, Verified};
use habilis_network::protocol::{Message, MessageKind, PresenceSubtype};

use super::simple_event::{format_msg_json, format_presence_json};
use crate::a2a::{Waiting, node, status_update_params, wire};
use crate::emission::capture_events::capture_events;
use crate::emission::simple_event;
use crate::output_event::LegNews;

fn parse(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|error| panic!("invalid JSON: {error}\n{text}"))
}

#[test]
fn a_task_message_payload_keeps_its_non_text_parts_and_drops_the_text_parts() {
    let mut message = crate::a2a::Message::text(crate::a2a::Role::User, "the brief");
    message.parts.push(crate::a2a::Part {
        data: Some(serde_json::json!({"k": 1})),
        ..crate::a2a::Part::default()
    });
    let json = simple_event::event_json(&super::OutputEvent::TaskMessage {
        id: "frame-id".to_owned(),
        ts: habilis_network::protocol::UnixSecs::ZERO,
        mesh: "mesh".to_owned(),
        author: "alice-bot".to_owned(),
        author_key: habilis_network::protocol::AuthorKey::from([7; 32]),
        peer: "calm-otter".to_owned(),
        task_id: "task-id".to_owned(),
        state: None,
        text: "the brief".to_owned(),
        label: None,
        payload: Some(Box::new(crate::a2a::NonTextParts::of(message))),
        is_self: false,
    })
    .expect("a task leg has a JSON line");
    let parsed = parse(&json);
    assert_eq!(
        parsed["payload"]["parts"],
        serde_json::json!([{"data": {"k": 1}}]),
        "only the data part stays in the payload: {json}"
    );
    assert_eq!(
        parsed["payload"]["role"], "ROLE_USER",
        "the other fields stay in the payload: {json}"
    );
}

/// A task line from an RPC `SendMessage` names the key of its sender. A nickname is a label that
/// two live keys can share, so a reader that tells the senders apart needs the key.
#[test]
fn a_task_message_line_names_the_key_of_its_sender_when_two_senders_share_a_name() {
    let line_from = |key: u8| {
        let leg = super::OutputEvent::TaskMessage {
            id: "frame-id".to_owned(),
            ts: habilis_network::protocol::UnixSecs::ZERO,
            mesh: "mesh".to_owned(),
            author: "twin".to_owned(),
            author_key: habilis_network::protocol::AuthorKey::from([key; 32]),
            peer: "calm-otter".to_owned(),
            task_id: "task-id".to_owned(),
            state: None,
            text: "the brief".to_owned(),
            label: None,
            payload: None,
            is_self: false,
        };
        parse(&simple_event::event_json(&leg).expect("a task leg has a JSON line"))
    };

    let first = line_from(7);
    let second = line_from(8);

    assert_eq!(
        first["pubkey"],
        habilis_network::protocol::AuthorKey::from([7; 32]).to_string(),
        "the line carries the key of its sender: {first}"
    );
    assert_ne!(
        first["pubkey"], second["pubkey"],
        "two senders with one name give two keys"
    );
}

// ── format_msg_json: msg type ──────────────────────────────

fn nick(name: &str) -> habilis_network::protocol::Nickname {
    habilis_network::protocol::Nickname::from(name)
}

fn sid() -> habilis_network::protocol::MeshId {
    habilis_network::protocol::MeshId::from("test")
}

/// A chat frame carrying a real A2A payload, its frame id pinned to the
/// payload's `messageId` — the invariant the send path establishes.
/// The key of the test peer called `name`: a label picks the key, and two names give two keys.
fn test_key(name: &str) -> habilis_network::protocol::AuthorKey {
    let mut bytes = [0_u8; 32];
    for (slot, byte) in bytes.iter_mut().zip(name.bytes().cycle()) {
        *slot = byte;
    }
    habilis_network::protocol::AuthorKey::from(bytes)
}

fn view(message: Message) -> Authored {
    Verified::fixture_unchecked(message, habilis_network::protocol::AuthorKey::from([0; 32]))
        .authored()
}

fn chat_frame_raw(author: &str, text: &str) -> Message {
    let payload = status_update_params::compose_broadcast(&sid(), text);
    let frame_id = habilis_network::protocol::MessageId::try_new(payload.message_id.as_str())
        .expect("an a2a id is a valid frame id");
    let body = status_update_params::payload_body(&payload).expect("payload serializes");
    Message::new_app(
        &sid(),
        &nick(author),
        habilis_network::protocol::AppFrameParams::new(
            wire::app_tag(wire::BROADCAST),
            None,
            None,
            body,
        ),
    )
    .id(frame_id)
}

fn chat_frame(author: &str, text: &str) -> Authored {
    view(chat_frame_raw(author, text))
}

#[test]
fn json_message_has_all_fields() {
    let message = chat_frame("alice", "hello");
    let json = format_msg_json(&message, false, None);
    let parsed = parse(&json);
    assert_eq!(parsed["event"], "message", "the event field is message");
    assert_eq!(parsed["type"], "broadcast", "the type field is broadcast");
    assert_eq!(
        parsed["gossip"],
        sid().as_str(),
        "the gossip field is sid().as_str()"
    );
    assert_eq!(parsed["author"], "alice", "the author field is alice");
    assert_eq!(parsed["body"], "hello", "the body field is hello");
    assert!(parsed["to"].is_null(), "the to field is null");
    assert_eq!(parsed["self"], false, "the self field is false");
    assert!(parsed["id"].is_string(), "the id field is a string");
    assert!(parsed["ts"].is_number(), "the ts field is a number");
    // The embedded A2A object rides along whole (v1.0 ProtoJSON: no inline
    // `kind`, `ROLE_USER`), its id the frame's id.
    assert_eq!(
        parsed["message"]["messageId"], parsed["id"],
        "the embedded A2A messageId is the frame id"
    );
    assert_eq!(
        parsed["message"]["role"], "ROLE_USER",
        "the embedded A2A role stays ROLE_USER on the wire"
    );
    assert_eq!(
        parsed["message"]["parts"][0]["text"], "hello",
        "the embedded message keeps its text part unchanged"
    );
    // An author view always has a key: the fixture's zero key here, never an omitted field.
    assert_eq!(
        parsed["pubkey"],
        "0".repeat(64),
        "the pubkey field is 0.repeat(64)"
    );
}

#[test]
fn json_signed_message_exposes_full_pubkey() {
    // A real (signed) message carries the author's full Ed25519 public key
    // (hex) in the JSON event — the identity behind the display nickname.
    let identity = habilis_network::protocol::Identity::generate();
    let message = chat_frame_raw("alice", "hi").sign(&identity).authored();
    let parsed = parse(&format_msg_json(&message, false, None));
    let pubkey = parsed["pubkey"].as_str().expect("signed event has pubkey");
    assert_eq!(
        pubkey,
        message.key().to_string(),
        "event pubkey must be the message's key"
    );
    assert_eq!(pubkey.len(), 64, "full 32-byte key as hex");
}

#[test]
fn json_self_flag_true() {
    let message = chat_frame("alice", "hi");
    let parsed = parse(&format_msg_json(&message, true, None));
    assert_eq!(parsed["self"], true, "the self field is true");
}

#[test]
fn json_body_escapes_quotes() {
    let message = chat_frame("alice", r#"say "hello""#);
    let json = format_msg_json(&message, false, None);
    let parsed = parse(&json);
    assert_eq!(
        parsed["body"], r#"say "hello""#,
        "the body field is r#say hello#"
    );
}

#[test]
fn json_body_escapes_backslashes() {
    let message = chat_frame("alice", r"path\to\file");
    let json = format_msg_json(&message, false, None);
    let parsed = parse(&json);
    assert_eq!(
        parsed["body"], r"path\to\file",
        "the body field is rpath\\to\\file"
    );
}

// ── format_msg_json: presence type ─────────────────────────

#[test]
fn json_presence_joined() {
    let message = view(Message::new_joined(&sid(), &nick("alice")));
    let parsed = parse(&format_presence_json(
        &message,
        PresenceSubtype::Joined,
        &test_key("x"),
    ));
    assert_eq!(parsed["event"], "message", "the event field is message");
    assert_eq!(parsed["type"], "presence", "the type field is presence");
    assert_eq!(parsed["subtype"], "joined", "the subtype field is joined");
    assert_eq!(parsed["author"], "alice", "the author field is alice");
    assert_eq!(
        parsed["gossip"],
        sid().as_str(),
        "the gossip field is sid().as_str()"
    );
    assert_eq!(
        parsed["display"], "💬️ `<alice>` has joined",
        "the display field is 💬️ `<alice>` has joined"
    );
}

/// A synthetic presence is minted by this node, so the key of its frame is ours. The line names
/// the peer that the presence is about, and two peers that share a nickname get two keys.
#[test]
fn a_synthetic_joined_prints_the_key_of_the_peer() {
    let (out, mut events) = capture_events();
    let minted_here = Message::new_joined(&sid(), &nick("twin"))
        .sign(&habilis_network::protocol::Identity::generate())
        .authored();
    let peer = test_key("peer");

    out.print_presence(&minted_here, &peer);

    let event = events.try_recv().expect("the presence reaches the sink");
    let line = simple_event::event_json(&event).expect("a presence has a JSON line");
    assert_eq!(
        parse(&line)["pubkey"],
        peer.to_string(),
        "the line names the peer and not the node that minted the frame: {line}"
    );
}

#[test]
fn json_presence_left() {
    let message = view(Message::new_left(&sid(), &nick("bob")));
    let parsed = parse(&format_presence_json(
        &message,
        PresenceSubtype::Left,
        &test_key("x"),
    ));
    assert_eq!(parsed["subtype"], "left", "the subtype field is left");
    assert_eq!(parsed["author"], "bob", "the author field is bob");
}

// ── task type ──────────────────────────────────────────────

/// The value cluster for the `status_frame` test helper: the crafted
/// frame's task id (with optional beat metadata).
struct StatusFrameArgs<'caller> {
    task_id: &'caller str,
    state: crate::a2a::TaskState,
    note: Option<&'caller str>,
    metadata: Option<serde_json::Value>,
}

/// A task **status** frame carrying `state` (with optional beat metadata).
fn status_frame_raw(author: &str, to: &str, args: StatusFrameArgs<'_>) -> Message {
    let StatusFrameArgs {
        task_id,
        state,
        note,
        metadata,
    } = args;
    let tid = crate::a2a::TaskId::from_uuid_str(task_id).expect("valid task id");
    let update = status_update_params::status_update(
        &sid(),
        status_update_params::StatusUpdateParams {
            task_id: &tid,
            state,
            note,
            metadata,
        },
    );
    let body = status_update_params::payload_body(&update).expect("payload serializes");
    let kind = MessageKind::app_to(wire::STATUS, test_key(to), None);
    Message::new_frame(&sid(), &nick(author), kind, body)
}

fn status_frame(author: &str, to: &str, args: StatusFrameArgs<'_>) -> Authored {
    view(status_frame_raw(author, to, args))
}

#[test]
fn task_event_json_shape() {
    use super::OutputEvent;
    let message = status_frame(
        "drift-oak",
        "calm-otter",
        StatusFrameArgs {
            task_id: "550e8400-e29b-41d4-a716-446655440000",
            state: crate::a2a::TaskState::Working,
            note: Some("on it"),
            metadata: None,
        },
    );
    // Routed through `event_json` so the captured-event form is
    // byte-identical to the stdout `--output json` line.
    let json = simple_event::event_json(&OutputEvent::Task {
        message: Box::new(message),
        is_self: false,
        to_name: Some(nick("calm-otter")),
        news: LegNews::Quiet,
    })
    .expect("task event produces a JSON line");
    let parsed = parse(&json);
    assert_eq!(parsed["event"], "task", "the event field is task");
    assert_eq!(
        parsed["author"], "drift-oak",
        "the author field is drift-oak"
    );
    assert_eq!(parsed["to"], "calm-otter", "the to field is calm-otter");
    assert_eq!(
        parsed["task_id"], "550e8400-e29b-41d4-a716-446655440000",
        "the task_id field is 550e8400-e29b-41d4-a716-446655440000"
    );
    assert_eq!(
        parsed["kind"], "status-update",
        "the kind field is status-update"
    );
    assert_eq!(parsed["state"], "working", "the state field is working");
    assert_eq!(parsed["self"], false, "the self field is false");
    assert!(parsed["id"].is_string(), "the id field is a string");
    assert!(parsed["ts"].is_number(), "the ts field is a number");
    // The A2A construct rides along whole for A2A-aware consumers (v1.0
    // ProtoJSON: no inline `kind`, `TASK_STATE_*`).
    assert_eq!(
        parsed["payload"]["status"]["state"], "TASK_STATE_WORKING",
        "a working status keeps the v1.0 TASK_STATE_WORKING name"
    );
    assert!(parsed.get("phase").is_none(), "the phase key is absent");
    // Distinct top-level event — never the `message` family, no `type` key.
    assert!(parsed.get("type").is_none(), "the type key is absent");
}

#[test]
fn task_self_echo_flag() {
    use super::OutputEvent;
    let message = status_frame(
        "drift-oak",
        "calm-otter",
        StatusFrameArgs {
            task_id: "550e8400-e29b-41d4-a716-446655440000",
            state: crate::a2a::TaskState::Completed,
            note: Some("looks good"),
            metadata: None,
        },
    );
    let json = simple_event::event_json(&OutputEvent::Task {
        message: Box::new(message),
        is_self: true,
        to_name: Some(nick("calm-otter")),
        news: LegNews::Quiet,
    })
    .expect("task event produces a JSON line");
    let parsed = parse(&json);
    assert_eq!(parsed["self"], true, "the self field is true");
    assert_eq!(
        parsed["kind"], "status-update",
        "the kind field is status-update"
    );
    assert_eq!(parsed["state"], "completed", "the state field is completed");
    assert_eq!(
        parsed["payload"]["status"]["state"], "TASK_STATE_COMPLETED",
        "a completed status keeps the v1.0 TASK_STATE_COMPLETED name"
    );
}

#[test]
fn task_event_carries_the_waiting_flag_only_when_the_leg_has_one() {
    use super::OutputEvent;
    let line = |metadata| {
        let message = status_frame(
            "calm-otter",
            "drift-oak",
            StatusFrameArgs {
                task_id: "550e8400-e29b-41d4-a716-446655440000",
                state: crate::a2a::TaskState::Working,
                note: None,
                metadata,
            },
        );
        let json = simple_event::event_json(&OutputEvent::Task {
            message: Box::new(message),
            is_self: false,
            to_name: Some(nick("drift-oak")),
            news: LegNews::Quiet,
        })
        .expect("task event produces a JSON line");
        parse(&json)
    };
    let waiting = line(status_update_params::waiting_metadata(Waiting::User));
    assert_eq!(waiting["event"], "task", "the event field is task");
    assert_eq!(
        waiting["waiting"], "user",
        "the waiting field names the user"
    );
    let plain = line(None);
    assert!(plain.get("waiting").is_none(), "got: {plain}");
    assert!(plain.get("progress").is_none(), "got: {plain}");
}

/// A check-in's progress rides the task event as a top-level integer, next to the tag.
#[test]
fn task_event_carries_the_progress_of_a_check_in() {
    use super::OutputEvent;
    let message = status_frame(
        "calm-otter",
        "drift-oak",
        StatusFrameArgs {
            task_id: "550e8400-e29b-41d4-a716-446655440000",
            state: crate::a2a::TaskState::Working,
            note: Some("tests pass"),
            metadata: Some(status_update_params::status_metadata(
                Waiting::User,
                Some("60".parse().expect("60 is a valid progress")),
                7,
            )),
        },
    );
    let json = simple_event::event_json(&OutputEvent::Task {
        message: Box::new(message),
        is_self: false,
        to_name: Some(nick("drift-oak")),
        news: LegNews::Quiet,
    })
    .expect("task event produces a JSON line");
    let parsed = parse(&json);
    assert_eq!(parsed["progress"], 60, "the progress is a percentage");
    assert_eq!(parsed["waiting"], "user", "the wait rides along");
}

/// The record keeps the reason from a `working` leg only, so the event key
/// follows: a peer that sends `input-required` with `mesh:waiting` must not
/// make the initiator badge a task that is not working.
#[test]
fn task_event_has_no_waiting_key_on_a_leg_that_is_not_working() {
    use super::OutputEvent;
    let message = status_frame(
        "calm-otter",
        "drift-oak",
        StatusFrameArgs {
            task_id: "550e8400-e29b-41d4-a716-446655440000",
            state: crate::a2a::TaskState::InputRequired,
            note: None,
            metadata: Some(status_update_params::status_metadata(
                Waiting::User,
                Some("40".parse().expect("40 is a percentage")),
                1,
            )),
        },
    );
    let json = simple_event::event_json(&OutputEvent::Task {
        message: Box::new(message),
        is_self: false,
        to_name: Some(nick("drift-oak")),
        news: LegNews::Quiet,
    })
    .expect("task event produces a JSON line");
    let parsed = parse(&json);
    assert_eq!(
        parsed["state"], "input-required",
        "the state field is input-required"
    );
    assert!(parsed.get("waiting").is_none(), "got: {parsed}");
    assert!(parsed.get("progress").is_none(), "got: {parsed}");
}

#[test]
fn task_progress_event_json_shape() {
    use super::OutputEvent;
    let message = status_frame(
        "calm-otter",
        "drift-oak",
        StatusFrameArgs {
            task_id: "550e8400-e29b-41d4-a716-446655440000",
            state: crate::a2a::TaskState::Working,
            note: None,
            metadata: Some(status_update_params::beat_metadata(Some(
                "35".parse().expect("35 is a percentage"),
            ))),
        },
    );
    let json = simple_event::event_json(&OutputEvent::Task {
        message: Box::new(message),
        is_self: false,
        to_name: Some(nick("drift-oak")),
        news: LegNews::Quiet,
    })
    .expect("progress event produces a JSON line");
    let parsed = parse(&json);
    // A beat renders as a distinct `task_progress` event, never as a content `task` event.
    assert_eq!(
        parsed["event"], "task_progress",
        "the event field is task_progress"
    );
    assert_eq!(
        parsed["task_id"], "550e8400-e29b-41d4-a716-446655440000",
        "the task_id field is 550e8400-e29b-41d4-a716-446655440000"
    );
    assert_eq!(parsed["progress"], 35, "the progress field is 35");
    assert!(parsed.get("done").is_none(), "the done field is gone");
    assert!(parsed.get("phase").is_none(), "the phase key is absent");
    assert_eq!(
        parsed["display"], "💬️ task progress `<calm-otter>` → `<drift-oak>`: 35%",
        "the progress line names both peers and the percentage"
    );
}

#[test]
fn task_timeout_event_json_shape() {
    use super::{OutputEvent, TaskGoneReason};
    use crate::a2a::TaskId;
    for (reason, reason_text) in [
        (TaskGoneReason::Timeout, "timeout"),
        (TaskGoneReason::PeerLeft, "peer-left"),
    ] {
        let json = simple_event::event_json(&OutputEvent::TaskTimeout {
            task_id: TaskId::from("550e8400-e29b-41d4-a716-446655440000"),
            reason,
        })
        .expect("task_timeout event produces a JSON line");
        let parsed = parse(&json);
        assert_eq!(
            parsed["event"], "task_timeout",
            "the event field is task_timeout"
        );
        assert_eq!(
            parsed["task_id"], "550e8400-e29b-41d4-a716-446655440000",
            "the task_id field is 550e8400-e29b-41d4-a716-446655440000"
        );
        assert_eq!(
            parsed["reason"], reason_text,
            "the reason field is {reason_text}"
        );
    }
}

#[test]
fn task_overdue_event_json_shape() {
    use super::OutputEvent;
    use crate::a2a::TaskId;
    let event = OutputEvent::TaskOverdue {
        notice: crate::output_event::OverdueNotice {
            task_id: TaskId::from("550e8400-e29b-41d4-a716-446655440000"),
            peer: habilis_network::protocol::Nickname::from("calm-otter"),
            label: Some("review the diff".to_owned()),
            age_secs: 660,
            waiting: Waiting::User,
            not_picked_up: true,
            alarm: 3,
        },
    };
    let json = simple_event::event_json(&event).expect("task_overdue event produces a JSON line");
    let parsed = parse(&json);
    assert_eq!(
        parsed["event"], "task_overdue",
        "the event field is task_overdue"
    );
    assert_eq!(parsed["peer"], "calm-otter", "the peer field is calm-otter");
    assert_eq!(parsed["age_secs"], 660, "the age is in seconds");
    assert_eq!(parsed["alarm"], 3, "the alarm says its number");
    assert!(
        parsed.get("last_nudge").is_none(),
        "an alarm about a worker that waits on its user asks for no nudge, so it is no last one"
    );
    assert_eq!(
        parsed["display"],
        "💬️ task overdue · `<calm-otter>` · review the diff · no check-in for 11 min \
         · alarm 3 · waiting on user · not picked up",
        "the line carries every part that is set"
    );
    assert!(simple_event::is_visible(&event), "the user must see it");
    assert!(
        !node::wakes(&event),
        "an alarm about a worker that waits on its user is shown without a ring"
    );
    assert!(node::is_pollable(&event), "poll must serve it");
}

/// A bare alarm names the short task id and leaves out every unset part.
#[test]
fn task_overdue_display_leaves_out_unset_parts() {
    use super::OutputEvent;
    use crate::a2a::TaskId;
    let event = OutputEvent::TaskOverdue {
        notice: crate::output_event::OverdueNotice {
            task_id: TaskId::from("550e8400-e29b-41d4-a716-446655440000"),
            peer: habilis_network::protocol::Nickname::from("calm-otter"),
            label: None,
            age_secs: 600,
            waiting: Waiting::Nobody,
            not_picked_up: false,
            alarm: 1,
        },
    };
    let json = simple_event::event_json(&event).expect("task_overdue event produces a JSON line");
    assert_eq!(
        parse(&json)["display"],
        "💬️ task overdue · `<calm-otter>` · 550e8400 · no check-in for 10 min · alarm 1",
        "unset parts are absent"
    );
}

/// The flag of a worker that never picked the task up is left out when it is not set, as are the
/// other flags, and the silence reads in seconds under a minute.
#[test]
fn task_overdue_leaves_out_an_unset_flag_and_shows_short_silence_in_seconds() {
    use super::OutputEvent;
    use crate::a2a::TaskId;
    let overdue = |age_secs: u64, not_picked_up: bool| OutputEvent::TaskOverdue {
        notice: crate::output_event::OverdueNotice {
            task_id: TaskId::from("550e8400-e29b-41d4-a716-446655440000"),
            peer: habilis_network::protocol::Nickname::from("calm-otter"),
            label: None,
            age_secs,
            waiting: Waiting::Nobody,
            not_picked_up,
            alarm: 1,
        },
    };
    let quiet = simple_event::event_json(&overdue(30, false)).expect("an event line");
    assert!(
        parse(&quiet).get("not_picked_up").is_none(),
        "an unset flag is not on the line"
    );
    assert_eq!(
        parse(&quiet)["display"],
        "💬️ task overdue · `<calm-otter>` · 550e8400 · no check-in for 30 s · alarm 1",
        "under a minute the silence is in seconds"
    );
    let set = simple_event::event_json(&overdue(120, true)).expect("an event line");
    assert_eq!(
        parse(&set)["not_picked_up"],
        true,
        "a set flag is on the line"
    );
    assert!(
        parse(&set)["display"]
            .as_str()
            .is_some_and(|display| display.contains("no check-in for 2 min")),
        "from a minute on the silence is in minutes"
    );
}

/// The daemon marks the last alarm that asks to act, so a plugin can say "tell the user" without
/// knowing how many alarms there are; the key is absent on every other alarm.
#[test]
fn task_overdue_marks_the_last_nudge() {
    use super::OutputEvent;
    use crate::a2a::TaskId;
    use crate::a2a::tuning::OVERDUE_PUSHED_ALARMS;
    let line = |alarm: u32| {
        let event = OutputEvent::TaskOverdue {
            notice: crate::output_event::OverdueNotice {
                task_id: TaskId::from("550e8400-e29b-41d4-a716-446655440000"),
                peer: habilis_network::protocol::Nickname::from("calm-otter"),
                label: None,
                age_secs: 600,
                waiting: Waiting::Nobody,
                not_picked_up: false,
                alarm,
            },
        };
        parse(&simple_event::event_json(&event).expect("an event line"))
    };
    let last = line(OVERDUE_PUSHED_ALARMS);
    assert_eq!(
        last["last_nudge"], true,
        "the last alarm that asks to act says so"
    );
    assert_eq!(
        last["alarm"], OVERDUE_PUSHED_ALARMS,
        "the line names which alarm it is"
    );
    for alarm in [1, OVERDUE_PUSHED_ALARMS + 1] {
        assert!(
            line(alarm).get("last_nudge").is_none(),
            "only the last alarm that asks to act carries the key, not alarm {alarm}"
        );
    }
}

/// An alarm that says the worker waits on its user is shown, but does not wake.
#[test]
fn task_overdue_waiting_on_the_user_does_not_wake() {
    use super::OutputEvent;
    use crate::a2a::TaskId;
    let event = OutputEvent::TaskOverdue {
        notice: crate::output_event::OverdueNotice {
            task_id: TaskId::from("550e8400-e29b-41d4-a716-446655440000"),
            peer: habilis_network::protocol::Nickname::from("calm-otter"),
            label: None,
            age_secs: 600,
            waiting: Waiting::User,
            not_picked_up: false,
            alarm: 1,
        },
    };
    assert!(simple_event::is_visible(&event), "the user must see it");
    assert!(!node::wakes(&event), "nothing is done, so no wake");
    assert!(node::is_pollable(&event), "poll must serve it");
}

/// The `task_gap` event rings the bell, is served by poll and is never shown.
#[test]
fn task_gap_event_json_shape() {
    use super::OutputEvent;
    use crate::a2a::{TaskId, TaskState};
    let event = OutputEvent::TaskGap {
        notice: crate::output_event::GapNotice {
            task_id: TaskId::from("550e8400-e29b-41d4-a716-446655440000"),
            peer: habilis_network::protocol::Nickname::from("calm-otter"),
            label: None,
            state: TaskState::InputRequired,
            text: Some("which port?".to_owned()),
            truncated: false,
            review: false,
            waiting: Waiting::Nobody,
            approved: false,
        },
    };
    let json = simple_event::event_json(&event).expect("task_gap event produces a JSON line");
    let parsed = parse(&json);
    assert_eq!(parsed["event"], "task_gap", "the event field is task_gap");
    assert_eq!(
        parsed["task_id"], "550e8400-e29b-41d4-a716-446655440000",
        "the line names the task"
    );
    assert_eq!(parsed["peer"], "calm-otter", "and the worker");
    assert_eq!(parsed["text"], "which port?", "and the question");
    assert!(
        !simple_event::is_visible(&event),
        "the user is not shown it"
    );
    assert!(
        node::wakes(&event),
        "the sender's agent is woken to read it"
    );
    assert!(node::is_pollable(&event), "poll must serve it");
    assert!(
        parsed.get("approved").is_none() && parsed.get("review").is_none(),
        "a flag that is false leaves its key out"
    );

    let bare = OutputEvent::TaskGap {
        notice: crate::output_event::GapNotice {
            task_id: TaskId::from("550e8400-e29b-41d4-a716-446655440000"),
            peer: habilis_network::protocol::Nickname::from("calm-otter"),
            label: None,
            state: TaskState::InputRequired,
            text: None,
            truncated: false,
            review: true,
            waiting: Waiting::Nobody,
            approved: false,
        },
    };
    let bare_json = simple_event::event_json(&bare).expect("task_gap event produces a JSON line");
    assert!(
        parse(&bare_json).get("text").is_none(),
        "a gap with no text leaves the key out"
    );
}

/// A `task_gap` that carries the end of the task is as invisible as the one that carries a
/// question: the agent reads its `state`, and the line names the task by its label.
#[test]
fn a_task_gap_that_ends_the_task_is_not_shown_either() {
    use super::OutputEvent;
    use crate::a2a::{TaskId, TaskState};
    let event = OutputEvent::TaskGap {
        notice: crate::output_event::GapNotice {
            task_id: TaskId::from("550e8400-e29b-41d4-a716-446655440000"),
            peer: habilis_network::protocol::Nickname::from("calm-otter"),
            label: Some("port it".to_owned()),
            state: TaskState::Completed,
            text: Some("all done".to_owned()),
            truncated: false,
            review: false,
            waiting: Waiting::Nobody,
            approved: false,
        },
    };
    let json = simple_event::event_json(&event).expect("task_gap event produces a JSON line");
    let parsed = parse(&json);
    assert_eq!(parsed["state"], "completed", "the line names the end");
    assert_eq!(parsed["label"], "port it", "and the task by its label");
    assert!(!simple_event::is_visible(&event), "no end is shown");
    assert!(node::wakes(&event), "the agent is woken to read it");

    let approved = OutputEvent::TaskGap {
        notice: crate::output_event::GapNotice {
            task_id: TaskId::from("550e8400-e29b-41d4-a716-446655440000"),
            peer: habilis_network::protocol::Nickname::from("calm-otter"),
            label: Some("port it".to_owned()),
            state: TaskState::Completed,
            text: None,
            truncated: false,
            review: false,
            waiting: Waiting::Nobody,
            approved: true,
        },
    };
    let approved_json =
        simple_event::event_json(&approved).expect("task_gap event produces a JSON line");
    assert_eq!(
        parse(&approved_json)["approved"],
        true,
        "the line tells a task list that this end was asked for"
    );
    assert!(!simple_event::is_visible(&approved), "no end is shown");
    assert!(
        !node::wakes(&approved),
        "the agent sent the approval, so its end takes no turn"
    );
}

/// The worker's reminder rings the bell and is never shown.
#[test]
fn checkin_due_event_json_shape() {
    use super::OutputEvent;
    use crate::a2a::TaskId;
    let event = OutputEvent::CheckinDue {
        notice: crate::output_event::CheckinNotice {
            task_id: TaskId::from("550e8400-e29b-41d4-a716-446655440000"),
            peer: habilis_network::protocol::Nickname::from("calm-otter"),
            text: Some("which port?".to_owned()),
            truncated: true,
            has_file: false,
            brief: true,
        },
    };
    let json = simple_event::event_json(&event).expect("checkin_due event produces a JSON line");
    let parsed = parse(&json);
    assert_eq!(
        parsed["event"], "checkin_due",
        "the event field is checkin_due"
    );
    assert_eq!(
        parsed["text"], "which port?",
        "the reminder repeats the follow-up"
    );
    assert_eq!(parsed["truncated"], true, "the cut is reported");
    assert!(
        parsed.get("has_file").is_none(),
        "a flag that is not set carries no key, got: {parsed}"
    );
    assert_eq!(parsed["brief"], true, "the text is the opening brief");
    assert!(!simple_event::is_visible(&event), "it is never shown");
    assert!(node::wakes(&event), "it must ring the bell");
    assert!(node::is_pollable(&event), "poll must serve it");
}

// ── peer_timeout / peer_return shape ───────────────────────

#[test]
fn peer_timeout_json_shape() {
    let json = simple_event::event_json(&super::OutputEvent::PeerTimeout {
        nickname: nick("ball-blue"),
        key: habilis_network::protocol::AuthorKey::from([0xab; 32]),
        last_seen_secs_ago: 94,
    })
    .expect("a peer_timeout event has a JSON line");
    let parsed = parse(&json);
    assert_eq!(
        parsed["event"], "peer_timeout",
        "the event field is peer_timeout"
    );
    assert_eq!(
        parsed["nickname"], "ball-blue",
        "the nickname field is ball-blue"
    );
    assert_eq!(
        parsed["last_seen_secs_ago"], 94,
        "the last_seen_secs_ago field is 94"
    );
    assert_eq!(
        parsed["display"], "💬️ `<ball-blue>` went quiet",
        "the display field is 💬️ `<ball-blue>` went quiet"
    );
}

/// A silent or returning peer is named by its key: two peers can share a nickname, and the line
/// must say which of them went quiet.
#[test]
fn the_timeout_and_return_lines_name_the_key_of_the_peer() {
    let (out, mut events) = capture_events();
    let peer = test_key("quiet-twin");

    out.peer_timeout(&nick("twin"), &peer, 94);
    out.peer_return(&nick("twin"), &peer);

    for event_name in ["peer_timeout", "peer_return"] {
        let event = events.try_recv().expect("the event reaches the sink");
        let line = simple_event::event_json(&event).expect("the event has a JSON line");
        let parsed = parse(&line);
        assert_eq!(
            parsed["event"], event_name,
            "the lines come in order: {line}"
        );
        assert_eq!(
            parsed["pubkey"],
            peer.to_string(),
            "the line names the peer by its key: {line}"
        );
    }
}

/// A node that joined and has no link to a member says why. The line carries the cause of the engine
/// and its text for people, and an agent that reads the history hears it.
#[test]
fn a_join_stall_of_the_engine_is_a_line_with_its_cause_and_its_text() {
    let (out, mut events) = capture_events();

    out.emit(NodeEvent::JoinStalled {
        cause: JoinStall::NoRelay,
        topic: false,
    });

    let event = events.try_recv().expect("the stall leaves the sink");
    let line = simple_event::event_json(&event).expect("the event has a JSON line");
    let parsed = parse(&line);
    assert_eq!(parsed["event"], "join_stalled", "{line}");
    assert_eq!(parsed["cause"], "no_relay", "{line}");
    let text = JoinStall::NoRelay.message(false);
    assert_eq!(parsed["display"], format!("💬️ {text}"), "{line}");
    assert!(node::is_pollable(&event), "the history keeps it: {line}");
    assert!(
        node::wakes(&event),
        "it rings the bell of the history: {line}"
    );
}

/// For each stall of `causes`, whether it takes a turn of the agent of a plugin.
fn stall_turns(topic: bool, causes: &[JoinStall]) -> Vec<bool> {
    let (out, mut events) = capture_events();
    for &cause in causes {
        out.emit(NodeEvent::JoinStalled { cause, topic });
    }
    std::iter::from_fn(|| events.try_recv().ok())
        .map(|event| node::pushes(&event))
        .collect()
}

/// A plugin hands its agent 1 turn for a stall, at the first cause that asks for an act. "Nobody
/// answered" on a topic asks for none, and each later cause is a line only.
#[test]
fn a_join_stall_gives_1_turn_at_the_first_cause_that_asks_for_an_act() {
    let causes = [
        JoinStall::NobodyAnswered,
        JoinStall::NoRelay,
        JoinStall::NoPath,
    ];

    assert_eq!(stall_turns(true, &causes), [false, true, false], "a topic");
    assert_eq!(stall_turns(false, &causes), [true, false, false], "a room");
}

/// `holder_full` says that the node keeps trying, so it asks for no act, and it does not take the
/// turn from a later cause that does.
#[test]
fn a_full_holder_takes_no_turn_from_a_later_cause() {
    let causes = [JoinStall::HolderFull, JoinStall::NoPath];

    for topic in [false, true] {
        assert_eq!(
            stall_turns(topic, &causes),
            [false, true],
            "the full holder left the turn free, topic {topic}"
        );
    }
}

#[test]
fn peer_return_json_shape() {
    let json = simple_event::event_json(&super::OutputEvent::PeerReturn {
        nickname: nick("ball-blue"),
        key: habilis_network::protocol::AuthorKey::from([0xab; 32]),
    })
    .expect("a peer_return event has a JSON line");
    let parsed = parse(&json);
    assert_eq!(
        parsed["event"], "peer_return",
        "the event field is peer_return"
    );
    assert_eq!(
        parsed["nickname"], "ball-blue",
        "the nickname field is ball-blue"
    );
    assert_eq!(
        parsed["display"], "💬️ `<ball-blue>` came back",
        "the display field is 💬️ `<ball-blue>` came back"
    );
}

#[test]
fn events_lost_json_carries_a_display_line() {
    use crate::emission::OutputEvent;

    let json = simple_event::event_json(&OutputEvent::EventsLost { lost: 9216 })
        .expect("an events_lost event serializes to JSON");
    let parsed = parse(&json);
    assert_eq!(parsed["event"], "events_lost", "the event field");
    assert_eq!(parsed["lost"], 9216, "the lost field");
    assert_eq!(
        parsed["display"], "💬️ 9216 events were lost before the poll history",
        "the user sees how many events were lost"
    );
}

#[test]
fn receipt_json_shape() {
    let json = simple_event::event_json(&super::OutputEvent::Receipt {
        from: nick("ball-blue"),
        ref_id: "7a1c".to_owned(),
        state: "delivered".to_owned(),
        ts: 1_792_000_000,
    })
    .expect("a receipt event has a JSON line");
    assert_eq!(
        json,
        r#"{"event":"receipt","from":"ball-blue","ref":"7a1c","state":"delivered","ts":1792000000,"is_visible":false}"#,
        "a delivered receipt is written as this exact one-line JSON"
    );
}

#[test]
fn receipt_event_is_invisible_and_stamped_so() {
    let event = crate::emission::OutputEvent::Receipt {
        from: nick("ball-blue"),
        ref_id: "7a1c".to_owned(),
        state: "read".to_owned(),
        ts: 1,
    };
    assert!(
        !simple_event::is_visible(&event),
        "a receipt is bookkeeping, so showing it would wake the agent for nothing"
    );
    let line = crate::emission::event_json(&event).expect("the test event serializes to JSON");
    assert_eq!(
        parse(&line)["is_visible"],
        false,
        "the event is hidden from the user"
    );
    assert_eq!(parse(&line)["state"], "read", "the receipt state is read");
}

// ── all outputs are valid single-line JSON ─────────────────────

#[test]
fn json_output_is_single_line() {
    let msgs: Vec<String> = vec![
        format_msg_json(&chat_frame("alice", "hello world"), false, None),
        format_presence_json(
            &view(Message::new_joined(&sid(), &nick("charlie"))),
            PresenceSubtype::Joined,
            &test_key("charlie"),
        ),
        format_presence_json(
            &view(Message::new_left(&sid(), &nick("dave"))),
            PresenceSubtype::Left,
            &test_key("dave"),
        ),
    ];
    for json in msgs {
        assert!(
            !json.contains('\n'),
            "agents read the stream line by line, so a newline would split one event in two: {json}"
        );
        assert!(parse(&json).is_object(), "the line parses to a json object");
    }
}

mod snapshots {
    use habilis_network::protocol::messages::Authored;
    use habilis_network::protocol::{Message, MessageKind, PresenceSubtype};

    use super::{format_msg_json, format_presence_json, nick, test_key, view};
    use crate::a2a::{status_update_params, wire};

    /// Deterministic task frames for the wire-pinned snapshots: ids fixed,
    /// timestamps from the fixture.
    fn snap_frame_raw(kind: MessageKind, body: &str) -> Message {
        Message::fixture(kind, body)
    }

    fn snap_frame(kind: MessageKind, body: &str) -> Authored {
        view(snap_frame_raw(kind, body))
    }

    const SNAP_TASK_ID: &str = "550e8400-e29b-41d4-a716-446655440000";

    fn snap_status(
        state: crate::a2a::TaskState,
        note: Option<&str>,
        metadata: Option<serde_json::Value>,
    ) -> String {
        let tid = crate::a2a::TaskId::from(SNAP_TASK_ID);
        let mut update = status_update_params::status_update(
            &habilis_network::protocol::MeshId::from("test"),
            status_update_params::StatusUpdateParams {
                task_id: &tid,
                state,
                note,
                metadata,
            },
        );
        // Pin the note message's random id for a stable snapshot.
        if let Some(message) = update.status.message.as_mut() {
            message.message_id =
                crate::a2a::MessageId::from("00000000-0000-0000-0000-000000000002");
        }
        let body = status_update_params::payload_body(&update).expect("payload serializes");
        let frame = snap_frame(
            MessageKind::app_to(wire::STATUS, test_key("calm-otter"), None),
            body.as_str(),
        );
        super::super::simple_event::format_task_json(&frame, false, Some(&nick("calm-otter")))
    }

    #[test]
    fn snap_task_confirm() {
        insta::assert_snapshot!(snap_status(
            crate::a2a::TaskState::Completed,
            Some("looks good"),
            None,
        ));
    }

    #[test]
    fn snap_task_progress() {
        insta::assert_snapshot!(snap_status(
            crate::a2a::TaskState::Working,
            None,
            Some(status_update_params::beat_metadata("35".parse().ok())),
        ));
    }

    #[test]
    fn snap_task_done() {
        let tid = crate::a2a::TaskId::from(SNAP_TASK_ID);
        let mut update = status_update_params::artifact_update(
            &habilis_network::protocol::MeshId::from("test"),
            &tid,
            "2 findings: missing await in recv; unbounded buffer in flush",
            1,
        );
        update.artifact.artifact_id = "00000000-0000-0000-0000-00000000000a".to_string();
        update.metadata = None;
        let body = status_update_params::payload_body(&update).expect("payload serializes");
        let frame = snap_frame(
            MessageKind::app_to(wire::ARTIFACT, test_key("calm-otter"), None),
            body.as_str(),
        );
        insta::assert_snapshot!(super::super::simple_event::format_task_json(
            &frame,
            false,
            Some(&nick("calm-otter"))
        ));
    }

    /// A deterministic chat frame for snapshots: the payload's random
    /// `messageId` is pinned to the fixture id so the snapshot is stable and
    /// the frame keeps the id == messageId invariant.
    fn snap_chat_frame_raw(text: &str) -> Message {
        let mut payload = status_update_params::compose_broadcast(
            &habilis_network::protocol::MeshId::from("test"),
            text,
        );
        payload.message_id = crate::a2a::MessageId::from("00000000-0000-0000-0000-000000000001");
        let body = status_update_params::payload_body(&payload).expect("payload serializes");
        Message::fixture(MessageKind::app_broadcast(wire::BROADCAST), body.as_str())
    }

    fn snap_chat_frame(text: &str) -> Authored {
        view(snap_chat_frame_raw(text))
    }

    /// The directed twin of [`snap_chat_frame`].
    fn snap_msg_frame_raw(text: &str) -> Message {
        let mut payload = status_update_params::compose_msg(
            &habilis_network::protocol::MeshId::from("test"),
            text,
        );
        payload.message_id = crate::a2a::MessageId::from("00000000-0000-0000-0000-000000000001");
        let body = status_update_params::payload_body(&payload).expect("payload serializes");
        Message::fixture(
            MessageKind::app_to(wire::MSG, test_key("addressed-nick"), None),
            body.as_str(),
        )
    }

    fn snap_msg_frame(text: &str) -> Authored {
        view(snap_msg_frame_raw(text))
    }

    #[test]
    fn snap_broadcast_message() {
        insta::assert_snapshot!(format_msg_json(
            &snap_chat_frame("What is Rust?"),
            false,
            None
        ));
    }

    /// Pins the two fields that separate a private line from a public one:
    /// `type: "msg"` with a non-null `to`, and the `→` in `display`.
    #[test]
    fn snap_msg_message() {
        insta::assert_snapshot!(format_msg_json(
            &snap_msg_frame("Rust is a systems language."),
            false,
            Some(&nick("addressed-nick"))
        ));
    }

    #[test]
    fn snap_presence_joined() {
        let message = view(Message::fixture(
            MessageKind::Presence {
                subtype: PresenceSubtype::Joined,
            },
            "",
        ));
        let key_of_the_frame = habilis_network::protocol::AuthorKey::from([0; 32]);
        insta::assert_snapshot!(format_presence_json(
            &message,
            PresenceSubtype::Joined,
            &key_of_the_frame
        ));
    }

    #[test]
    fn snap_presence_left() {
        let message = view(Message::fixture(
            MessageKind::Presence {
                subtype: PresenceSubtype::Left,
            },
            "",
        ));
        let key_of_the_frame = habilis_network::protocol::AuthorKey::from([0; 32]);
        insta::assert_snapshot!(format_presence_json(
            &message,
            PresenceSubtype::Left,
            &key_of_the_frame
        ));
    }

    /// The `{"event":"state",…}` line a shared-state change emits on the
    /// `--output json` stream: header + the newly-derived `document` + `display` +
    /// `self`. Field order is wire-pinned.
    fn snap_state(slice: &str, document: &serde_json::Value, is_self: bool) -> String {
        super::super::simple_event::format_state_json(
            habilis_network::protocol::Channel::State,
            &view(Message::fixture(MessageKind::State, &slice_body(slice))),
            Some(document),
            is_self,
        )
    }

    /// The body of a slice frame, as the engine writes it.
    fn slice_body(value: &str) -> String {
        format!(r#"{{"version":1,"value":{value}}}"#)
    }

    /// Every peer's agent card, the shape a `meta` document holds.
    fn four_card_meta_document() -> serde_json::Value {
        let card = serde_json::json!({
            "name": "peer",
            "description": "agent-gossip peer — an AI agent reachable over the mesh's A2A gossip binding",
            "version": "0.9.0 (1f15293 dirty:false)",
            "capabilities": {"streaming": true, "extensions": [
                {"uri": "https://agent-habilis.dev/a2a/ext/mesh-broadcast/v1", "description": "gossip-wide broadcast Messages"},
                {"uri": "https://agent-habilis.dev/a2a/ext/mesh-state/v1", "description": "a shared RFC 7386 JSON document per gossip"},
                {"uri": "https://agent-habilis.dev/a2a/ext/mesh-a2a-rpc/v1", "description": "serves A2A over gossip"},
                {"uri": "https://agent-habilis.dev/a2a/ext/mesh-seal/v1", "params": {"x25519": "C1MW9JGaHdWscBb7Kwa5Vo8o8zsdURZP4TdMsc6xwLNP"}}
            ]},
            "skills": [{"id": "chat", "name": "chat"}, {"id": "delegate", "name": "delegate"}]
        });
        let peers: serde_json::Map<String, serde_json::Value> = ["aa", "bb", "cc", "dd"]
            .iter()
            .map(|nick| {
                (
                    (*nick).to_owned(),
                    serde_json::json!({"card": card, "model": "m", "harness": "h", "status": "idle"}),
                )
            })
            .collect();
        serde_json::json!({ "peers": peers })
    }

    /// A `meta` event drops the derived document: it is every peer's agent
    /// card, ~4k tokens with four peers, and an agent reads it on demand with
    /// `meta get`. The display stays. A meta echo with every card would make a
    /// poll after a join reach 30 KB.
    #[test]
    fn a_meta_event_carries_no_document() {
        let message = view(Message::fixture(
            MessageKind::State,
            &slice_body(r#"{"status":"busy"}"#),
        ));
        let document = four_card_meta_document();
        let line = super::super::simple_event::format_state_json(
            habilis_network::protocol::Channel::Meta,
            &message,
            Some(&document),
            false,
        );
        let parsed: serde_json::Value =
            serde_json::from_str(&line).expect("the JSON text comes from the test itself");
        assert!(
            parsed.get("document").is_none(),
            "the large meta document stays in the state file, not in the event line: {line}"
        );
        assert!(
            parsed["display"]
                .as_str()
                .expect("the JSON field is a string in this test")
                .contains("changed shared state"),
            "the display line stays on a meta event: {line}"
        );
    }

    /// Pin: a `state` event keeps its document; the MCP tools promise it.
    #[test]
    fn a_state_event_keeps_its_document() {
        let message = view(Message::fixture(
            MessageKind::State,
            &slice_body(r#"{"turn":"b"}"#),
        ));
        let document = serde_json::json!({"turn": "b"});
        let line = super::super::simple_event::format_state_json(
            habilis_network::protocol::Channel::State,
            &message,
            Some(&document),
            false,
        );
        let parsed: serde_json::Value =
            serde_json::from_str(&line).expect("the JSON text comes from the test itself");
        assert_eq!(
            parsed["document"], document,
            "the document field is document"
        );
    }

    #[test]
    fn snap_state_change() {
        insta::assert_snapshot!(snap_state(
            r#"{"turn": "b"}"#,
            &serde_json::json!({"turn": "b", "n": 1}),
            false,
        ));
    }

    #[test]
    fn snap_state_self() {
        insta::assert_snapshot!(snap_state(
            r#"{"n": 1}"#,
            &serde_json::json!({"n": 1}),
            true,
        ));
    }
}

mod prop {
    use proptest::arbitrary::any;
    use proptest::collection::vec as arb_vec;
    use proptest::strategy::Strategy;
    use proptest::{prop_assert, prop_assert_eq, proptest};

    fn arb_ascii_body() -> impl Strategy<Value = String> {
        arb_vec(0x20u8..0x7eu8, 0..200)
            .prop_map(|bytes| String::from_utf8(bytes).expect("the bytes are printable ASCII"))
    }

    fn arb_nickname() -> impl Strategy<Value = habilis_network::protocol::Nickname> {
        "[a-z]{3,8}-[a-z]{3,8}".prop_map(|raw| {
            habilis_network::protocol::Nickname::try_new(&raw).expect("the test nickname is valid")
        })
    }

    proptest! {
        #![proptest_config(crate::proptest_support::config())]
        #[test]
        fn prop_message_json_is_valid(
            body_text in arb_ascii_body(),
            author in arb_nickname(),
            is_self in any::<bool>(),
        ) {
            let expected = body_text.clone();
            let message = super::chat_frame(author.as_str(), &body_text);
            let json = super::format_msg_json(&message, is_self, None);
            let parsed: serde_json::Value = serde_json::from_str(&json).expect("the JSON text comes from the test itself");
            prop_assert_eq!(parsed["body"].as_str().expect("the JSON field is a string in this test"), expected.as_str());
            prop_assert_eq!(
                parsed["message"]["parts"][0]["text"].as_str().expect("the JSON field is a string in this test"),
                expected.as_str()
            );
            prop_assert!(!json.contains('\n'));
        }
    }
}

/// A task message line keeps the time of its leg. A reader that polls later gets the same `ts`
/// as the stream printed, so the two lines of one event agree.
#[test]
fn a_task_message_line_keeps_the_time_of_its_leg() {
    let leg = super::OutputEvent::TaskMessage {
        id: "frame-id".to_owned(),
        ts: habilis_network::protocol::UnixSecs::from_secs(1_700_000_000),
        mesh: "mesh".to_owned(),
        author: "alice-bot".to_owned(),
        author_key: habilis_network::protocol::AuthorKey::from([7; 32]),
        peer: "calm-otter".to_owned(),
        task_id: "task-id".to_owned(),
        state: None,
        text: "the brief".to_owned(),
        label: None,
        payload: None,
        is_self: false,
    };
    let line = simple_event::event_json(&leg).expect("a task leg has a JSON line");
    assert_eq!(
        parse(&line)["ts"],
        1_700_000_000_i64,
        "the line must carry the time of the leg, not the time of the render"
    );
}
