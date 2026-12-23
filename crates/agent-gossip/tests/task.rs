//! Native A2A task lifecycle tests (in-process, via the `InProcNode`
//! harness). A task is created by a directed `message/send` over the gossip
//! request/response binding — the **initiator** mints the id and the worker returns the
//! `Task` — then advanced by worker-pushed `TaskStatusUpdate` /
//! `TaskArtifactUpdate` frames (the A2A streaming plane) and initiator
//! `message/send` follow-ups, and closed by the **worker's** `completed`
//! status after the initiator approves. All run through the real event loop
//! (real iroh mesh, no subprocess).
//!
//! The CLI/stdout/Unix-socket wire contract lives in `monitor_contract.rs`;
//! the gossip request/response mechanics in `a2a_rpc.rs`.

use std::time::Duration;

use agent_gossip::a2a::status_update_params::{self, Progress};
use agent_gossip::output_event::{LegNews, OutputEvent, TaskGoneReason};
use agent_gossip::{TaskId, TaskState};
use agent_gossip_test_fixtures as common;
use common::{InProcNode, MSG_TIMEOUT, task_id_of, three_peers};

/// A brief of about 20 KB seals past the single-frame cap, so the request splits into shard
/// frames. The worker must still serve it as one logical request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_multi_frame_brief_is_served_as_one_request() {
    let alice = InProcNode::create("t-big").await;
    let mut bob = InProcNode::join(&alice.mesh, "t-big-bob").await;
    common::warm_up(&alice, &mut [&mut bob]).await;

    let big_brief = format!("big brief {}", "data ".repeat(4 * 1024));
    let response = alice.create_task("t-big-bob", &big_brief).await;
    assert!(
        response["result"]["task"].is_object(),
        "the multi-frame (sharded) call was not served: {response}"
    );
    assert!(
        bob.wait_task_message(MSG_TIMEOUT).await,
        "the worker never saw the multi-frame task brief"
    );

    alice.leave().await;
    bob.leave().await;
}

/// The initiator's one-line task label rides the brief as `mesh:label` and
/// reaches the worker's agent intact, so both panes name the task the same way.
/// A brief without one is named by its first line of text, on both sides.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_label_reaches_the_worker_and_falls_back_to_the_first_line() {
    let alice = InProcNode::create("t-label").await;
    let mut bob = InProcNode::join(&alice.mesh, "t-label-bob").await;
    common::warm_up(&alice, &mut [&mut bob]).await;

    alice
        .create_task_labeled(
            "t-label-bob",
            "attack the plan",
            Some("review: agent-gossip project"),
        )
        .await;
    assert!(bob.wait_task_message(MSG_TIMEOUT).await, "brief surfaced");
    assert_eq!(
        bob.task_message_label(),
        Some(Some("review: agent-gossip project".to_owned())),
        "the worker never saw the initiator's label"
    );

    let mut carol = InProcNode::join(&alice.mesh, "t-label-carol").await;
    common::warm_up(&alice, &mut [&mut carol]).await;
    alice
        .create_task("t-label-carol", "unlabeled brief\nwith a second line")
        .await;
    assert!(carol.wait_task_message(MSG_TIMEOUT).await, "brief surfaced");
    assert_eq!(
        carol.task_message_label(),
        Some(Some("unlabeled brief".to_owned())),
        "an unlabeled brief is named by its first line, so the worker's row is not its id"
    );

    alice.leave().await;
    bob.leave().await;
    carol.leave().await;
}

/// The full native lifecycle: create → worker `working` → worker artifact
/// (parks in `input-required`) → initiator approval message → worker
/// `completed`. The initiator observes each worker push; the worker authors
/// the terminal `completed`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_lifecycle_worker_completes_after_approval() {
    let mut alice = InProcNode::create("t-life").await;
    let mut bob = InProcNode::join(&alice.mesh, "t-life-bob").await;
    common::warm_up(&alice, &mut [&mut bob]).await;

    let response = alice.create_task("t-life-bob", "port the parser").await;
    let task_id = task_id_of(&response);
    assert!(
        bob.wait_task_message(MSG_TIMEOUT).await,
        "bob saw the brief"
    );

    // Worker accepts (working) → initiator sees it.
    bob.task_checkin(
        &task_id,
        "on it",
        Progress::try_from(50).expect("50 is a percentage"),
    )
    .await;
    assert!(
        alice.wait_task_state(TaskState::Working, MSG_TIMEOUT).await,
        "initiator never saw the worker accept"
    );
    // …and so does the worker's own record. Asserting only at completion would
    // let a half-regression through, where `working` is dropped but `completed`
    // still lands.
    assert_eq!(
        served_state(&alice, "t-life-bob", &task_id).await,
        "TASK_STATE_WORKING",
        "the worker's own record never left submitted"
    );

    // Worker returns a result (artifact) → parks in input-required for review.
    bob.task_artifact(&task_id, "here is the port").await;
    assert!(
        alice
            .wait_task_state(TaskState::InputRequired, MSG_TIMEOUT)
            .await,
        "initiator never saw the result / review park"
    );

    // Initiator approves via a SendMessage follow-up.
    let approve = alice.task_message("t-life-bob", &task_id, "approved").await;
    assert!(
        approve["result"]["task"].is_object(),
        "approval acked: {approve}"
    );

    // The worker authors the terminal `completed`.
    bob.task_state(&task_id, TaskState::Completed, "done").await;
    assert!(
        alice
            .wait_task_state(TaskState::Completed, MSG_TIMEOUT)
            .await,
        "initiator never saw the worker complete the task"
    );

    assert_eq!(
        served_state(&alice, "t-life-bob", &task_id).await,
        "TASK_STATE_COMPLETED",
        "the worker's own record never went terminal"
    );

    alice.leave().await;
    bob.leave().await;
}

/// A worker's graceful leave cancels the initiator's live task immediately —
/// surfaced as `task_timeout` with reason `peer-left`, long before the idle
/// debounce could fire — and a follow-up call to the departed peer fails fast
/// as an unknown peer instead of parking for its full deadline (the roster
/// gate's live-task bypass must not extend to terminal records).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_leave_cancels_live_task_and_fails_followup_fast() {
    let mut alice = InProcNode::create("t-left").await;
    let mut bob = InProcNode::join(&alice.mesh, "t-left-bob").await;
    common::warm_up(&alice, &mut [&mut bob]).await;

    let response = alice.create_task("t-left-bob", "doomed work").await;
    let task_id = task_id_of(&response);
    assert!(
        bob.wait_task_message(MSG_TIMEOUT).await,
        "bob saw the brief"
    );
    bob.task_checkin(
        &task_id,
        "on it",
        Progress::try_from(50).expect("50 is a percentage"),
    )
    .await;
    assert!(
        alice.wait_task_state(TaskState::Working, MSG_TIMEOUT).await,
        "initiator never saw the worker accept"
    );

    bob.leave().await;

    assert!(
        alice
            .wait_for(MSG_TIMEOUT, |events| {
                events.iter().any(|event| {
                    matches!(
                        event,
                        OutputEvent::TaskTimeout {
                            reason: TaskGoneReason::PeerLeft,
                            ..
                        }
                    )
                })
            })
            .await,
        // Which of the two links broke matters: no `presence:left` at all means
        // the leave broadcast never reached the initiator, whereas a `left`
        // without the `task_timeout` means it arrived and the cancel did not
        // fire off it.
        "the worker's leave never canceled the live task\nalice saw: {:?}",
        alice.events()
    );

    // The record is terminal, so the roster gate applies again: the departed
    // peer is unknown and the call fails now, not at its deadline.
    let followup = alice
        .a2a_call(
            "t-left-bob",
            "GetTask",
            serde_json::json!({ "id": task_id.as_str() }),
        )
        .await;
    assert_eq!(followup["error"]["code"], -32602, "got: {followup}");

    alice.leave().await;
}

/// The state the **worker** serves from its own registry for `task_id`. The
/// worker is the A2A *server*, so this — not the initiator's mirror — is the
/// authoritative record, and it is the one a worker's own status leg has to
/// reach. A worker that fed its own sealed status frame back to its own state
/// machine would answer `working` to `GetTask` for an approved task, and the idle
/// sweep would reap finished work. Asserting only the initiator's mirror cannot
/// see any of that.
async fn served_state(initiator: &InProcNode, worker: &str, task_id: &TaskId) -> String {
    let served = initiator
        .a2a_call(
            worker,
            "GetTask",
            serde_json::json!({ "id": task_id.as_str() }),
        )
        .await;
    served["result"]["status"]["state"]
        .as_str()
        .unwrap_or_else(|| panic!("GetTask returned no state: {served}"))
        .to_owned()
}

/// A status leg carries its state **in the body**, so it is the only leg kind the
/// sealed-self-echo bug could reach — and the only one that can pin the *sharded*
/// `ingest_own_leg` call site. A note over `MAX_MESSAGE_SIZE` splits the leg, so
/// this drives `broadcast_directed_frame`'s multipart branch, which self-ingests
/// separately from the single-frame one.
///
/// A large *artifact* cannot substitute: the artifact ingest branch never reads
/// the body, so it advances the record identically whether it is handed the
/// sealed frame or the plaintext twin. Such a test passes with the bug present.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn own_sharded_status_leg_completes_the_workers_own_record() {
    let alice = InProcNode::create("t-shard").await;
    let mut bob = InProcNode::join(&alice.mesh, "t-shard-bob").await;
    common::warm_up(&alice, &mut [&mut bob]).await;

    let task_id = task_id_of(&alice.create_task("t-shard-bob", "big note").await);
    assert!(
        bob.wait_task_message(MSG_TIMEOUT).await,
        "bob saw the brief"
    );

    // A worker cannot close a task it never accepted, so take the offer first —
    // the sharded leg under test is the `completed` one.
    bob.task_checkin(
        &task_id,
        "on it",
        Progress::try_from(50).expect("50 is a percentage"),
    )
    .await;

    // Comfortably past MAX_MESSAGE_SIZE (3840), so the leg must split.
    let note = "x".repeat(8 * 1024);
    bob.task_state(&task_id, TaskState::Completed, &note).await;

    assert_eq!(
        served_state(&alice, "t-shard-bob", &task_id).await,
        "TASK_STATE_COMPLETED",
        "the worker's own record never went terminal on the sharded path"
    );

    alice.leave().await;
    bob.leave().await;
}

/// `CancelTask` was broken by the same sealed-self-echo defect, and worse: the
/// canceller emits a sealed `canceled` status, fed its own unreadable frame back,
/// and never advanced its own record — then the daemon built the RPC *response*
/// from that same un-advanced record. So the reply told its caller the task was
/// not canceled, while the peer was told it was. Both halves are asserted here:
/// the response, and the worker's record that the leg reaches.
///
/// The caller is the canceller: its daemon records the cancel and sends the leg, so the worker's
/// own end then finds the task over. It never surfaces on the caller as news, which would hand the
/// agent a turn about the cancel that it has just asked for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_advances_the_cancellers_own_record_and_response() {
    let mut alice = InProcNode::create("t-cancel").await;
    let mut bob = InProcNode::join(&alice.mesh, "t-cancel-bob").await;
    common::warm_up(&alice, &mut [&mut bob]).await;

    let task_id = task_id_of(&alice.create_task("t-cancel-bob", "never mind").await);
    assert!(
        bob.wait_task_message(MSG_TIMEOUT).await,
        "bob saw the brief"
    );

    let canceled = alice
        .a2a_call(
            "t-cancel-bob",
            "CancelTask",
            serde_json::json!({ "id": task_id.as_str() }),
        )
        .await;
    assert_eq!(
        canceled["result"]["status"]["state"], "TASK_STATE_CANCELED",
        "CancelTask's response must report the task canceled: {canceled}"
    );
    assert!(
        bob.wait_for(MSG_TIMEOUT, |events| peer_canceled_legs(events) >= 1)
            .await,
        "the worker gets the cancel as a leg of its peer"
    );
    assert_eq!(
        served_state(&alice, "t-cancel-bob", &task_id).await,
        "TASK_STATE_CANCELED",
        "the worker's record follows the cancel leg"
    );
    assert!(
        !alice
            .wait_for(Duration::from_secs(1), |events| peer_canceled_legs(events)
                >= 1)
            .await,
        "an end of the worker after the caller's own cancel is no news to the caller"
    );

    alice.leave().await;
    bob.leave().await;
}

/// A cancel is recorded by the canceller at the call, whether or not its leg reaches the worker, so
/// the task is then canceled and a second `CancelTask` is refused as not cancelable, with no second
/// leg. A worker that missed the first leg is not repaired by a repeat of the cancel: the repair is
/// the owed end, which the canceller sends again when the worker beats on a task that it ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_cancel_of_a_canceled_task_is_refused_and_sends_no_second_leg() {
    let alice = InProcNode::create("t-cancel-twice").await;
    let mut bob = InProcNode::join(&alice.mesh, "t-cancel-twice-bob").await;
    common::warm_up(&alice, &mut [&mut bob]).await;
    let task_id = task_id_of(&alice.create_task("t-cancel-twice-bob", "never mind").await);
    assert!(
        bob.wait_task_message(MSG_TIMEOUT).await,
        "bob saw the brief"
    );
    let cancel = serde_json::json!({ "id": task_id.as_str() });

    let first = alice
        .a2a_call("t-cancel-twice-bob", "CancelTask", cancel.clone())
        .await;
    // The canceller records the cancel at the call, so the repeat below mends a leg and not a record.
    assert_eq!(
        first["result"]["status"]["state"], "TASK_STATE_CANCELED",
        "the first cancel answers from the record that it has just changed: {first}"
    );
    assert!(
        bob.wait_for(MSG_TIMEOUT, |events| peer_canceled_legs(events) >= 1)
            .await,
        "the first cancel sends its leg"
    );
    let second = alice
        .a2a_call("t-cancel-twice-bob", "CancelTask", cancel)
        .await;

    assert_eq!(
        second["error"]["code"], -32002,
        "the repeat of a cancel on a canceled task is refused as not cancelable: {second}"
    );
    assert!(
        !bob.wait_for(Duration::from_secs(1), |events| peer_canceled_legs(events)
            >= 2)
            .await,
        "the task is over, so a refused cancel owes no leg: the owed end mends a leg that the worker missed"
    );

    alice.leave().await;
    bob.leave().await;
}

/// A cancel names the peer it is for, and a name that is not the party of the task is refused: a
/// mistyped `to` must not end a task of another peer without a word.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_that_names_another_peer_is_refused_and_ends_nothing() {
    let (alice, mut bob, mut gamma) = three_peers("t-cancel-to").await;
    common::warm_up(&alice, &mut [&mut bob, &mut gamma]).await;
    let task_id = task_id_of(&alice.create_task(bob.nickname.as_str(), "never mind").await);
    assert!(
        bob.wait_task_message(MSG_TIMEOUT).await,
        "bob saw the brief"
    );

    let refused = alice
        .a2a_call(
            gamma.nickname.as_str(),
            "CancelTask",
            serde_json::json!({ "id": task_id.as_str() }),
        )
        .await;

    assert_eq!(
        refused["error"]["code"], -32602,
        "the cancel names a peer that is not the party of the task: {refused}"
    );
    assert!(
        !bob.wait_for(Duration::from_secs(1), |events| peer_canceled_legs(events)
            >= 1)
            .await,
        "a refused cancel sends no leg"
    );
    assert_eq!(
        served_state(&alice, bob.nickname.as_str(), &task_id).await,
        "TASK_STATE_SUBMITTED",
        "the task goes on"
    );

    alice.leave().await;
    bob.leave().await;
    gamma.leave().await;
}

/// The approval of a follow-up, as `a2a_call` with `approve` builds it.
fn approval(mesh: &str, task_id: &TaskId) -> serde_json::Value {
    let mut message = serde_json::to_value(status_update_params::send_message_payload(
        &agent_gossip::MeshId::from(mesh),
        Some(task_id),
        "approved",
        None,
    ))
    .expect("a message serializes to JSON");
    message["metadata"] = serde_json::json!({ "mesh:approve": true });
    serde_json::json!({ "message": message })
}

/// An approval closes the task with no turn for either agent: the worker's daemon completes the
/// result it holds in review without surfacing the approval to its agent, and the initiator's
/// daemon takes the `completed` as the end it asked for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approval_closes_the_task_with_no_turn_for_either_agent() {
    let mut alice = InProcNode::create("t-approve").await;
    let mut bob = InProcNode::join(&alice.mesh, "t-approve-bob").await;
    common::warm_up(&alice, &mut [&mut bob]).await;
    let task_id = task_id_of(&alice.create_task("t-approve-bob", "build it").await);
    assert!(
        bob.wait_task_message(MSG_TIMEOUT).await,
        "bob saw the brief"
    );
    bob.task_artifact(&task_id, "built").await;
    assert!(
        alice
            .wait_task_state(TaskState::InputRequired, MSG_TIMEOUT)
            .await,
        "the result waits on alice's review"
    );
    let briefs_seen = peer_messages(bob.events());

    let approved = alice
        .a2a_call(
            "t-approve-bob",
            "SendMessage",
            approval(&alice.mesh, &task_id),
        )
        .await;
    assert_eq!(
        approved["result"]["task"]["status"]["state"], "TASK_STATE_COMPLETED",
        "the approving call reads the task closed, so its agent asks no more: {approved}"
    );
    assert_eq!(
        served_state(&alice, "t-approve-bob", &task_id).await,
        "TASK_STATE_COMPLETED",
        "the worker's daemon completed the task"
    );
    let woken = |events: &[OutputEvent]| {
        events.iter().any(|event| {
            // The answer can overtake the end leg: its notice is then marked approved, and only
            // ends the row.
            let gap = matches!(event, OutputEvent::TaskGap { notice } if !notice.approved);
            let unasked_end = matches!(
                event,
                OutputEvent::Task { message, is_self: false, news, .. }
                    if *news != LegNews::Expected
                        && status_update_params::frame_task_state(message) == Some(TaskState::Completed)
            );
            gap || unasked_end
        })
    };
    assert!(
        !alice.wait_for(Duration::from_secs(2), woken).await,
        "the end is the one alice asked for, so nothing about it wakes her"
    );
    let quiet_ends = alice
        .events()
        .iter()
        .filter(|event| {
            let leg = matches!(
                event,
                OutputEvent::Task { message, is_self: false, news, .. }
                    if *news == LegNews::Expected
                        && status_update_params::frame_task_state(message) == Some(TaskState::Completed)
            );
            let notice = matches!(
                event,
                OutputEvent::TaskGap { notice }
                    if notice.approved && notice.state == TaskState::Completed
            );
            leg || notice
        })
        .count();
    assert_eq!(
        quiet_ends, 1,
        "alice's row ends once, by the end leg or by the answer that overtook it"
    );
    assert_eq!(
        peer_messages(bob.events()),
        briefs_seen,
        "the approval asks bob's agent for nothing, so it does not surface"
    );

    alice.leave().await;
    bob.leave().await;
}

/// An approval is only for a result that waits on review: on a task that works, the initiator's
/// daemon refuses it, and nothing is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approval_without_a_result_in_review_is_refused() {
    let alice = InProcNode::create("t-approve-early").await;
    let mut bob = InProcNode::join(&alice.mesh, "t-approve-early-bob").await;
    common::warm_up(&alice, &mut [&mut bob]).await;
    let task_id = task_id_of(&alice.create_task("t-approve-early-bob", "build it").await);
    assert!(
        bob.wait_task_message(MSG_TIMEOUT).await,
        "bob saw the brief"
    );
    let refused = alice
        .a2a_call(
            "t-approve-early-bob",
            "SendMessage",
            approval(&alice.mesh, &task_id),
        )
        .await;
    assert_eq!(
        refused["error"]["code"], -32602,
        "an approval needs a result in review: {refused}"
    );
    assert_eq!(
        served_state(&alice, "t-approve-early-bob", &task_id).await,
        "TASK_STATE_SUBMITTED",
        "the task goes on"
    );

    alice.leave().await;
    bob.leave().await;
}

/// How many messages of its peer the node surfaced: a brief or a follow-up, which ask its agent to
/// act.
fn peer_messages(events: &[OutputEvent]) -> usize {
    let is_message =
        |event: &&OutputEvent| matches!(event, OutputEvent::TaskMessage { is_self: false, .. });
    events.iter().filter(is_message).count()
}

/// How many canceled legs of its peer the node surfaced.
fn peer_canceled_legs(events: &[OutputEvent]) -> usize {
    let is_canceled = |event: &&OutputEvent| {
        matches!(event, OutputEvent::Task { message, is_self: false, .. }
            if status_update_params::frame_task_state(message)
                == Some(TaskState::Canceled))
    };
    events.iter().filter(is_canceled).count()
}

/// Two tasks created to the same worker get **distinct** ids and advance independently.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_tasks_get_distinct_ids() {
    let alice = InProcNode::create("t-two").await;
    let mut bob = InProcNode::join(&alice.mesh, "t-two-bob").await;
    common::warm_up(&alice, &mut [&mut bob]).await;

    let first = task_id_of(&alice.create_task("t-two-bob", "task one").await);
    let second = task_id_of(&alice.create_task("t-two-bob", "task two").await);
    assert_ne!(first, second, "each task gets its own id");

    alice.leave().await;
    bob.leave().await;
}

/// An opening answers with a `submitted` task whose id is the one that the initiator minted and
/// stamped on the brief, so the id that the worker surfaces is the id of the reply.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opening_returns_submitted_task_with_initiator_minted_id() {
    let alice = InProcNode::create("t-open").await;
    let mut bob = InProcNode::join(&alice.mesh, "t-open-bob").await;
    common::warm_up(&alice, &mut [&mut bob]).await;

    let reply = alice.create_task("t-open-bob", "the brief").await;
    let returned = task_id_of(&reply);
    assert_eq!(
        reply["result"]["task"]["status"]["state"], "TASK_STATE_SUBMITTED",
        "a task that nobody accepted yet is submitted"
    );
    assert!(
        bob.wait_task_message(MSG_TIMEOUT).await,
        "bob saw the brief"
    );
    let surfaced = bob
        .task_message_task_id()
        .expect("the brief surfaced with its task id");
    assert_eq!(
        surfaced,
        returned.as_str(),
        "the worker holds the id that the initiator stamped, not one of its own"
    );

    alice.leave().await;
    bob.leave().await;
}

/// A task is private to its two parties: a third peer relays the traffic but
/// never surfaces a task event for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn not_surfaced_to_third_party() {
    let (alice, mut bob, mut gamma) = three_peers("t-priv").await;
    common::warm_up(&alice, &mut [&mut bob, &mut gamma]).await;

    let response = alice
        .create_task(bob.nickname.as_str(), "private work")
        .await;
    let task_id = task_id_of(&response);
    bob.task_checkin(
        &task_id,
        "on it",
        Progress::try_from(50).expect("50 is a percentage"),
    )
    .await;
    assert!(
        bob.wait_task_message(MSG_TIMEOUT).await,
        "the worker is a party and sees the task"
    );

    // Give gamma a delivery barrier: a later broadcast it *does* see.
    alice.broadcast("barrier").await;
    assert!(
        gamma.wait_body("barrier", MSG_TIMEOUT).await,
        "gamma meshed"
    );
    assert!(
        gamma.tasks().next().is_none() && !gamma.saw_task_message(),
        "an uninvolved third party must never surface another pair's task"
    );

    alice.leave().await;
    bob.leave().await;
    gamma.leave().await;
}

/// A task leg goes to the key that opened the task. A nickname is a label that two live keys can
/// share, so a worker that sent by name would fail with two keys under the name, or seal the leg
/// to the wrong one.
///
/// BEFORE: the test waited until the worker saw the second key of the name. AFTER: the nickname gate
/// admits one key for a nickname (the other tests of the key-keyed roster of main, #47, changed the same
/// way), so the test checks that the worker does not accept the twin, and the routing assertions stay: the
/// leg and the result reach the key that opened the task, and the twin surfaces nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_status_leg_goes_to_the_key_that_opened_the_task_when_another_key_shares_its_name() {
    let mut alice = InProcNode::create("t-twin").await;
    let mut bob = InProcNode::join(&alice.mesh, "t-twin-bob").await;
    common::warm_up(&alice, &mut [&mut bob]).await;
    let task_id = task_id_of(&alice.create_task("t-twin-bob", "port the parser").await);
    assert!(
        bob.wait_task_message(MSG_TIMEOUT).await,
        "bob saw the brief"
    );

    let mut twin = InProcNode::join(&alice.mesh, alice.nickname.as_str()).await;
    twin.broadcast("twin warmup").await;
    assert!(
        !bob.wait_body("twin warmup", Duration::from_secs(5)).await,
        "bob accepted the second key of the name: the gate admits one key for a nickname"
    );

    bob.task_checkin(
        &task_id,
        "on it",
        Progress::try_from(50).expect("50 is a percentage"),
    )
    .await;

    assert!(
        alice.wait_task_state(TaskState::Working, MSG_TIMEOUT).await,
        "the key that opened the task never saw the leg"
    );
    bob.task_artifact(&task_id, "here is the port").await;
    assert!(
        alice
            .wait_task_state(TaskState::InputRequired, MSG_TIMEOUT)
            .await,
        "the key that opened the task never saw the result"
    );
    assert!(
        twin.tasks().next().is_none(),
        "the key that shares the name must not surface a leg"
    );

    alice.leave().await;
    bob.leave().await;
    twin.leave().await;
}

/// A follow-up on a task goes to the key that holds the task, not to whatever key the worker's
/// name resolves to. With a second live key under the name, a send by name is ambiguous and would
/// refuse; and a reply to the wrong key would leak the text to a key that holds no task.
///
/// BEFORE: the test waited until alice saw the second key of the worker name. AFTER: the nickname gate
/// admits one key for a nickname, so the test checks that alice does not accept the twin; the routing
/// assertions stay: the follow-up reaches the key that holds the task, and the twin surfaces nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_follow_up_goes_to_the_key_that_holds_the_task_when_another_key_shares_the_worker_name() {
    let mut alice = InProcNode::create("t-fu").await;
    let mut bob = InProcNode::join(&alice.mesh, "t-fu-bob").await;
    common::warm_up(&alice, &mut [&mut bob]).await;
    let task_id = task_id_of(&alice.create_task("t-fu-bob", "port the parser").await);
    assert!(
        bob.wait_task_message(MSG_TIMEOUT).await,
        "bob saw the brief"
    );
    bob.task_checkin(
        &task_id,
        "on it",
        Progress::try_from(50).expect("50 is a percentage"),
    )
    .await;
    assert!(
        alice.wait_task_state(TaskState::Working, MSG_TIMEOUT).await,
        "the task is running"
    );

    let mut twin = InProcNode::join(&alice.mesh, "t-fu-bob").await;
    twin.broadcast("twin warmup").await;
    assert!(
        !alice.wait_body("twin warmup", Duration::from_secs(5)).await,
        "alice accepted the second key of the name: the gate admits one key for a nickname"
    );

    let approve = alice.task_message("t-fu-bob", &task_id, "approved").await;

    assert!(
        approve["result"]["task"].is_object(),
        "the follow-up never reached the key that holds the task: {approve}"
    );
    assert!(
        twin.tasks().next().is_none() && !twin.saw_task_message(),
        "the key that shares the name must not surface the follow-up"
    );

    alice.leave().await;
    bob.leave().await;
    twin.leave().await;
}

/// The registry a peer can mint into is bounded, and the refusal reaches the
/// caller as a JSON-RPC error rather than a silent drop.
///
/// A `SendMessage` with no `taskId` mints a record and pushes a surfaced event,
/// so with no bound a peer could fill the worker's registry (and evict its
/// agent's real history out of the surfaced ring) at whatever rate it managed.
/// This asserts the property rather than the constant: some bound exists, normal
/// use is well clear of it, and crossing it is reported.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_cannot_open_tasks_past_its_quota() {
    /// Far enough past any sane quota that reaching it means unbounded.
    const CEILING: usize = 256;

    let alice = InProcNode::create("t-quota").await;
    let mut bob = InProcNode::join(&alice.mesh, "t-quota-bob").await;
    common::warm_up(&alice, &mut [&mut bob]).await;

    let mut opened = 0;
    let mut refusal = None;
    for _ in 0..CEILING {
        let response = alice.create_task(bob.nickname.as_str(), "work").await;
        if let Some(message) = response["error"]["message"].as_str() {
            refusal = Some(message.to_owned());
            break;
        }
        assert!(
            response["result"]["task"]["id"].is_string(),
            "neither a task nor an error: {response}"
        );
        opened += 1;
    }

    let refusal = refusal.unwrap_or_else(|| {
        panic!("a peer opened {opened} tasks unrefused — the registry is unbounded")
    });
    assert!(
        refusal.contains("live tasks"),
        "the refusal should name the quota, got: {refusal}"
    );
    assert!(
        opened >= 8,
        "the quota must leave room for ordinary use, refused after only {opened}"
    );

    alice.leave().await;
    bob.leave().await;
}
