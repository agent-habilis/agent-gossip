use crate::a2a::Waiting;
use crate::a2a::task_phase::{PhaseLeg, ReachablePhases, TaskEnd, TaskPhase, WorkWait};
use crate::a2a::task_record::TaskRole;

fn any_end() -> TaskEnd {
    match kani::any::<u8>() {
        0 => TaskEnd::Completed,
        1 => TaskEnd::Failed,
        2 => TaskEnd::Rejected,
        _ => TaskEnd::Canceled,
    }
}

fn any_phase() -> TaskPhase {
    match kani::any::<u8>() {
        0 => TaskPhase::Offered,
        1 => TaskPhase::Working(WorkWait::Free),
        2 => TaskPhase::Working(WorkWait::OnUser),
        3 => TaskPhase::Parked,
        4 => TaskPhase::Asked,
        5 => TaskPhase::InReview,
        6 => TaskPhase::Approved,
        _ => TaskPhase::Ended(any_end()),
    }
}

fn any_leg() -> PhaseLeg {
    match kani::any::<u8>() {
        0 => PhaseLeg::Checkin(Waiting::Nobody),
        1 => PhaseLeg::Checkin(Waiting::User),
        2 => PhaseLeg::Checkin(Waiting::Initiator),
        3 => PhaseLeg::Question,
        4 => PhaseLeg::Result,
        5 => PhaseLeg::End(any_end()),
        6 => PhaseLeg::Message,
        7 => PhaseLeg::Touch,
        _ => PhaseLeg::Unsent,
    }
}

fn any_role() -> TaskRole {
    if kani::any() {
        TaskRole::Initiator
    } else {
        TaskRole::Receiver
    }
}

/// Every move of the machine, whatever the event.
fn any_move(before: TaskPhase) -> TaskPhase {
    let by_leg = before.after(any_leg(), any_role()).unwrap_or(before);
    let by_snapshot = before.after_lost_legs(any_phase()).unwrap_or(before);
    match kani::any::<u8>() {
        0 => by_leg,
        1 => by_snapshot,
        2 => before.after_answer(any_phase()),
        3 => before.approve(),
        4 => before.end(any_end()),
        _ => before.withdraw_approval(),
    }
}

/// An ended record is frozen, and no move leads back to an offer.
#[kani::proof]
fn no_move_reopens_a_task() {
    let before = any_phase();
    let after = any_move(before);
    kani::cover!(after.is_ended() && !before.is_ended(), "a task ends");
    kani::cover!(
        before == TaskPhase::Offered && after != before,
        "a task starts"
    );
    if before.is_ended() {
        assert!(
            after == before,
            "a late leg would change the end that the user saw"
        );
    }
    if after == TaskPhase::Offered {
        assert!(
            before == TaskPhase::Offered,
            "the alarm would say that nobody took up a task that is at work"
        );
    }
}

/// Only the worker says how its task ended. The one end of the initiator is a cancel.
#[kani::proof]
fn the_initiator_ends_a_task_only_with_a_cancel() {
    let before = any_phase();
    kani::assume(!before.is_ended());
    if let Some(TaskPhase::Ended(end)) = before.after(any_leg(), TaskRole::Initiator) {
        kani::cover!(true, "the initiator cancels");
        assert!(
            end == TaskEnd::Canceled,
            "the initiator claims a result of the worker"
        );
    }
}

/// Any set of phases that holds `real` and its own projection.
fn any_reachable(real: TaskPhase) -> ReachablePhases {
    let mut reachable = ReachablePhases {
        projected: any_phase(),
        possible: kani::any(),
    };
    reachable.add(real);
    reachable.add(reachable.projected);
    reachable
}

/// 1 step from any set that holds the phase of the record, so the queue can have any length.
#[kani::proof]
#[kani::unwind(12)]
fn an_admitted_leg_is_taken_from_each_reachable_phase() {
    let real = any_phase();
    assert!(
        TaskPhase::ALL[real.place()] == real,
        "2 phases would share a place in the set"
    );
    assert!(
        ReachablePhases::of(real).holds(real),
        "a task with no queued leg is in the phase of its record"
    );
    let reachable = any_reachable(real);
    let leg = any_leg();
    let taken = real.after(leg, TaskRole::Receiver);
    if reachable.worker_refusal(leg).is_none() {
        kani::cover!(
            taken == Some(TaskPhase::Ended(TaskEnd::Rejected)),
            "a rejection goes out"
        );
        assert!(
            taken.is_some(),
            "the agent hears that a leg arrived, and the record refuses it"
        );
    }
    let wider = reachable.with_queued(leg, TaskRole::Receiver);
    assert!(wider.holds(real), "the queued leg can be lost");
    assert!(
        wider.holds(wider.projected),
        "the next step starts from a set that holds its projection"
    );
    if let Some(next) = taken {
        assert!(wider.holds(next), "the queued leg can arrive");
    }
}

/// The phase after a leg of the worker does not depend on the one before it, except for a message
/// or a touch, which keep the phase. So a proof of the crossing needs 1 phase and not a queue.
#[kani::proof]
fn a_leg_of_the_worker_leads_to_1_phase() {
    let (phase, other) = (any_phase(), any_phase());
    let leg = any_leg();
    kani::assume(!matches!(leg, PhaseLeg::Message | PhaseLeg::Touch));
    let next = phase.after(leg, TaskRole::Receiver);
    let other_next = other.after(leg, TaskRole::Receiver);
    if next.is_some() && other_next.is_some() {
        kani::cover!(phase != other, "2 phases take the leg");
        assert!(
            next == other_next,
            "the legs behind it would depend on a phase that the queue forgot"
        );
    }
}

/// A status or a result of the worker brings it into review, or keeps it there, only as a result.
/// So the seq that its record applied last is that of its last result, and a snapshot in review
/// tells the initiator which result it misses.
#[kani::proof]
fn only_a_result_leaves_the_worker_in_review() {
    let real = any_phase();
    let leg = any_leg();
    // A message of the worker has no seq of a status, and a beat repeats one.
    kani::assume(!matches!(leg, PhaseLeg::Message | PhaseLeg::Touch));
    if real.after(leg, TaskRole::Receiver) == Some(TaskPhase::InReview) {
        kani::cover!(
            real == TaskPhase::InReview,
            "a new result replaces the one in review"
        );
        assert!(
            leg == PhaseLeg::Result,
            "the initiator would wait for a result under the seq of another leg"
        );
    }
}

/// A move of the initiator that crosses a queued leg does not make it illegal.
#[kani::proof]
fn a_leg_of_the_initiator_keeps_a_queued_leg_legal() {
    let before = any_phase();
    let leg = any_leg();
    kani::assume(before.worker_refusal(leg).is_none());
    let crossed = match kani::any::<u8>() {
        0 => before.approve(),
        1 => before.withdraw_approval(),
        _ => before
            .after(any_leg(), TaskRole::Initiator)
            .unwrap_or(before),
    };
    kani::assume(!crossed.is_ended());
    kani::cover!(crossed != before, "the message moves the phase");
    assert!(
        crossed.after(leg, TaskRole::Receiver).is_some(),
        "a message of the initiator would lose the leg behind it"
    );
}

/// A leg that the daemon of the worker sends with no question to its agent: a cancel, or the
/// completion on an approval.
fn any_daemon_end() -> PhaseLeg {
    PhaseLeg::End(if kani::any() {
        TaskEnd::Completed
    } else {
        TaskEnd::Canceled
    })
}

/// The daemon's own end needs no admission.
#[kani::proof]
fn an_end_of_the_daemon_ends_an_open_task_and_changes_no_ended_one() {
    let before = any_phase();
    let leg = any_daemon_end();
    let after = before.after(leg, TaskRole::Receiver);
    kani::cover!(after.is_some(), "an open task");
    kani::cover!(after.is_none(), "an ended task");
    if before.is_ended() {
        assert!(
            after.is_none(),
            "the daemon would change how the task ended"
        );
    } else {
        assert!(
            after.is_some_and(TaskPhase::is_ended),
            "the daemon tells the peer of an end that the record refuses"
        );
    }
}
