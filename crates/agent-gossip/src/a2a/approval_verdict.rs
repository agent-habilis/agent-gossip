use crate::a2a::task_phase::TaskPhase;

/// The result that an approval means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApprovedResult {
    /// The peer names no result, so it means the one in review.
    Unnamed,
    Seq(u64),
}

impl ApprovedResult {
    /// The result that the approval names in place of `seq`, and `None` when it means `seq`.
    pub(crate) fn other_than(self, seq: u64) -> Option<u64> {
        match self {
            Self::Unnamed => None,
            Self::Seq(named) => (named != seq).then_some(named),
        }
    }
}

/// What the worker does with an approval of its initiator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApprovalVerdict {
    Completes,
    /// The task ended before: the usual answer shows how.
    Ended,
    NoReview,
    /// The result in review is not the one that the approval names.
    OtherResult {
        named: u64,
        in_review: u64,
    },
}

impl ApprovalVerdict {
    /// Judge an approval on the record of the worker: its phase, and the seq of the last own leg
    /// that it took. In review, that leg is the last result.
    pub(crate) fn of(approved: ApprovedResult, phase: TaskPhase, applied: u64) -> Self {
        if phase.is_ended() {
            return Self::Ended;
        }
        if phase != TaskPhase::InReview {
            return Self::NoReview;
        }
        match approved.other_than(applied) {
            Some(named) => Self::OtherResult {
                named,
                in_review: applied,
            },
            None => Self::Completes,
        }
    }
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use super::{ApprovalVerdict, ApprovedResult};
    use crate::a2a::task_phase::TaskPhase;

    /// The seq of the result in review.
    const APPLIED: u64 = 5;

    /// The table, written by hand: the verdict on an approval that means the result in review, and on
    /// one that names the result `named` in its place.
    fn expected(phase: TaskPhase, named: u64) -> (ApprovalVerdict, ApprovalVerdict) {
        use ApprovalVerdict::{Completes, Ended, NoReview, OtherResult};
        let other = OtherResult {
            named,
            in_review: APPLIED,
        };
        match phase {
            TaskPhase::Offered
            | TaskPhase::Working(_)
            | TaskPhase::Parked
            | TaskPhase::Asked
            | TaskPhase::Approved => (NoReview, NoReview),
            TaskPhase::InReview => (Completes, other),
            TaskPhase::Ended(_) => (Ended, Ended),
        }
    }

    #[test]
    fn every_approval_in_every_phase_follows_the_table() {
        for phase in TaskPhase::ALL {
            for approved in [ApprovedResult::Unnamed, ApprovedResult::Seq(APPLIED)] {
                assert_eq!(
                    ApprovalVerdict::of(approved, phase, APPLIED),
                    expected(phase, APPLIED).0,
                    "{phase:?} + {approved:?}"
                );
            }
            for named in [0, APPLIED - 1, APPLIED + 1] {
                assert_eq!(
                    ApprovalVerdict::of(ApprovedResult::Seq(named), phase, APPLIED),
                    expected(phase, named).1,
                    "{phase:?} + a result {named} that is not in review"
                );
            }
        }
    }
}
