use crate::a2a::Waiting;
use crate::a2a::task_phase::{PhaseLeg, TaskEnd, TaskPhase, WorkWait};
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
