//! Integration tests for whom a working task waits on: its worker's user, or its initiator.

use std::time::Duration;

use agent_gossip::a2a::Waiting;
use agent_gossip::a2a::status_update_params::{self, Progress};
use agent_gossip::{CheckinNews, OutputEvent, TaskId, TaskState};
use agent_gossip_test_fixtures as common;
use common::{InProcNode, MSG_TIMEOUT, task_id_of};

async fn served_metadata(
    initiator: &InProcNode,
    worker: &str,
    task_id: &TaskId,
) -> serde_json::Value {
    let served = initiator
        .a2a_call(
            worker,
            "GetTask",
            serde_json::json!({ "id": task_id.as_str() }),
        )
        .await;
    served["result"]["metadata"].clone()
}

/// A worker that waits on its own user says so on a `working` check-in. The
/// worker's registry serves it as `mesh:waiting`, a check-in that repeats it
/// keeps it, and the next check-in without it clears it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_task_shows_the_wait_on_the_user_until_a_check_in_without_it() {
    let mut alice = InProcNode::create("t-wait").await;
    let mut bob = InProcNode::join(&alice.mesh, "t-wait-bob").await;
    common::warm_up(&alice, &mut [&mut bob]).await;

    let response = alice.create_task("t-wait-bob", "port the parser").await;
    let task_id = task_id_of(&response);
    assert!(
        bob.wait_task_message(MSG_TIMEOUT).await,
        "bob saw the brief"
    );

    bob.task_waiting(
        &task_id,
        (
            "asks its user which branch",
            Progress::try_from(50).expect("50 is a percentage"),
        ),
        Waiting::User,
    )
    .await;
    assert!(
        alice.wait_task_state(TaskState::Working, MSG_TIMEOUT).await,
        "initiator never saw the working leg"
    );
    let metadata = served_metadata(&alice, "t-wait-bob", &task_id).await;
    assert_eq!(metadata["mesh:waiting"], "user", "got: {metadata}");

    bob.task_waiting(
        &task_id,
        (
            "still waiting for the answer",
            Progress::try_from(50).expect("50 is a percentage"),
        ),
        Waiting::User,
    )
    .await;
    let repeated = served_metadata(&alice, "t-wait-bob", &task_id).await;
    assert_eq!(
        repeated["mesh:waiting"], "user",
        "a check-in that repeats the flag must keep it, got: {repeated}"
    );

    bob.task_checkin(
        &task_id,
        "back at it",
        Progress::try_from(50).expect("50 is a percentage"),
    )
    .await;
    let cleared = served_metadata(&alice, "t-wait-bob", &task_id).await;
    assert!(
        cleared.get("mesh:waiting").is_none(),
        "a check-in without the flag must clear it, got: {cleared}"
    );

    alice.leave().await;
    bob.leave().await;
}

/// A park is news to the initiator once: it stops the initiator's alarm by the worker's word
/// alone, so the check-in that parks the task reaches the initiator as news of a park, and a
/// check-in that restates it does not. The initiator's next leg clears the park, so the worker is
/// on the clock again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_park_is_news_once_and_the_initiators_next_leg_ends_it() {
    let mut alice = InProcNode::create("t-park").await;
    let mut bob = InProcNode::join(&alice.mesh, "t-park-bob").await;
    common::warm_up(&alice, &mut [&mut bob]).await;
    let task_id = task_id_of(&alice.create_task("t-park-bob", "review on request").await);
    assert!(
        bob.wait_task_message(MSG_TIMEOUT).await,
        "bob saw the brief"
    );
    let at = |percent: u8| Progress::try_from(percent).expect("the test passes a percentage");

    bob.task_waiting(&task_id, ("standing by", at(10)), Waiting::Initiator)
        .await;
    assert!(
        alice
            .wait_for(MSG_TIMEOUT, |events| parks(events) == 1)
            .await,
        "the check-in that parks the task is news of a park to the initiator"
    );
    let metadata = served_metadata(&alice, "t-park-bob", &task_id).await;
    assert_eq!(metadata["mesh:waiting"], "initiator", "got: {metadata}");

    bob.task_waiting(&task_id, ("still standing by", at(10)), Waiting::Initiator)
        .await;
    assert!(
        !alice
            .wait_for(Duration::from_secs(2), |events| parks(events) > 1)
            .await,
        "a check-in that restates the park is no news"
    );

    alice
        .task_message("t-park-bob", &task_id, "one more file to look at")
        .await;
    let cleared = served_metadata(&alice, "t-park-bob", &task_id).await;
    assert!(
        cleared.get("mesh:waiting").is_none(),
        "the initiator's leg ends the park on the worker, got: {cleared}"
    );

    alice.leave().await;
    bob.leave().await;
}

/// How many check-ins of the peer the node surfaced as news of a park.
fn parks(events: &[OutputEvent]) -> usize {
    let is_park = |event: &&OutputEvent| {
        matches!(event, OutputEvent::Task { message, is_self: false, checkin: CheckinNews::Parked, .. }
            if status_update_params::frame_task_state(message) == Some(TaskState::Working))
    };
    events.iter().filter(is_park).count()
}
