use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use arbitrary::Unstructured;
use habilis_network::test_node::TestIo;
use habilis_network::util::tuning::sweep_interval;
use habilis_network_property::Property;
use tokio::time::Instant;

use super::{
    Act, Event, Failure, INITIATOR, Verdict, Violation, WORKER, World, end_of, run, shorter,
};
use crate::a2a::TaskState;
use crate::a2a::tuning::TASK_KEEPALIVE_SECS;

fn harness() -> (tokio::runtime::Runtime, TestIo) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the OS gives a current-thread runtime");
    let io = runtime.block_on(async {
        let io = TestIo::bind().await;
        tokio::time::pause();
        io
    });
    (runtime, io)
}

fn run_fixed(list: &[Event]) -> World {
    let (runtime, io) = harness();
    let mut empty = Unstructured::new(&[]);
    let (world, _) = runtime
        .block_on(Box::pin(run(&io, Some(list), &mut empty, None)))
        .expect("no draw can fail where the events are given");
    world
}

// Fails when the 2 sides agree after this list: then delete the mark with it.
// The cancel PR removes the mark.
#[test]
fn a_cancel_crosses_an_end() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Agent(Act::Failed),
        Event::Agent(Act::Cancel),
    ]);
    assert_eq!(
        world.state(INITIATOR),
        Some(TaskState::Canceled),
        "the mark is for these 2 ends only"
    );
    assert_eq!(
        world.state(WORKER),
        Some(TaskState::Failed),
        "the mark is for these 2 ends only"
    );
    assert!(
        world.seen.contains_key("known: a_cancel_crosses_an_end"),
        "a list that misses its case proves nothing about the mark"
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

// Fails when the result reaches an agent or one of them is told: then delete the mark with it.
// Fails when the 2 sides agree after this list: then delete the mark with it.
// The cancel PR removes the mark.
#[test]
fn a_lost_cancel_meets_an_end() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Failed),
        Event::Agent(Act::Cancel),
        Event::Lose(1),
    ]);
    assert_eq!(
        world.state(INITIATOR),
        Some(TaskState::Canceled),
        "the mark is for these 2 ends only"
    );
    assert_eq!(
        world.state(WORKER),
        Some(TaskState::Failed),
        "the mark is for these 2 ends only"
    );
    assert!(
        world.seen.contains_key("known: a_lost_cancel_meets_an_end"),
        "a list that misses its case proves nothing about the mark"
    );
    assert!(
        !world.seen.contains_key("known: a_cancel_crosses_an_end"),
        "1 case explains the difference, not 2"
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

// The cancel PR removes the mark.
#[test]
fn a_lost_cancel_meets_content() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Agent(Act::Cancel),
        Event::Lose(1),
        Event::Agent(Act::Result),
    ]);
    assert_eq!(
        world.state(INITIATOR),
        Some(TaskState::Canceled),
        "the mark is for these 2 ends only"
    );
    assert!(
        world
            .seen
            .contains_key("known: a_lost_cancel_meets_content"),
        "a list that misses its case proves nothing about the mark"
    );
    assert!(
        !world.seen.contains_key("known: a_cancel_crosses_content"),
        "1 case explains the difference, not 2"
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

/// An approval of which I has no verdict, then the silence of one task timeout. `then` is what
/// becomes of the frame of the approval.
fn approval_then_silence(then: &[Event]) -> World {
    let mut list = vec![
        Event::Arrive(0),
        Event::Agent(Act::Result),
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Approve),
    ];
    list.extend_from_slice(then);
    list.extend([Event::Time(45), Event::Time(300), Event::Time(30)]);
    run_fixed(&list)
}

// The approved-task PR removes the mark.
#[test]
fn an_approved_task_meets_the_timeout_after_an_unconfirmed_approval_arrived() {
    let world = approval_then_silence(&[Event::Arrive(0), Event::Verdict(3, Verdict::Unconfirmed)]);
    assert_eq!(
        world.state(INITIATOR),
        Some(TaskState::Canceled),
        "the mark is for these 2 ends only"
    );
    assert_eq!(
        world.state(WORKER),
        Some(TaskState::Completed),
        "the mark is for these 2 ends only"
    );
    assert!(
        world
            .seen
            .contains_key("known: an_approved_task_meets_the_timeout"),
        "a list that misses its case proves nothing about the mark"
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

// The approved-task PR removes the mark.
#[test]
fn an_approved_task_meets_the_timeout() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Agent(Act::Result),
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Approve),
        Event::Time(300),
        Event::Time(30),
    ]);
    assert!(
        world
            .seen
            .contains_key("known: an_approved_task_meets_the_timeout"),
        "a list that misses its case proves nothing about the mark"
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

// The cancel PR removes the mark.
#[test]
fn a_cancel_follows_an_approval() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Agent(Act::Result),
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Approve),
        Event::Agent(Act::Cancel),
    ]);
    assert_eq!(
        world.state(INITIATOR),
        Some(TaskState::Canceled),
        "the mark is for these 2 ends only"
    );
    assert_eq!(
        world.state(WORKER),
        Some(TaskState::Completed),
        "the mark is for these 2 ends only"
    );
    assert!(
        world
            .seen
            .contains_key("known: a_cancel_follows_an_approval"),
        "a list that misses its case proves nothing about the mark"
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

// The cancel PR removes the mark.
fn timeout_cancel_crosses(act: Act, worker_leaves: bool) {
    let mut list = vec![
        Event::Arrive(0),
        Event::Agent(act),
        Event::Time(300),
        Event::Arrive(0),
        Event::Arrive(0),
    ];
    if worker_leaves {
        list.push(Event::Goodbye(WORKER));
    }
    let world = run_fixed(&list);
    assert_eq!(
        world.state(INITIATOR),
        Some(TaskState::Canceled),
        "the mark is for these 2 ends only"
    );
    assert_eq!(
        world.state(WORKER),
        end_of(act),
        "the mark is for these 2 ends only"
    );
    assert!(
        world
            .seen
            .contains_key("known: a_timeout_cancel_crosses_an_end"),
        "a list that misses its case proves nothing about the mark"
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

#[test]
fn a_timeout_cancel_crosses_an_end_completed() {
    timeout_cancel_crosses(Act::Completed, false);
}

#[test]
fn a_timeout_cancel_crosses_an_end_completed_and_w_leaves() {
    timeout_cancel_crosses(Act::Completed, true);
}

#[test]
fn a_timeout_cancel_crosses_an_end_failed() {
    timeout_cancel_crosses(Act::Failed, false);
}

#[test]
fn a_timeout_cancel_crosses_an_end_failed_and_w_leaves() {
    timeout_cancel_crosses(Act::Failed, true);
}

/// I asks for a change, then approves the old result, while W sends the next one.
fn follow_up_then_approval(then: &[Event]) -> World {
    let mut list = vec![
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Result),
        Event::Agent(Act::FollowUp),
        Event::Arrive(0),
        Event::Agent(Act::Approve),
        Event::Agent(Act::Result),
    ];
    list.extend_from_slice(then);
    run_fixed(&list)
}

#[test]
fn a_change_request_that_w_owes_a_result_for_keeps_the_sides_apart() {
    let world = follow_up_then_approval(&[]);
    assert_eq!(
        world.state(INITIATOR),
        Some(TaskState::InputRequired),
        "the mark is for these 2 ends only"
    );
    assert_eq!(
        world.state(WORKER),
        Some(TaskState::Working),
        "the mark is for these 2 ends only"
    );
    assert!(
        world.seen.contains_key("allowed: W owes a result"),
        "a list that misses its case proves nothing about the mark"
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

fn change_request_then(last: Act) -> World {
    let mut then = [Event::Arrive(0); 11];
    then[10] = Event::Agent(last);
    follow_up_then_approval(&then)
}

#[test]
fn the_next_result_after_a_change_request_joins_the_sides() {
    let world = change_request_then(Act::Result);
    assert_eq!(
        world.state(INITIATOR),
        Some(TaskState::InputRequired),
        "the mark is for these 2 ends only"
    );
    assert_eq!(
        world.state(WORKER),
        Some(TaskState::InputRequired),
        "the mark is for these 2 ends only"
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

#[test]
fn a_second_approval_of_the_old_result_is_refused_and_joins_the_sides() {
    let world = change_request_then(Act::Approve);
    assert_eq!(
        world.state(INITIATOR),
        Some(TaskState::Working),
        "the mark is for these 2 ends only"
    );
    assert_eq!(
        world.state(WORKER),
        Some(TaskState::Working),
        "the mark is for these 2 ends only"
    );
    assert!(
        world.members[INITIATOR]
            .log
            .iter()
            .any(|(_, line)| line.starts_with("error Approve")),
        "a refusal with no word would be a silent loss"
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

/// W sends content and then an end. `first` is the place of the frame that arrives first.
fn content_then_end(content: Act, end: Act, first: usize) {
    show(&[
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(content),
        Event::Agent(end),
        Event::Arrive(first),
        Event::Arrive(0),
    ]);
}

#[test]
#[ignore = "prints 1 list"]
fn overtake_result_then_cancel_overtaken() {
    content_then_end(Act::Result, Act::WorkerCancel, 1);
}

#[test]
#[ignore = "prints 1 list"]
fn overtake_result_then_cancel_in_order() {
    content_then_end(Act::Result, Act::WorkerCancel, 0);
}

#[test]
#[ignore = "prints 1 list"]
fn overtake_result_then_failed_overtaken() {
    content_then_end(Act::Result, Act::Failed, 1);
}

#[test]
#[ignore = "prints 1 list"]
fn overtake_result_then_failed_in_order() {
    content_then_end(Act::Result, Act::Failed, 0);
}

#[test]
#[ignore = "prints 1 list"]
fn overtake_result_then_completed_overtaken() {
    content_then_end(Act::Result, Act::Completed, 1);
}

#[test]
#[ignore = "prints 1 list"]
fn overtake_result_then_completed_in_order() {
    content_then_end(Act::Result, Act::Completed, 0);
}

#[test]
#[ignore = "prints 1 list"]
fn overtake_question_then_cancel_overtaken() {
    content_then_end(Act::Question, Act::WorkerCancel, 1);
}

#[test]
#[ignore = "prints 1 list"]
fn overtake_question_then_cancel_in_order() {
    content_then_end(Act::Question, Act::WorkerCancel, 0);
}

#[test]
#[ignore = "prints 1 list"]
fn overtake_question_then_failed_overtaken() {
    content_then_end(Act::Question, Act::Failed, 1);
}

#[test]
#[ignore = "prints 1 list"]
fn overtake_question_then_failed_in_order() {
    content_then_end(Act::Question, Act::Failed, 0);
}

#[test]
#[ignore = "prints 1 list"]
fn overtake_question_then_completed_overtaken() {
    content_then_end(Act::Question, Act::Completed, 1);
}

#[test]
#[ignore = "prints 1 list"]
fn overtake_question_then_completed_in_order() {
    content_then_end(Act::Question, Act::Completed, 0);
}

/// The proof for the excuse of a follow-up during an end: W refuses it, and I, still here, is told
/// of the end instead.
#[test]
fn a_follow_up_that_meets_an_end_on_its_way_is_refused_with_a_word() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::FollowUp),
        Event::Agent(Act::Failed),
        Event::Arrive(0),
        Event::Arrive(1),
        Event::Arrive(0),
    ]);
    assert!(
        world.members[INITIATOR]
            .log
            .iter()
            .any(|(_, line)| line.contains("task_gap")),
        "a refusal with no word would be a silent loss"
    );
}

/// The same for an approval that meets a cancel of W on its way.
#[test]
fn an_approval_that_meets_an_end_on_its_way_is_refused_with_a_word() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Agent(Act::Result),
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Approve),
        Event::Agent(Act::WorkerCancel),
        Event::Arrive(0),
        Event::Arrive(1),
        Event::Arrive(0),
    ]);
    for line in &world.trace {
        println!("{line}");
    }
    let log = &world.members[INITIATOR].log;
    assert!(
        log.iter()
            .any(|(_, line)| !line.starts_with("ok ") && line.contains("canceled")),
        "a gap of an approved task wakes no agent: the end itself must reach it"
    );
}

/// W takes the brief, its answer to the brief is lost, and its result arrives at I.
fn lost_answer_to_the_brief(then: &[Event]) {
    let mut list = vec![
        Event::Arrive(0),
        Event::Lose(0),
        Event::Agent(Act::Result),
        Event::Arrive(0),
        Event::Arrive(0),
    ];
    list.extend_from_slice(then);
    show(&list);
}

#[test]
#[ignore = "prints 1 list"]
fn open_lost_answer_to_the_brief_and_w_stays() {
    lost_answer_to_the_brief(&[Event::Time(121)]);
}

#[test]
#[ignore = "prints 1 list"]
fn open_lost_answer_to_the_brief_and_w_leaves() {
    lost_answer_to_the_brief(&[Event::Goodbye(WORKER), Event::Time(121)]);
}

// The cancel PR removes the mark.
#[test]
fn a_cancel_crosses_content() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Agent(Act::Cancel),
        Event::Agent(Act::Result),
    ]);
    assert_eq!(
        world.state(INITIATOR),
        Some(TaskState::Canceled),
        "the mark is for these 2 ends only"
    );
    assert_eq!(
        world.state(WORKER),
        Some(TaskState::Canceled),
        "the mark is for these 2 ends only"
    );
    assert!(
        world.seen.contains_key("known: a_cancel_crosses_content"),
        "a list that misses its case proves nothing about the mark"
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

/// Half of the count of a measured run: a change of the generator that stops an event fails here.
const FLOORS: [(&str, u32); 38] = [
    ("cross: Approve left before WorkerCancel", 8),
    ("cross: WorkerCancel left before Approve", 9),
    ("cross: FollowUp left before Result", 38),
    ("cross: Result left before FollowUp", 30),
    ("accepted Approve", 31),
    ("accepted Cancel", 21),
    ("accepted CheckIn", 1),
    ("accepted Completed", 5),
    ("accepted Failed", 5),
    ("accepted FollowUp", 172),
    ("accepted Question", 3),
    ("accepted Read", 40),
    ("accepted Rejected", 6),
    ("accepted Result", 48),
    ("accepted Waiting", 3),
    ("accepted WorkerCancel", 29),
    ("end: I Canceled", 90),
    ("end: I Completed", 7),
    ("end: I Failed", 5),
    ("end: I Rejected", 5),
    ("end: W Canceled", 58),
    ("end: W Completed", 7),
    ("end: W Failed", 4),
    ("end: W Rejected", 7),
    ("fate: arrives", 850),
    ("fate: lost", 56),
    ("fate: passes another", 42),
    ("verdict: Delivered", 790),
    ("verdict: NotDelivered", 42),
    ("verdict: Unconfirmed", 142),
    ("verdict after the frame arrived", 690),
    ("peer: goodbye", 14),
    ("peer: partition", 21),
    ("peer: sync", 39),
    ("list with a good network", 5),
    ("after the goodbye: a End arrives", 1),
    ("after the goodbye: a Question arrives", 1),
    ("after the goodbye: a Result arrives", 1),
];

#[test]
fn prop_two_members_agree_about_a_task() {
    let (runtime, io) = harness();
    let started = std::time::Instant::now();
    let mut seen = BTreeMap::new();
    let mut found: BTreeMap<String, (u32, Vec<Event>, usize)> = BTreeMap::new();
    let mut case = 0;
    let mut sizes = BTreeSet::new();
    Property::new(256).check(|input| {
        case += 1;
        let (world, list) = runtime.block_on(Box::pin(run(&io, None, input, Some(case))))?;
        sizes.insert(list.len());
        for (what, count) in &world.seen {
            *seen.entry(what.clone()).or_insert(0_u32) += count;
        }
        let signatures: BTreeSet<String> =
            world.violations.iter().map(Violation::signature).collect();
        for signature in signatures {
            let entry = found.entry(signature).or_insert((0, list.clone(), case));
            entry.0 += 1;
            if list.len() < entry.1.len() {
                entry.1 = list.clone();
                entry.2 = case;
            }
        }
        Ok(())
    });
    println!("256 lists in {:?}", started.elapsed());
    for (what, count) in &seen {
        println!("  {count:>5}  {what}");
    }
    let report: Vec<String> = found
        .iter()
        .map(|(signature, (count, _, number))| {
            format!("{count:>4} lists, case {number}: {signature}")
        })
        .collect();
    println!("violations: {}", report.len());
    for line in &report {
        println!("{line}");
    }
    for (signature, (_, list, number)) in found {
        let world = runtime.block_on(shorter(&io, list, &signature));
        println!("\n=== case {number}, {signature}");
        for line in &world.trace {
            println!("{line}");
        }
    }
    println!("whole run {:?}", started.elapsed());
    let count = |what: &str| seen.get(what).copied().unwrap_or(0);
    let missed: Vec<String> = FLOORS
        .iter()
        .filter(|(what, floor)| count(what) < *floor)
        .map(|(what, floor)| format!("{what}: {} < {floor}", count(what)))
        .collect();
    println!("floors missed: {missed:?}");
    assert!(report.is_empty(), "disagreements: {report:#?}");
    // The floors are the counts of the fixed seed: another seed can miss one by chance.
    if std::env::var_os("PROPERTY_SEED").is_none() {
        assert!(missed.is_empty(), "the generator lost an event: {missed:?}");
    }
}

/// W asks, then 1 more frame of W leaves. `arrives` is the place of that frame on the wire, so it
/// comes before the question; with no place, each frame arrives in order.
fn question_then(next: Event, arrives: Option<usize>) {
    let mut list = vec![Event::Arrive(0), Event::Agent(Act::Question), next];
    list.extend(arrives.map(Event::Arrive));
    show(&list);
}

#[test]
#[ignore = "prints 1 list"]
fn overtake_question_then_waiting_check_in_overtaken() {
    question_then(Event::Agent(Act::Waiting), Some(2));
}

#[test]
#[ignore = "prints 1 list"]
fn overtake_question_then_waiting_check_in_in_order() {
    question_then(Event::Agent(Act::Waiting), None);
}

#[test]
#[ignore = "prints 1 list"]
fn overtake_question_then_check_in_overtaken() {
    question_then(Event::Agent(Act::CheckIn), Some(2));
}

#[test]
#[ignore = "prints 1 list"]
fn overtake_question_then_check_in_in_order() {
    question_then(Event::Agent(Act::CheckIn), None);
}

#[test]
#[ignore = "prints 1 list"]
fn overtake_question_then_result_overtaken() {
    question_then(Event::Agent(Act::Result), Some(2));
}

#[test]
#[ignore = "prints 1 list"]
fn overtake_question_then_result_in_order() {
    question_then(Event::Agent(Act::Result), None);
}

/// Applies the event, lets each frame on the wire arrive, then prints what both sides hold and
/// what the agent of I hears since the last print.
async fn step_and_print(world: &mut World, event: Event, heard: &mut usize) {
    Box::pin(world.apply(event)).await;
    while !world.carried().is_empty() {
        Box::pin(world.apply(Event::Arrive(0))).await;
    }
    for line in world.trace.drain(..) {
        println!("{line}");
    }
    let states = [world.state(INITIATOR), world.state(WORKER)];
    println!("after {event:?}: I {:?}, W {:?}", states[0], states[1]);
    for (step, line) in &world.members[INITIATOR].log[*heard..] {
        println!("    I hears at {step}: {line}");
    }
    *heard = world.members[INITIATOR].log.len();
}

/// W asks and then only the beat of the daemon leaves. 70 s and 1 sync pass after the question
/// arrived, so 2 more beats and a sync have their chance to bring it to I.
/// Gives the number of times that the agent of I heard the question.
fn question_then_beat(beat_first: bool) -> usize {
    let (runtime, io) = harness();
    runtime.block_on(Box::pin(async {
        let mut world = World::new(&io).await;
        world.brief().await;
        let mut events = vec![
            Event::Arrive(0),
            Event::Agent(Act::Question),
            Event::Time(30),
        ];
        // the wire holds the answer to the brief, the question, then the 2 beats
        events.extend(beat_first.then_some(Event::Arrive(3)));
        let mut heard = 0;
        for event in events {
            Box::pin(world.apply(event)).await;
        }
        step_and_print(&mut world, Event::Arrive(1), &mut heard).await;
        for _ in 0..7 {
            step_and_print(&mut world, Event::Time(10), &mut heard).await;
        }
        step_and_print(&mut world, Event::Sync(WORKER), &mut heard).await;
        step_and_print(&mut world, Event::Time(10), &mut heard).await;
        let log = world.members[INITIATOR].log.iter();
        log.filter(|(_, line)| line.contains("content-2")).count()
    }))
}

#[test]
fn a_question_behind_the_beat_is_heard_1_time() {
    assert_eq!(
        question_then_beat(true),
        1,
        "the question is lost or heard twice"
    );
}

#[test]
fn a_question_ahead_of_the_beat_is_heard_1_time() {
    assert_eq!(
        question_then_beat(false),
        1,
        "the question is lost or heard twice"
    );
}

// Fails when I hears the question after these lists: then delete the mark with it.
#[test]
fn a_later_leg_overtakes_a_question() {
    for next in [Act::Result, Act::Question, Act::CheckIn, Act::Waiting] {
        let world = run_fixed(&[
            Event::Arrive(0),
            Event::Agent(Act::Question),
            Event::Agent(next),
            Event::Arrive(2),
        ]);
        let log = &world.members[INITIATOR].log;
        assert!(
            !log.iter().any(|(_, line)| line.contains("content-2")),
            "a question behind a {next:?} is heard now"
        );
        let known = "known: a_later_leg_overtakes_a_question";
        assert!(world.seen.contains_key(known), "no mark for {next:?}");
    }
}

#[test]
#[ignore = "prints 1 list"]
fn overtake_question_then_question_overtaken() {
    question_then(Event::Agent(Act::Question), Some(2));
}

#[test]
#[ignore = "prints 1 list"]
fn overtake_question_then_question_in_order() {
    question_then(Event::Agent(Act::Question), None);
}

/// A follow-up that crosses a rejection comes back to I as that end, so no doubt remains.
#[test]
fn a_follow_up_that_crosses_a_rejection_gives_i_the_end_state() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::FollowUp),
        Event::Agent(Act::Rejected),
        Event::Arrive(0),
        Event::Arrive(1),
        Event::Arrive(0),
    ]);
    let log = &world.members[INITIATOR].log;
    assert!(
        log.iter()
            .any(|(_, line)| line.contains("task_gap") && line.contains("rejected")),
        "I has no gap with the end state: {:#?}",
        world.trace
    );
}

/// An end waits for the verdict of the leg before it, and the agent of W hears the refusal.
#[test]
fn an_end_behind_an_unconfirmed_leg_is_refused_with_an_error() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Agent(Act::Question),
        Event::Agent(Act::CheckIn),
        Event::Agent(Act::Rejected),
    ]);
    let log = &world.members[WORKER].log;
    let refusal = "an earlier leg of this task is not confirmed yet";
    assert!(
        log.iter().any(|(_, line)| line.contains(refusal)),
        "the agent of W heard no error: {:#?}",
        world.trace
    );
}

// W asks and leaves before its answer to the brief reaches I: the call of the brief fails, and I
// drops the record although it heard the question.
// Fails when I keeps the record after this list: then delete the mark with it.
// The cancel PR removes the mark.
#[test]
fn a_late_answer_to_the_brief_drops_a_heard_task() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Agent(Act::Question),
        Event::Arrive(1),
        Event::Goodbye(WORKER),
    ]);
    assert_eq!(world.state(INITIATOR), None, "I holds the record now");
    let known = "known: a_lost_answer_drops_a_heard_task";
    assert!(world.seen.contains_key(known), "the list meets no mark");
}

/// Print 1 fixed list: `cargo test -p agent-gossip --lib <name> -- --ignored --nocapture`.
fn show(list: &[Event]) {
    let world = run_fixed(list);
    for line in &world.trace {
        println!("{line}");
    }
    let found: Vec<String> = world.violations.iter().map(Violation::signature).collect();
    println!("violations: {found:?}");
    println!("counted: {:?}", world.seen);
}

#[test]
#[ignore = "prints 1 list"]
fn list_57_a_failed_end_and_a_cancel() {
    show(&[
        Event::Arrive(0),
        Event::Agent(Act::Failed),
        Event::Agent(Act::Cancel),
    ]);
}

#[test]
#[ignore = "prints 1 list"]
fn list_83_a_cancel_and_a_completed_end() {
    show(&[
        Event::Arrive(0),
        Event::Agent(Act::Cancel),
        Event::Agent(Act::Completed),
    ]);
}

#[test]
#[ignore = "prints 1 list"]
fn list_185_a_rejected_end_and_a_cancel() {
    show(&[
        Event::Arrive(0),
        Event::Agent(Act::Rejected),
        Event::Agent(Act::Cancel),
    ]);
}

#[test]
#[ignore = "prints 1 list"]
fn list_70_a_question_and_a_cancel() {
    show(&[
        Event::Arrive(0),
        Event::Agent(Act::Question),
        Event::Agent(Act::Cancel),
    ]);
}

#[test]
#[ignore = "prints 1 list"]
fn list_211_a_cancel_and_a_result() {
    show(&[
        Event::Arrive(0),
        Event::Agent(Act::Cancel),
        Event::Agent(Act::Result),
    ]);
}

#[test]
#[ignore = "prints 1 list"]
fn order_approval_then_worker_cancel() {
    show(&[
        Event::Arrive(0),
        Event::Agent(Act::Result),
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Approve),
        Event::Agent(Act::WorkerCancel),
    ]);
}

#[test]
#[ignore = "prints 1 list"]
fn order_worker_cancel_then_approval() {
    show(&[
        Event::Arrive(0),
        Event::Agent(Act::Result),
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::WorkerCancel),
        Event::Agent(Act::Approve),
    ]);
}

#[test]
#[ignore = "prints 1 list"]
fn order_follow_up_then_result() {
    show(&[
        Event::Arrive(0),
        Event::Agent(Act::FollowUp),
        Event::Agent(Act::Result),
    ]);
}

#[test]
#[ignore = "prints 1 list"]
fn order_result_then_follow_up() {
    show(&[
        Event::Arrive(0),
        Event::Agent(Act::Result),
        Event::Agent(Act::FollowUp),
    ]);
}

// The lists with the goodbye first fail when the text reaches the agent of I: then delete the mark.
// The cancel PR removes the mark.
fn last_frame(act: Act, overtaken: bool) {
    let mut list = vec![Event::Arrive(0), Event::Arrive(0), Event::Agent(act)];
    if !overtaken {
        list.push(Event::Arrive(0));
    }
    list.push(Event::Goodbye(WORKER));
    let world = run_fixed(&list);
    let marker = world.contents.first().map(|content| content.marker.clone());
    let heard = marker.is_some_and(|marker| {
        let log = world.members[INITIATOR].log.iter();
        log.filter(|(_, line)| !line.starts_with("ok "))
            .any(|(_, line)| line.contains(&marker))
    });
    assert_eq!(heard, !overtaken, "{:#?}", world.trace);
    assert_eq!(
        world
            .seen
            .contains_key("known: a_goodbye_overtakes_the_last_frame"),
        overtaken,
        "a list that misses its case proves nothing about the mark"
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

#[test]
fn a_goodbye_overtakes_the_last_frame_completed() {
    last_frame(Act::Completed, true);
}

#[test]
fn a_last_frame_before_the_goodbye_completed() {
    last_frame(Act::Completed, false);
}

#[test]
fn a_goodbye_overtakes_the_last_frame_result() {
    last_frame(Act::Result, true);
}

#[test]
fn a_last_frame_before_the_goodbye_result() {
    last_frame(Act::Result, false);
}

#[test]
fn a_goodbye_overtakes_the_last_frame_failed() {
    last_frame(Act::Failed, true);
}

#[test]
fn a_last_frame_before_the_goodbye_failed() {
    last_frame(Act::Failed, false);
}

#[test]
fn a_goodbye_overtakes_the_last_frame_rejected() {
    last_frame(Act::Rejected, true);
}

#[test]
fn a_last_frame_before_the_goodbye_rejected() {
    last_frame(Act::Rejected, false);
}

#[test]
fn a_goodbye_overtakes_the_last_frame_question() {
    last_frame(Act::Question, true);
}

#[test]
fn a_last_frame_before_the_goodbye_question() {
    last_frame(Act::Question, false);
}

#[test]
fn a_goodbye_overtakes_the_last_frame_worker_cancel() {
    last_frame(Act::WorkerCancel, true);
}

#[test]
fn a_last_frame_before_the_goodbye_worker_cancel() {
    last_frame(Act::WorkerCancel, false);
}

/// The mirror of `last_frame`: the initiator sends its last frame and leaves. These lists print what
/// W holds and hears; they assert nothing yet.
// The lists with the goodbye first fail when the text reaches the agent of W: then delete the mark.
// The cancel PR removes the mark.
fn last_of_initiator(before: Option<Act>, act: Act, overtaken: bool, mark: &str) {
    let mut list = vec![Event::Arrive(0), Event::Arrive(0)];
    if let Some(before) = before {
        list.extend([Event::Agent(before), Event::Arrive(0), Event::Arrive(0)]);
    }
    list.push(Event::Agent(act));
    if !overtaken {
        list.push(Event::Arrive(0));
    }
    list.push(Event::Goodbye(INITIATOR));
    let world = run_fixed(&list);
    let sent = world
        .legs
        .iter()
        .find(|leg| leg.act == act)
        .expect("the brief leaves each act of this test open");
    let heard = world.members[WORKER].log.iter().any(|(_, line)| {
        if act == Act::Cancel {
            line.contains("\"body\":\"canceled\"")
        } else {
            line.contains(&sent.marker)
        }
    });
    assert_eq!(heard, !overtaken, "{:#?}", world.trace);
    assert_eq!(
        world.seen.contains_key(&format!("known: {mark}")),
        overtaken,
        "a list that misses its case proves nothing about the mark"
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

// The cancel PR removes the mark.
#[test]
fn a_goodbye_overtakes_an_approval() {
    last_of_initiator(
        Some(Act::Result),
        Act::Approve,
        true,
        "a_goodbye_overtakes_an_approval",
    );
}

#[test]
fn a_last_approval_before_the_goodbye() {
    last_of_initiator(
        Some(Act::Result),
        Act::Approve,
        false,
        "a_goodbye_overtakes_an_approval",
    );
}

#[test]
fn a_goodbye_overtakes_the_text_of_the_initiator_answer() {
    last_of_initiator(
        Some(Act::Question),
        Act::FollowUp,
        true,
        "a_goodbye_overtakes_the_text_of_the_initiator",
    );
}

#[test]
fn a_last_answer_before_the_goodbye() {
    last_of_initiator(
        Some(Act::Question),
        Act::FollowUp,
        false,
        "a_goodbye_overtakes_the_text_of_the_initiator",
    );
}

#[test]
fn a_goodbye_overtakes_the_text_of_the_initiator_change_request() {
    last_of_initiator(
        Some(Act::Result),
        Act::FollowUp,
        true,
        "a_goodbye_overtakes_the_text_of_the_initiator",
    );
}

#[test]
fn a_last_change_request_before_the_goodbye() {
    last_of_initiator(
        Some(Act::Result),
        Act::FollowUp,
        false,
        "a_goodbye_overtakes_the_text_of_the_initiator",
    );
}

#[test]
fn a_goodbye_overtakes_the_text_of_the_initiator_cancel() {
    last_of_initiator(
        None,
        Act::Cancel,
        true,
        "a_goodbye_overtakes_the_text_of_the_initiator",
    );
}

#[test]
fn a_last_cancel_before_the_goodbye() {
    last_of_initiator(
        None,
        Act::Cancel,
        false,
        "a_goodbye_overtakes_the_text_of_the_initiator",
    );
}

/// The cancel of I arrives at W before the brief, then W does `then`.
fn cancel_first(then: Option<Act>) {
    let mut list = vec![
        Event::Agent(Act::Cancel),
        Event::Arrive(1),
        Event::Arrive(0),
    ];
    list.extend(then.map(Event::Agent));
    show(&list);
}

#[test]
#[ignore = "prints 1 list"]
fn overtaken_brief_then_result() {
    cancel_first(Some(Act::Result));
}

#[test]
#[ignore = "prints 1 list"]
fn overtaken_brief_then_failed() {
    cancel_first(Some(Act::Failed));
}

#[test]
#[ignore = "prints 1 list"]
fn overtaken_brief_then_rejected() {
    cancel_first(Some(Act::Rejected));
}

#[test]
#[ignore = "prints 1 list"]
fn overtaken_brief_then_check_in() {
    cancel_first(Some(Act::CheckIn));
}

#[test]
#[ignore = "prints 1 list"]
fn overtaken_brief_then_completed() {
    cancel_first(Some(Act::Completed));
}

/// Print the state of W after each event: how long W keeps a task that I canceled.
fn states_of_w_after(list: &[Event]) {
    let (runtime, io) = harness();
    runtime.block_on(async {
        let mut world = World::new(&io).await;
        world.brief().await;
        for event in list {
            Box::pin(world.apply(*event)).await;
            println!("after {event:?}: W {:?}", world.state(WORKER));
        }
        for line in &world.trace {
            println!("{line}");
        }
    });
}

#[test]
#[ignore = "prints 1 list"]
fn overtaken_brief_then_nothing() {
    states_of_w_after(&[
        Event::Agent(Act::Cancel),
        Event::Arrive(1),
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Time(121),
    ]);
}

#[test]
#[ignore = "prints 1 list"]
fn overtaken_brief_then_nothing_and_the_answers_of_w_are_lost() {
    states_of_w_after(&[
        Event::Agent(Act::Cancel),
        Event::Arrive(1),
        Event::Arrive(0),
        Event::Lose(0),
        Event::Lose(0),
        Event::Lose(0),
        Event::Time(121),
        Event::Sync(INITIATOR),
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Time(300),
        Event::Sync(INITIATOR),
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Time(86_400),
    ]);
}

const CLOCK_STEP: u64 = 5;

/// Deliver each frame, except the first `losses` frames of I.
async fn deliver_all_but(world: &mut World, losses: &mut u32) {
    while let Some(index) = world.carried().first().copied() {
        if *losses > 0 && world.flight[index].from == INITIATOR {
            *losses -= 1;
            world.flight[index].bytes = None;
            world.flight[index].lost = true;
        } else {
            Box::pin(world.apply(Event::Arrive(0))).await;
        }
    }
}

/// From the brief at W to canceled at W, with no act of the agent of W and a cancel that arrived
/// before the brief. A repeat of the cancel is lost `losses` times.
fn silent_worker_is_canceled_after(mut losses: u32) -> Duration {
    let (runtime, io) = harness();
    runtime.block_on(async {
        let mut world = World::new(&io).await;
        world.brief().await;
        for event in [
            Event::Agent(Act::Cancel),
            Event::Arrive(1),
            Event::Arrive(0),
        ] {
            Box::pin(world.apply(event)).await;
        }
        let briefed = Instant::now();
        while world.state(WORKER) != Some(TaskState::Canceled) {
            deliver_all_but(&mut world, &mut losses).await;
            if world.state(WORKER) == Some(TaskState::Canceled) {
                break;
            }
            assert!(
                briefed.elapsed() < Duration::from_secs(600),
                "a worker that no beat reaches works for nothing"
            );
            Box::pin(world.apply(Event::Time(CLOCK_STEP))).await;
        }
        for line in &world.trace {
            println!("{line}");
        }
        println!("W canceled {:?} after the brief", briefed.elapsed());
        briefed.elapsed()
    })
}

/// A beat is due 1 keepalive after the last leg of W and goes out on a tick.
fn beats_and_a_tick(beats: u64) -> Duration {
    Duration::from_secs(beats * TASK_KEEPALIVE_SECS) + sweep_interval()
}

#[test]
fn a_silent_worker_is_canceled_within_1_beat() {
    let after = silent_worker_is_canceled_after(0);
    assert!(
        after <= beats_and_a_tick(1),
        "the repeat of the cancel is late: {after:?}"
    );
}

#[test]
fn a_silent_worker_is_canceled_within_2_beats_when_1_repeat_is_lost() {
    let after = silent_worker_is_canceled_after(1);
    assert!(
        after <= beats_and_a_tick(2),
        "the repeat of the cancel is late: {after:?}"
    );
}

/// The proof for the excuse of a follow-up that comes before the brief: I, still here, is told.
#[test]
fn a_follow_up_that_overtakes_the_brief_is_refused_with_a_word() {
    let world = run_fixed(&[
        Event::Agent(Act::FollowUp),
        Event::Arrive(1),
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Arrive(0),
    ]);
    for line in &world.trace {
        println!("{line}");
    }
    assert!(
        world.members[INITIATOR]
            .log
            .iter()
            .any(|(_, line)| line.starts_with("error FollowUp")),
        "a refusal with no word would be a silent loss"
    );
}

/// A content of W that its own end overtakes: I never hears it.
fn content_behind_an_end(content: Act, end: Act, mark: &str) {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(content),
        Event::Agent(end),
        Event::Arrive(1),
        Event::Arrive(0),
    ]);
    let log = &world.members[INITIATOR].log;
    assert!(
        !log.iter().any(|(_, line)| line.contains("content-3")),
        "a {content:?} behind the end is heard now"
    );
    assert!(
        world.seen.contains_key(&format!("known: {mark}")),
        "a list that misses its case proves nothing about the mark"
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

// Fails when I hears the result after this list: then delete the mark with it.
// The cancel PR removes it.
#[test]
fn an_end_of_the_worker_overtakes_its_result() {
    content_behind_an_end(
        Act::Result,
        Act::WorkerCancel,
        "an_end_of_the_worker_overtakes_its_result",
    );
}

// Fails when I hears the question after this list: then delete the mark with it.
// The late-question PR removes it.
#[test]
fn an_end_of_the_worker_overtakes_its_question() {
    content_behind_an_end(
        Act::Question,
        Act::Failed,
        "an_end_of_the_worker_overtakes_its_question",
    );
}

// Fails when I hears the result after this list: then delete the mark with it.
// The cancel PR removes it.
#[test]
fn a_cancel_overtakes_the_brief() {
    let world = run_fixed(&[
        Event::Agent(Act::Cancel),
        Event::Arrive(1),
        Event::Arrive(0),
        Event::Agent(Act::Result),
    ]);
    assert_eq!(
        world.state(INITIATOR),
        Some(TaskState::Canceled),
        "the mark is for a canceled task"
    );
    assert!(
        world
            .seen
            .contains_key("known: a_cancel_overtakes_the_brief"),
        "a list that misses its case proves nothing about the mark"
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

// Fails when I hears the question after this list: then delete the mark with it.
// No repair removes it.
#[test]
fn a_question_arrives_after_the_record_is_reaped() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Question),
        Event::Agent(Act::Failed),
        Event::Arrive(1),
        // W must not see its question fail: a content that failed for its sender is not judged.
        Event::Verdict(2, Verdict::Delivered),
        Event::Verdict(2, Verdict::Delivered),
        Event::Time(86_400),
        Event::Arrive(0),
    ]);
    let log = &world.members[INITIATOR].log;
    assert!(
        !log.iter().any(|(_, line)| line.contains("content-3")),
        "a question behind the reaped record is heard now"
    );
    let known = "known: a_question_arrives_after_the_record_is_reaped";
    assert!(
        world.seen.contains_key(known),
        "a list that misses its case proves nothing about the mark"
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

// Fails when W hears the first follow-up after this list: then delete the mark with it.
// The late-question PR removes it.
#[test]
fn a_later_follow_up_overtakes_a_follow_up() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::FollowUp),
        Event::Agent(Act::FollowUp),
        Event::Arrive(1),
        Event::Arrive(0),
    ]);
    let heard = |side: usize, wanted: &str| {
        let log = &world.members[side].log;
        log.iter().any(|(_, line)| line.contains(wanted))
    };
    assert!(
        !heard(WORKER, "content-3"),
        "the first follow-up is heard now"
    );
    assert!(
        !heard(INITIATOR, "error FollowUp"),
        "I is told now: {:#?}",
        world.trace
    );
    let known = "known: a_later_follow_up_overtakes_a_follow_up";
    assert!(
        world.seen.contains_key(known),
        "a list that misses its case proves nothing about the mark"
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

// Fails when I hears the end after this list: then delete the mark with it.
// The cancel PR removes the mark.
#[test]
fn a_cancel_crosses_an_end_and_both_hold_canceled() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Cancel),
        Event::Agent(Act::Failed),
        Event::Arrive(0),
    ]);
    assert_eq!(
        world.state(WORKER),
        Some(TaskState::Canceled),
        "the mark is for this end of W"
    );
    assert!(
        world.seen.contains_key("known: a_cancel_crosses_an_end"),
        "a list that misses its case proves nothing about the mark"
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

#[test]
fn rule_a_content_that_arrived_is_not_excused_by_a_doubt() {
    let mut world = run_fixed(&[
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Result),
        Event::Arrive(0),
    ]);
    let marker = world.contents[0].marker.clone();
    let log = &mut world.members[INITIATOR].log;
    log.retain(|(_, line)| !line.contains(&marker));
    log.push((0, "task_gap \"review\":true".to_owned()));
    world.judge(true);
    assert!(
        world.violations.iter().any(|found| found.rule == 2),
        "{:?}",
        world.violations
    );
}

#[test]
fn rule_two_ends_that_arrived_are_not_excused_by_a_doubt() {
    let mut world = run_fixed(&[
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Failed),
        Event::Arrive(0),
    ]);
    world.members[INITIATOR]
        .log
        .push((0, "task_gap".to_owned()));
    world.diverged_at = 0;
    let states = [Some(TaskState::Completed), Some(TaskState::Failed)];
    assert!(
        !world.someone_behind_was_told(states),
        "the failed end arrived"
    );
}

#[test]
fn rule_a_timeout_cancel_crosses_only_an_end_that_left_before_it_arrived() {
    let mut world = run_fixed(&[
        Event::Arrive(0),
        Event::Agent(Act::Failed),
        Event::Time(300),
        Event::Arrive(0),
        Event::Arrive(0),
    ]);
    let states = [world.state(INITIATOR), world.state(WORKER)];
    let mark = Some("a_timeout_cancel_crosses_an_end");
    assert_eq!(world.known_end_of_i(states), mark, "the 2 frames crossed");
    world.timeout_cancel_at = Some(0);
    assert_eq!(
        world.known_end_of_i(states),
        None,
        "W ended after the cancel arrived"
    );
}

#[test]
fn rule_a_cancel_before_the_brief_excuses_no_open_worker_that_was_heard() {
    let world = run_fixed(&[
        Event::Agent(Act::Cancel),
        Event::Arrive(1),
        Event::Arrive(0),
        Event::Agent(Act::Result),
    ]);
    let states = |worker| [Some(TaskState::Canceled), Some(worker)];
    assert!(
        world.cancel_overtook_the_brief(states(TaskState::Failed)),
        "W ended"
    );
    assert!(
        !world.cancel_overtook_the_brief(states(TaskState::Working)),
        "a result of W arrived after the cancel"
    );
}

#[test]
fn rule_a_crossing_explains_only_the_end_that_w_holds() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Agent(Act::Failed),
        Event::Agent(Act::Cancel),
    ]);
    let states = |worker| [Some(TaskState::Canceled), Some(worker)];
    assert!(
        world.crossing_explains(states(TaskState::Failed)),
        "they crossed"
    );
    assert!(
        !world.crossing_explains(states(TaskState::Rejected)),
        "no rejected end crossed"
    );
}

#[test]
fn rule_a_beat_of_w_proves_that_i_must_hold_the_record() {
    let mut world = run_fixed(&[
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::CheckIn),
        Event::Arrive(0),
    ]);
    for content in &mut world.contents {
        content.marker = "not heard".to_owned();
    }
    let states = [None, Some(TaskState::Working)];
    assert!(
        world.judge_dropped(states, &mut BTreeSet::new()),
        "only a beat of W arrived, and it proves the brief"
    );
}

/// 1 list of 1 mark: it must meet the mark, and nothing else may be wrong.
fn meets(mark: &str, list: &[Event]) -> World {
    let world = run_fixed(list);
    assert!(
        world.seen.contains_key(&format!("known: {mark}")),
        "a list that misses its case proves nothing about the mark: {:#?} {:#?}",
        world.trace,
        world.members[INITIATOR].log
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
    world
}

// Fails when the sides agree after this list: then delete the mark with it.
// The cancel PR removes the mark for an end that is lost or that comes after I reaped the record.
#[test]
fn a_cancel_meets_a_lost_end() {
    let world = meets(
        "a_cancel_meets_a_lost_end",
        &[
            Event::Arrive(0),
            Event::Arrive(0),
            Event::Agent(Act::Completed),
            Event::Lose(0),
            Event::Agent(Act::Cancel),
        ],
    );
    assert_eq!(
        world.state(WORKER),
        Some(TaskState::Completed),
        "the mark is for 2 different ends"
    );
}

// Fails when I hears the result after this list: then delete the mark with it.
// The cancel PR removes the mark for a result, an end and a question, until I reaps the record.
#[test]
fn a_content_of_w_arrives_after_the_timeout_of_i() {
    meets(
        "a_content_of_w_arrives_after_the_timeout_of_i",
        &[
            Event::Arrive(0),
            Event::Arrive(0),
            Event::Agent(Act::Result),
            Event::Verdict(2, Verdict::Delivered),
            Event::Time(300),
        ],
    );
}

// Fails when I hears the result after this list: then delete the mark with it.
// The cancel PR removes the mark: the answer shows the task canceled at I.
#[test]
fn an_answer_of_w_overtakes_its_result() {
    meets(
        "an_answer_of_w_overtakes_its_result",
        &[
            Event::Arrive(0),
            Event::Arrive(0),
            Event::Agent(Act::Result),
            Event::Agent(Act::WorkerCancel),
            Event::Verdict(3, Verdict::Delivered),
            Event::Agent(Act::FollowUp),
            Event::Arrive(2),
            Event::Arrive(2),
            Event::Arrive(0),
        ],
    );
}

// Fails when W hears the follow-up after this list: then delete the mark with it.
// Quiet by design: no repair removes the mark.
#[test]
fn a_late_follow_up_meets_an_ended_task() {
    meets(
        "a_late_follow_up_meets_an_ended_task",
        &[
            Event::Arrive(0),
            Event::Arrive(0),
            // the end waits behind this result, which has no verdict
            Event::Agent(Act::Result),
            Event::Agent(Act::FollowUp),
            Event::Agent(Act::WorkerCancel),
            Event::Verdict(4, Verdict::Delivered),
            Event::Arrive(1),
        ],
    );
}

#[test]
fn an_approval_behind_a_question_is_refused_with_a_word() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Result),
        // a change request crosses the result, so W may ask while I reviews the old result
        Event::Agent(Act::FollowUp),
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Question),
        Event::Agent(Act::Approve),
        Event::Arrive(2),
    ]);
    assert!(
        world.members[INITIATOR]
            .log
            .iter()
            .any(|(_, line)| line.starts_with("error Approve")),
        "a refusal with no word would be a silent loss: {:#?} {:#?}",
        world.trace,
        world.members[INITIATOR].log
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

#[test]
fn rule_an_end_that_arrived_at_an_open_side_is_not_excused_by_a_doubt() {
    let mut world = run_fixed(&[
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Failed),
        Event::Arrive(0),
    ]);
    world.members[INITIATOR]
        .log
        .push((0, "task_gap".to_owned()));
    world.diverged_at = 0;
    let states = [Some(TaskState::Working), Some(TaskState::Failed)];
    assert!(
        !world.someone_behind_was_told(states),
        "the open I holds the frame of the end, so it has no excuse"
    );
}

#[test]
fn rule_an_approval_that_did_not_complete_the_task_is_no_approved_task() {
    let mut world = approval_then_silence(&[]);
    world.timeout_cancel_at = None;
    let states = [Some(TaskState::Canceled), Some(TaskState::Failed)];
    assert_eq!(
        world.known_end_of_i(states),
        Some("a_timeout_cancel_crosses_an_end"),
        "W does not hold the completed end of an approval"
    );
}

/// A result of W that arrived, whose line I does not hold.
fn result_that_i_lost() -> World {
    let mut world = run_fixed(&[
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Result),
        Event::Arrive(0),
    ]);
    let marker = world.contents[0].marker.clone();
    world.members[INITIATOR]
        .log
        .retain(|(_, line)| !line.contains(&marker));
    world
}

/// Make the list end as if the frame of `act` never reached `side`.
fn never_arrived(world: &mut World, side: usize, act: Act) {
    let leg = world.legs.iter().position(|leg| leg.act == act);
    let leg = &mut world.legs[leg.expect("the list sends this act")];
    leg.arrived = None;
    leg.failed = None;
    let marker = leg.marker.clone();
    world.members[side]
        .log
        .retain(|(_, line)| !line.contains(&marker));
    world.violations.clear();
}

fn breaks(world: &World, rule: u8) -> bool {
    world.violations.iter().any(|found| found.rule == rule)
}

#[test]
fn rule_a_refused_content_that_arrived_is_judged() {
    let mut world = result_that_i_lost();
    world.contents[0].refused = true;
    world.judge(true);
    assert!(breaks(&world, 2), "{:?}", world.violations);
}

#[test]
fn rule_a_doubt_from_earlier_in_the_run_excuses_no_content() {
    let mut world = result_that_i_lost();
    never_arrived(&mut world, INITIATOR, Act::Result);
    world.members[INITIATOR]
        .log
        .push((0, "an earlier leg is not confirmed".to_owned()));
    world.judge(true);
    assert!(breaks(&world, 2), "{:?}", world.violations);
}

/// A follow-up of I that is lost, while the log of I holds the failure of another one.
#[test]
fn rule_a_failed_send_excuses_only_its_own_follow_up() {
    let mut world = run_fixed(&[
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::FollowUp),
    ]);
    never_arrived(&mut world, WORKER, Act::FollowUp);
    world.members[INITIATOR]
        .log
        .push((0, "error FollowUp of the brief, not confirmed".to_owned()));
    world.judge(true);
    assert!(breaks(&world, 2), "{:?}", world.violations);
}

#[test]
fn rule_a_refused_text_needs_a_word_to_the_initiator() {
    let mut world = run_fixed(&[
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::FollowUp),
    ]);
    never_arrived(&mut world, WORKER, Act::FollowUp);
    world.legs[0].arrived = Some(world.order);
    world.legs[0].refusable = true;
    world.judge(true);
    assert!(breaks(&world, 2), "{:?}", world.violations);
}

#[test]
fn rule_a_result_whose_send_failed_makes_no_approval_stale() {
    let mut world = run_fixed(&[
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Result),
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Approve),
        Event::Agent(Act::Result),
    ]);
    let approval = world.legs.iter().position(|leg| leg.act == Act::Approve);
    let approval = approval.expect("the list holds an approval of I");
    let newer = world.legs.len() - 1;
    world.legs[newer].left = world.legs[approval].left + 1;
    world.legs[newer].arrived = None;
    world.legs[newer].failed = Some(Failure::NotConfirmed);
    assert!(!world.refuses(approval), "W holds no newer result");
}

#[test]
fn rule_a_cancel_follows_only_an_approval_that_reached_w() {
    let mut world = run_fixed(&[
        Event::Arrive(0),
        Event::Agent(Act::Result),
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Approve),
        Event::Agent(Act::Cancel),
    ]);
    let states = [Some(TaskState::Canceled), Some(TaskState::Completed)];
    for leg in &mut world.legs {
        if leg.act == Act::Approve {
            leg.arrived = None;
        }
    }
    assert_eq!(
        world.known_end_of_i(states),
        None,
        "W never had the approval"
    );
}

#[test]
fn rule_a_lost_content_needs_a_word_when_i_has_no_record() {
    let mut world = result_that_i_lost();
    never_arrived(&mut world, INITIATOR, Act::Result);
    let id = world.task.clone().expect("the brief opens the task");
    world.members[INITIATOR].app.tasks.remove(&id);
    world.judge(true);
    assert!(breaks(&world, 2), "{:?}", world.violations);
}

#[test]
fn rule_a_timeout_that_comes_too_early_is_no_known_case() {
    let (runtime, io) = harness();
    let mut world = runtime.block_on(Box::pin(World::new(&io)));
    runtime.block_on(async {
        world.approved_since[INITIATOR] = Some(Instant::now());
        world.judge_timeout_of_an_approval(INITIATOR);
    });
    assert!(breaks(&world, 5), "{:?}", world.violations);
}

#[test]
fn rule_a_brief_that_got_no_answer_is_a_word_to_the_initiator() {
    let world = run_fixed(&[Event::Lose(0)]);
    assert!(world.brief_failed, "{:#?}", world.trace);
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

#[test]
fn rule_an_approval_of_a_result_with_no_verdict_is_not_refused() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Agent(Act::Result),
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Approve),
        Event::Arrive(0),
        Event::Agent(Act::Cancel),
    ]);
    let approval = world.legs.iter().find(|leg| leg.act == Act::Approve);
    assert!(
        approval.is_some_and(|leg| leg.arrived.is_some() && !leg.refusable),
        "{:#?}",
        world.trace
    );
}

// Fails when the 2 sides agree after this list: then delete the mark with it.
// The cancel PR removes the mark.
#[test]
fn a_rejection_meets_a_result_with_no_verdict() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Agent(Act::FollowUp),
        Event::Agent(Act::Result),
        Event::Arrive(1),
        Event::Agent(Act::Rejected),
        // The word and then the rejection reach I before the answer to the follow-up.
        Event::Arrive(1),
        Event::Arrive(2),
        Event::Time(300),
    ]);
    assert_eq!(
        (world.state(INITIATOR), world.state(WORKER)),
        (Some(TaskState::Canceled), Some(TaskState::Rejected)),
        "the mark is for these 2 ends only: {:#?}",
        world.trace
    );
    assert!(
        world
            .seen
            .contains_key("known: a_rejection_meets_a_word_with_no_verdict"),
        "a list that misses its case proves nothing about the mark"
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

// Fails when the 2 sides agree after this list: then delete the mark with it.
// The cancel PR removes the mark.
#[test]
fn a_rejection_meets_a_question_with_no_verdict() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Agent(Act::FollowUp),
        Event::Agent(Act::Question),
        Event::Arrive(1),
        Event::Agent(Act::Rejected),
        // The word and then the rejection reach I before the answer to the follow-up.
        Event::Arrive(1),
        Event::Arrive(2),
        Event::Time(300),
    ]);
    assert_eq!(
        (world.state(INITIATOR), world.state(WORKER)),
        (Some(TaskState::Canceled), Some(TaskState::Rejected)),
        "the mark is for these 2 ends only: {:#?}",
        world.trace
    );
    assert!(
        world
            .seen
            .contains_key("known: a_rejection_meets_a_word_with_no_verdict"),
        "a list that misses its case proves nothing about the mark"
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

#[test]
fn rule_an_approval_of_a_result_that_a_follow_up_took_is_refused() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::FollowUp),
        Event::Agent(Act::Result),
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Approve),
        Event::Arrive(1),
    ]);
    let approval = world.legs.iter().find(|leg| leg.act == Act::Approve);
    assert!(
        approval.is_some_and(|leg| leg.arrived.is_some() && leg.refusable),
        "{:#?}",
        world.trace
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

#[test]
fn rule_an_approval_that_meets_an_end_of_w_is_refused() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Result),
        Event::Arrive(0),
        Event::Agent(Act::Approve),
        Event::Agent(Act::WorkerCancel),
        // The record of W does not hold the end yet, but the product keeps it.
        Event::Verdict(4, Verdict::Unconfirmed),
        Event::Arrive(0),
    ]);
    let approval = world.legs.iter().find(|leg| leg.act == Act::Approve);
    assert!(
        approval.is_some_and(|leg| leg.arrived.is_some() && leg.refusable),
        "{:#?}",
        world.trace
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}

#[test]
fn rule_an_end_that_was_not_delivered_makes_no_approval_stale() {
    let world = run_fixed(&[
        Event::Arrive(0),
        Event::Arrive(0),
        Event::Agent(Act::Result),
        Event::Arrive(0),
        Event::Agent(Act::Approve),
        Event::Agent(Act::WorkerCancel),
        Event::Verdict(4, Verdict::NotDelivered),
        Event::Arrive(0),
    ]);
    let approval = world.legs.iter().find(|leg| leg.act == Act::Approve);
    assert!(
        approval.is_some_and(|leg| leg.arrived.is_some() && !leg.refusable),
        "{:#?}",
        world.trace
    );
    assert!(world.violations.is_empty(), "{:?}", world.violations);
}
