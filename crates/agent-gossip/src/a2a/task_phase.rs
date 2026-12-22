use super::task_record::{CancelDelivery, Review, TaskRole};
use super::{TaskState, Waiting};

/// Where a task stands, as one value: the A2A state, whether a result waits on review, and whom
/// a working task waits on. Each phase that means something is one variant, so a task cannot be
/// in review while it works, or parked while it asks.
///
/// The worker is the authority on its task's phase; the initiator mirrors it from the worker's
/// legs, and adds [`Approved`](Self::Approved) on its own side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskPhase {
    /// The task was offered, and the worker has not taken it up.
    Offered,
    /// The worker is at work, and the check-in clock runs.
    Working(WorkWait),
    /// The worker parked the task until the initiator's next leg: nothing is owed, so no clock
    /// runs.
    Parked,
    /// The worker asked the initiator a question.
    Asked,
    /// The worker's result waits on the initiator's review.
    InReview,
    /// The initiator approved the result, and the worker's daemon completes the task: the end
    /// that follows is the one this node asked for. Only the initiator holds it, and the wire
    /// shows it as working, with the clock running, so a lost approval raises the alarm.
    Approved,
    /// The task ended.
    Ended(TaskEnd),
}

/// Whom a working task waits on. A label only: the clock runs either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkWait {
    /// On nobody: the worker is at work.
    Free,
    /// On the worker's own user.
    OnUser,
}

/// A leg as the phase machine reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PhaseLeg {
    /// A check-in: the task is working, waiting on whom it says.
    Checkin(Waiting),
    /// A question for the initiator.
    Question,
    /// The worker's result.
    Result,
    /// An end.
    End(TaskEnd),
    /// A message into the task: the initiator's answer, approval or change request, or a note of
    /// the worker.
    Message,
    /// The opening again, or a beat: liveness, which moves no phase.
    Touch,
    /// A state that no party sends: submitted, auth-required, unspecified.
    Unsent,
}

/// How a task ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskEnd {
    Completed,
    Failed,
    Rejected,
    /// Canceled, by either party or by the sweep. The delivery says whether a cancel of this node
    /// still waits on proof that the peer got it.
    Canceled(CancelDelivery),
}

impl TaskPhase {
    /// The phase that a record's three fields stand for. Total: a combination that has no phase
    /// is read by its state, which wins over the review and the wait (see the test for the list).
    pub(crate) fn from_parts(
        state: TaskState,
        review: Review,
        waiting: Waiting,
        delivery: CancelDelivery,
    ) -> Self {
        match state {
            TaskState::Completed => Self::Ended(TaskEnd::Completed),
            TaskState::Failed => Self::Ended(TaskEnd::Failed),
            TaskState::Rejected => Self::Ended(TaskEnd::Rejected),
            TaskState::Canceled => Self::Ended(TaskEnd::Canceled(delivery)),
            TaskState::Submitted | TaskState::Unspecified => Self::Offered,
            TaskState::Working => match (review, waiting) {
                (Review::Approved, _) => Self::Approved,
                (Review::Clear | Review::Awaiting, Waiting::Initiator) => Self::Parked,
                (Review::Clear | Review::Awaiting, Waiting::User) => {
                    Self::Working(WorkWait::OnUser)
                }
                (Review::Clear | Review::Awaiting, Waiting::Nobody) => {
                    Self::Working(WorkWait::Free)
                }
            },
            TaskState::InputRequired | TaskState::AuthRequired => match review {
                Review::Awaiting => Self::InReview,
                Review::Approved => Self::Approved,
                Review::Clear => Self::Asked,
            },
        }
    }

    /// The phase that a worker's snapshot names on the wire: its state, its `mesh:review` flag,
    /// and its `mesh:waiting`. `None` for a combination that no phase stands for, and for a state
    /// that a worker never holds, so a snapshot that says nothing coherent is not taken in.
    pub(crate) fn parse_wire(state: TaskState, review: bool, waiting: Waiting) -> Option<Self> {
        match (state, review, waiting) {
            (TaskState::Submitted, false, Waiting::Nobody) => Some(Self::Offered),
            (TaskState::Working, false, Waiting::Nobody) => Some(Self::Working(WorkWait::Free)),
            (TaskState::Working, false, Waiting::User) => Some(Self::Working(WorkWait::OnUser)),
            (TaskState::Working, false, Waiting::Initiator) => Some(Self::Parked),
            (TaskState::InputRequired, false, Waiting::Nobody) => Some(Self::Asked),
            (TaskState::InputRequired, true, Waiting::Nobody) => Some(Self::InReview),
            (TaskState::Completed, false, Waiting::Nobody) => Some(Self::Ended(TaskEnd::Completed)),
            (TaskState::Failed, false, Waiting::Nobody) => Some(Self::Ended(TaskEnd::Failed)),
            (TaskState::Rejected, false, Waiting::Nobody) => Some(Self::Ended(TaskEnd::Rejected)),
            (TaskState::Canceled, false, Waiting::Nobody) => {
                Some(Self::Ended(TaskEnd::Canceled(CancelDelivery::Confirmed)))
            }
            _ => None,
        }
    }

    /// The A2A state: what the wire, `GetTask` and the task list show.
    pub(crate) fn state(self) -> TaskState {
        match self {
            Self::Offered => TaskState::Submitted,
            Self::Working(_) | Self::Parked | Self::Approved => TaskState::Working,
            Self::Asked | Self::InReview => TaskState::InputRequired,
            Self::Ended(TaskEnd::Completed) => TaskState::Completed,
            Self::Ended(TaskEnd::Failed) => TaskState::Failed,
            Self::Ended(TaskEnd::Rejected) => TaskState::Rejected,
            Self::Ended(TaskEnd::Canceled(_)) => TaskState::Canceled,
        }
    }

    /// Where the task stands on a result.
    pub(crate) fn review(self) -> Review {
        match self {
            Self::InReview => Review::Awaiting,
            Self::Approved => Review::Approved,
            Self::Offered | Self::Working(_) | Self::Parked | Self::Asked | Self::Ended(_) => {
                Review::Clear
            }
        }
    }

    /// Whom the task waits on, as `mesh:waiting` says it.
    pub(crate) fn waiting(self) -> Waiting {
        match self {
            Self::Working(WorkWait::OnUser) => Waiting::User,
            Self::Parked => Waiting::Initiator,
            Self::Offered
            | Self::Working(WorkWait::Free)
            | Self::Asked
            | Self::InReview
            | Self::Approved
            | Self::Ended(_) => Waiting::Nobody,
        }
    }

    /// The phase after `leg` from `sender`, or `None` when the machine does not take the leg in
    /// this phase: a leg of the wrong party, a step back, or any leg on an ended task.
    ///
    /// This is the receiving side's table, on both records: the worker's own legs and the
    /// initiator's legs as the worker takes them in, and the worker's legs as the initiator mirrors
    /// them. Only the worker drives the task forward and ends it with a result's fate; the
    /// initiator answers, approves or asks for changes; either side cancels.
    pub(crate) fn after(self, leg: PhaseLeg, sender: TaskRole) -> Option<Self> {
        if self.is_ended() {
            return None;
        }
        let from_worker = sender == TaskRole::Receiver;
        match leg {
            PhaseLeg::Checkin(waiting) if from_worker => Some(match waiting {
                Waiting::Nobody => Self::Working(WorkWait::Free),
                Waiting::User => Self::Working(WorkWait::OnUser),
                Waiting::Initiator => Self::Parked,
            }),
            PhaseLeg::Question if from_worker => Some(Self::Asked),
            PhaseLeg::Result if from_worker => Some(Self::InReview),
            PhaseLeg::End(TaskEnd::Completed) if from_worker => {
                Some(Self::Ended(TaskEnd::Completed))
            }
            PhaseLeg::End(TaskEnd::Failed) if from_worker => Some(Self::Ended(TaskEnd::Failed)),
            // A worker that asked or handed in a result has taken the task up: it fails or
            // cancels it from there, and never rejects it.
            PhaseLeg::End(TaskEnd::Rejected)
                if from_worker && !matches!(self, Self::Asked | Self::InReview) =>
            {
                Some(Self::Ended(TaskEnd::Rejected))
            }
            PhaseLeg::End(TaskEnd::Canceled(delivery)) => {
                Some(Self::Ended(TaskEnd::Canceled(delivery)))
            }
            // The initiator's message answers a question, asks for changes to a result, or ends
            // a park: the worker is on the clock again. Elsewhere it changes no phase.
            PhaseLeg::Message if !from_worker => Some(match self {
                Self::Asked | Self::InReview | Self::Parked => Self::Working(WorkWait::Free),
                Self::Offered | Self::Working(_) | Self::Approved | Self::Ended(_) => self,
            }),
            PhaseLeg::Message | PhaseLeg::Touch => Some(self),
            PhaseLeg::Checkin(_)
            | PhaseLeg::Question
            | PhaseLeg::Result
            | PhaseLeg::End(TaskEnd::Completed | TaskEnd::Failed | TaskEnd::Rejected)
            | PhaseLeg::Unsent => None,
        }
    }

    pub(crate) fn is_ended(self) -> bool {
        matches!(self, Self::Ended(_))
    }

    /// Whoever owes the next move: the initiator on a question or a result, the worker otherwise,
    /// an ended task included (`mesh:ball` has always said so).
    pub(crate) fn ball(self) -> TaskRole {
        match self {
            Self::Asked | Self::InReview => TaskRole::Initiator,
            Self::Offered | Self::Working(_) | Self::Parked | Self::Approved | Self::Ended(_) => {
                TaskRole::Receiver
            }
        }
    }

    /// Whether the check-in clock runs: the worker owes a check-in. A park, a question, a result
    /// in review and an end stop it; an approval keeps it running, so a lost one raises the alarm.
    pub(crate) fn clock_runs(self) -> bool {
        match self {
            Self::Offered | Self::Working(_) | Self::Approved => true,
            Self::Parked | Self::Asked | Self::InReview | Self::Ended(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PhaseLeg, TaskEnd, TaskPhase, WorkWait};
    use crate::a2a::task_record::{CancelDelivery, Review, TaskRole};
    use crate::a2a::{TaskState, Waiting};

    const STATES: [TaskState; 9] = [
        TaskState::Unspecified,
        TaskState::Submitted,
        TaskState::Working,
        TaskState::InputRequired,
        TaskState::Completed,
        TaskState::Canceled,
        TaskState::Failed,
        TaskState::Rejected,
        TaskState::AuthRequired,
    ];
    const REVIEWS: [Review; 3] = [Review::Clear, Review::Awaiting, Review::Approved];
    const WAITS: [Waiting; 3] = [Waiting::Nobody, Waiting::User, Waiting::Initiator];

    const PHASES: [TaskPhase; 12] = [
        TaskPhase::Offered,
        TaskPhase::Working(WorkWait::Free),
        TaskPhase::Working(WorkWait::OnUser),
        TaskPhase::Parked,
        TaskPhase::Asked,
        TaskPhase::InReview,
        TaskPhase::Approved,
        TaskPhase::Ended(TaskEnd::Completed),
        TaskPhase::Ended(TaskEnd::Failed),
        TaskPhase::Ended(TaskEnd::Rejected),
        TaskPhase::Ended(TaskEnd::Canceled(CancelDelivery::Confirmed)),
        TaskPhase::Ended(TaskEnd::Canceled(CancelDelivery::Unconfirmed)),
    ];

    /// Every combination of state, review and wait: 81.
    fn triples() -> Vec<(TaskState, Review, Waiting)> {
        let mut all = Vec::new();
        for state in STATES {
            for review in REVIEWS {
                all.extend(WAITS.map(|waiting| (state, review, waiting)));
            }
        }
        all
    }

    fn parts(phase: TaskPhase) -> (TaskState, Review, Waiting, CancelDelivery) {
        let delivery = if let TaskPhase::Ended(TaskEnd::Canceled(delivery)) = phase {
            delivery
        } else {
            CancelDelivery::Confirmed
        };
        (phase.state(), phase.review(), phase.waiting(), delivery)
    }

    #[test]
    fn every_phase_reads_back_from_its_own_parts() {
        for phase in PHASES {
            let (state, review, waiting, delivery) = parts(phase);
            assert_eq!(
                TaskPhase::from_parts(state, review, waiting, delivery),
                phase,
                "the parts of {phase:?} name it again"
            );
        }
    }

    /// Of the 81 combinations of state, review and wait, these are the ones no phase stands for:
    /// each is read by its state, and none is held by a record that only the transitions wrote.
    #[test]
    fn a_combination_with_no_phase_is_read_by_its_state() {
        let mut coerced = Vec::new();
        for (state, review, waiting) in triples() {
            let phase = TaskPhase::from_parts(state, review, waiting, CancelDelivery::Confirmed);
            let (back_state, back_review, back_waiting, _) = parts(phase);
            if (back_state, back_review, back_waiting) != (state, review, waiting) {
                coerced.push((state, review, waiting, phase));
            }
        }
        let canonical = 81 - coerced.len();
        assert_eq!(
            canonical, 11,
            "eleven combinations are a phase as they are (the two cancels share one)"
        );
        for (state, review, waiting, phase) in coerced {
            match state {
                TaskState::Unspecified | TaskState::Submitted => {
                    assert_eq!(phase, TaskPhase::Offered, "{review:?} {waiting:?}");
                }
                TaskState::Completed
                | TaskState::Canceled
                | TaskState::Failed
                | TaskState::Rejected => assert!(phase.is_ended(), "the end wins"),
                TaskState::Working => assert_eq!(
                    phase.state(),
                    TaskState::Working,
                    "working stays working: {review:?} {waiting:?}"
                ),
                TaskState::InputRequired | TaskState::AuthRequired => assert!(
                    matches!(
                        phase,
                        TaskPhase::Asked | TaskPhase::InReview | TaskPhase::Approved
                    ),
                    "an ask stays an ask, or the review it is: {review:?} {waiting:?}"
                ),
            }
        }
    }

    #[test]
    fn the_wire_names_each_phase_a_worker_holds_and_nothing_else() {
        let mut named = Vec::new();
        let flagged = triples()
            .into_iter()
            .filter(|(_, review, _)| *review != Review::Approved);
        for (state, review, waiting) in flagged {
            let flag = review == Review::Awaiting;
            if let Some(phase) = TaskPhase::parse_wire(state, flag, waiting) {
                assert_eq!(
                    (
                        phase.state(),
                        phase.review() == Review::Awaiting,
                        phase.waiting()
                    ),
                    (state, flag, waiting),
                    "a phase read off the wire shows the same triple"
                );
                named.push(phase);
            }
        }
        assert_eq!(named.len(), 10, "{named:?}");
        assert!(
            !named.contains(&TaskPhase::Approved),
            "an approval is the initiator's, never a worker's snapshot"
        );
    }

    const LEGS: [PhaseLeg; 11] = [
        PhaseLeg::Checkin(Waiting::Nobody),
        PhaseLeg::Checkin(Waiting::User),
        PhaseLeg::Checkin(Waiting::Initiator),
        PhaseLeg::Question,
        PhaseLeg::Result,
        PhaseLeg::End(TaskEnd::Completed),
        PhaseLeg::End(TaskEnd::Failed),
        PhaseLeg::End(TaskEnd::Rejected),
        PhaseLeg::End(TaskEnd::Canceled(CancelDelivery::Confirmed)),
        PhaseLeg::Message,
        PhaseLeg::Touch,
    ];

    /// The transition table, written out row by row: what each party's leg does in each open
    /// phase. An ended task takes nothing.
    fn expected(phase: TaskPhase, leg: PhaseLeg, sender: TaskRole) -> Option<TaskPhase> {
        use TaskPhase::{Approved, Asked, Ended, InReview, Offered, Parked, Working};
        let asked_or_in_review = matches!(phase, Asked | InReview);
        let row: Option<TaskPhase> = match (sender, leg) {
            (_, PhaseLeg::Touch) | (TaskRole::Receiver, PhaseLeg::Message) => Some(phase),
            (_, PhaseLeg::End(TaskEnd::Canceled(delivery))) => {
                Some(Ended(TaskEnd::Canceled(delivery)))
            }
            (TaskRole::Receiver, PhaseLeg::Checkin(Waiting::Nobody)) => {
                Some(Working(WorkWait::Free))
            }
            (TaskRole::Receiver, PhaseLeg::Checkin(Waiting::User)) => {
                Some(Working(WorkWait::OnUser))
            }
            (TaskRole::Receiver, PhaseLeg::Checkin(Waiting::Initiator)) => Some(Parked),
            (TaskRole::Receiver, PhaseLeg::Question) => Some(Asked),
            (TaskRole::Receiver, PhaseLeg::Result) => Some(InReview),
            (TaskRole::Receiver, PhaseLeg::End(end @ (TaskEnd::Completed | TaskEnd::Failed))) => {
                Some(Ended(end))
            }
            (TaskRole::Receiver, PhaseLeg::End(TaskEnd::Rejected)) => {
                (!asked_or_in_review).then_some(Ended(TaskEnd::Rejected))
            }
            (TaskRole::Initiator, PhaseLeg::Message) => Some(match phase {
                Asked | InReview | Parked => Working(WorkWait::Free),
                Offered | Working(_) | Approved | Ended(_) => phase,
            }),
            (_, PhaseLeg::Unsent) | (TaskRole::Initiator, _) => None,
        };
        row.filter(|_| !phase.is_ended())
    }

    #[test]
    fn every_leg_of_either_party_in_every_phase_follows_the_table() {
        let mut checked = 0;
        let cases = PHASES
            .into_iter()
            .flat_map(|phase| LEGS.map(|leg| (phase, leg)));
        for (phase, leg) in cases {
            for sender in [TaskRole::Receiver, TaskRole::Initiator] {
                assert_eq!(
                    phase.after(leg, sender),
                    expected(phase, leg, sender),
                    "{phase:?} + {leg:?} from {sender:?}"
                );
                checked += 1;
            }
        }
        assert_eq!(checked, 12 * 11 * 2, "every case was checked");
    }

    /// The losses the machine allows on the receiving side, pinned so that a change to them is a
    /// decision: the worker is the authority on its phase, so the mirror takes its word.
    #[test]
    fn the_receiving_side_takes_the_worker_s_word_on_a_result_in_review() {
        assert_eq!(
            TaskPhase::InReview.after(PhaseLeg::Checkin(Waiting::Nobody), TaskRole::Receiver),
            Some(TaskPhase::Working(WorkWait::Free)),
            "a check-in after a result withdraws it; the worker's emit side refuses to send one"
        );
        assert_eq!(
            TaskPhase::InReview.after(PhaseLeg::Result, TaskRole::Receiver),
            Some(TaskPhase::InReview),
            "a new result replaces the one in review"
        );
        assert_eq!(
            TaskPhase::Approved.after(PhaseLeg::End(TaskEnd::Completed), TaskRole::Receiver),
            Some(TaskPhase::Ended(TaskEnd::Completed)),
            "the end an approval asked for"
        );
    }

    #[test]
    fn the_ball_and_the_clock_follow_the_phase() {
        let initiator_owes = [TaskPhase::Asked, TaskPhase::InReview];
        let clock_runs = [
            TaskPhase::Offered,
            TaskPhase::Working(WorkWait::Free),
            TaskPhase::Working(WorkWait::OnUser),
            TaskPhase::Approved,
        ];
        for phase in PHASES {
            let ball = if initiator_owes.contains(&phase) {
                TaskRole::Initiator
            } else {
                TaskRole::Receiver
            };
            assert_eq!(phase.ball(), ball, "{phase:?}");
            assert_eq!(phase.clock_runs(), clock_runs.contains(&phase), "{phase:?}");
        }
    }
}
