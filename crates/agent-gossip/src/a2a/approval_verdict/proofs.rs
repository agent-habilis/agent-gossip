use crate::a2a::Waiting;
use crate::a2a::approval_verdict::{ApprovalVerdict, ApprovedResult};
use crate::a2a::seq_ledger::SeqLedger;
use crate::a2a::task_phase::{PhaseLeg, TaskEnd, TaskPhase, WorkWait};
use crate::a2a::task_record::TaskRole;

fn any_open_phase() -> TaskPhase {
    match kani::any::<u8>() {
        0 => TaskPhase::Offered,
        1 => TaskPhase::Working(WorkWait::Free),
        2 => TaskPhase::Working(WorkWait::OnUser),
        3 => TaskPhase::Parked,
        4 => TaskPhase::Asked,
        _ => TaskPhase::InReview,
    }
}

fn any_worker_leg() -> PhaseLeg {
    match kani::any::<u8>() {
        0 => PhaseLeg::Checkin(Waiting::Nobody),
        1 => PhaseLeg::Checkin(Waiting::User),
        2 => PhaseLeg::Checkin(Waiting::Initiator),
        3 => PhaseLeg::Question,
        4 => PhaseLeg::End(TaskEnd::Failed),
        _ => PhaseLeg::Result,
    }
}

/// The worker sends any leg from any open state, and then any approval that names a result arrives,
/// however old it is. The assert on the applied seq keeps the start state true for the next leg, so
/// this holds for a task of any length.
///
/// Three legs are left out, because the record takes no seq of the worker for them: a beat states
/// the seq of the last leg again, a message is a leg of the initiator, and a leg that the phase
/// refuses stops before the ledger (`a_leg_that_a_review_refuses_leaves_the_seq_of_the_result`).
#[kani::proof]
fn no_task_completes_on_a_result_that_the_approval_does_not_name() {
    let phase = any_open_phase();
    let sent: u64 = kani::any();
    let applied: u64 = kani::any();
    kani::assume(applied <= sent);
    let mut ledger = SeqLedger::at((sent, applied), kani::any());
    let mut last_result: u64 = kani::any();
    kani::assume(phase != TaskPhase::InReview || applied == last_result);

    let leg = any_worker_leg();
    let (Some(seq), Some(phase)) = (ledger.next(), phase.after(leg, TaskRole::Receiver)) else {
        return;
    };
    ledger.apply(seq);
    if leg == PhaseLeg::Result {
        last_result = seq;
    }
    let named: u64 = kani::any();
    let verdict = ApprovalVerdict::of(ApprovedResult::Seq(named), phase, ledger.applied());

    kani::cover!(verdict == ApprovalVerdict::Completes, "the approval passes");
    kani::cover!(
        matches!(verdict, ApprovalVerdict::OtherResult { .. }) && named < last_result,
        "a newer result crossed the approval"
    );
    assert!(
        verdict != ApprovalVerdict::Completes || named == last_result,
        "the task would close on a result that the approval does not name"
    );
    assert!(
        phase != TaskPhase::InReview
            || named != last_result
            || verdict == ApprovalVerdict::Completes,
        "no approval could close the task"
    );
    assert!(
        phase != TaskPhase::InReview || ledger.applied() == last_result,
        "the next leg starts from a different state"
    );
}
