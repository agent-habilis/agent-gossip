use std::fmt;

use super::task_record::{Review, TaskRole};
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

const ALREADY_COMPLETED: &str = "the task is already completed: nothing is left to send";
const IN_REVIEW: &str = "your result waits on the initiator's review: send no status. The initiator approves it or follows up; a new task_artifact replaces the result, and task_status completed, failed or canceled ends the task";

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

impl PhaseLeg {
    /// The leg as an agent names it, for a refusal.
    fn name(self) -> &'static str {
        match self {
            Self::Checkin(_) => "check-in",
            Self::Question => "question",
            Self::Result => "result",
            Self::End(TaskEnd::Completed) => "completion",
            Self::End(TaskEnd::Failed) => "failure",
            Self::End(TaskEnd::Rejected) => "rejection",
            Self::End(TaskEnd::Canceled) => "cancel",
            Self::Message => "message",
            Self::Touch => "beat",
            Self::Unsent => "state that no party sends",
        }
    }
}

/// How a task ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskEnd {
    Completed,
    Failed,
    Rejected,
    /// Canceled, by either party or by the sweep.
    Canceled,
}

impl TaskEnd {
    /// Whether the party `role` owes its peer this end: a worker ends the task with a terminal
    /// status, and either side ends it with a cancel. A task that the peer ended is no business of
    /// this node to announce.
    pub(crate) fn owed_by(self, role: TaskRole) -> bool {
        self == Self::Canceled || role == TaskRole::Receiver
    }
}

impl TaskPhase {
    pub(crate) const ALL: [Self; 11] = [
        Self::Offered,
        Self::Working(WorkWait::Free),
        Self::Working(WorkWait::OnUser),
        Self::Parked,
        Self::Asked,
        Self::InReview,
        Self::Approved,
        Self::Ended(TaskEnd::Completed),
        Self::Ended(TaskEnd::Failed),
        Self::Ended(TaskEnd::Rejected),
        Self::Ended(TaskEnd::Canceled),
    ];

    /// The place of the phase in [`ALL`](Self::ALL). A `match`, so that a new phase does not
    /// compile until it has one.
    fn place(self) -> usize {
        match self {
            Self::Offered => 0,
            Self::Working(WorkWait::Free) => 1,
            Self::Working(WorkWait::OnUser) => 2,
            Self::Parked => 3,
            Self::Asked => 4,
            Self::InReview => 5,
            Self::Approved => 6,
            Self::Ended(TaskEnd::Completed) => 7,
            Self::Ended(TaskEnd::Failed) => 8,
            Self::Ended(TaskEnd::Rejected) => 9,
            Self::Ended(TaskEnd::Canceled) => 10,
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
            (TaskState::Canceled, false, Waiting::Nobody) => Some(Self::Ended(TaskEnd::Canceled)),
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
            Self::Ended(TaskEnd::Canceled) => TaskState::Canceled,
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
            PhaseLeg::End(TaskEnd::Canceled) => Some(Self::Ended(TaskEnd::Canceled)),
            // The initiator's message answers a question, asks for changes to a result (also after
            // approving it), or ends a park: the worker is on the clock again. An approval is the
            // message plus the mark this node sets after it. Elsewhere a message changes no phase.
            PhaseLeg::Message if !from_worker => Some(match self {
                Self::Asked | Self::InReview | Self::Parked | Self::Approved => {
                    Self::Working(WorkWait::Free)
                }
                Self::Offered | Self::Working(_) | Self::Ended(_) => self,
            }),
            PhaseLeg::Message | PhaseLeg::Touch => Some(self),
            PhaseLeg::Checkin(_)
            | PhaseLeg::Question
            | PhaseLeg::Result
            | PhaseLeg::End(TaskEnd::Completed | TaskEnd::Failed | TaskEnd::Rejected)
            | PhaseLeg::Unsent => None,
        }
    }

    /// The phase after the initiator took in the worker's snapshot `word`, whose seq is above each
    /// one it took in: legs were lost on the way, and the snapshot stands for them. `None` when the
    /// snapshot is no word that a worker can give then: an ended task takes none, and no leg leads
    /// back to an offer.
    pub(crate) fn after_lost_legs(self, word: Self) -> Option<Self> {
        let steps_back = word == Self::Offered && self != Self::Offered;
        (!self.is_ended() && !steps_back).then_some(word)
    }

    /// The phase after the answer `word` to the initiator's latest leg, when no leg of the worker
    /// was lost. A message of the initiator leaves the worker working, or where it was: any other
    /// phase is no word that the worker can give, and an approval is the initiator's own mark.
    pub(crate) fn after_answer(self, word: Self) -> Self {
        if matches!(word, Self::Working(_)) && self != Self::Approved && !self.is_ended() {
            word
        } else {
            self
        }
    }

    /// The phase after this node ends the task with no leg that the machine judges: an end that a
    /// snapshot names, a peer that left, or the sweep.
    pub(crate) fn end(self, end: TaskEnd) -> Self {
        if self.is_ended() {
            self
        } else {
            Self::Ended(end)
        }
    }

    /// The phase after the initiator sent its approval.
    pub(crate) fn approve(self) -> Self {
        if self.is_ended() {
            self
        } else {
            Self::Approved
        }
    }

    /// The phase after the worker refused the approval: it works again.
    pub(crate) fn withdraw_approval(self) -> Self {
        if self == Self::Approved {
            Self::Working(WorkWait::Free)
        } else {
            self
        }
    }

    /// Why the worker's agent may not send `leg` on a task in this phase, if it may not. Stricter
    /// than [`after`](Self::after), which also takes legs of older builds: while a result waits on
    /// review the worker sends no check-in and no question, since either would withdraw the
    /// result; a new result or an end is still its to send.
    pub(crate) fn worker_refusal(self, leg: PhaseLeg) -> Option<LegRefusal> {
        if self == Self::Ended(TaskEnd::Completed) && leg == PhaseLeg::End(TaskEnd::Completed) {
            return Some(LegRefusal::AlreadyCompleted);
        }
        if self.is_ended() {
            return Some(LegRefusal::Ended(self.state()));
        }
        if self == Self::InReview && matches!(leg, PhaseLeg::Checkin(_) | PhaseLeg::Question) {
            return Some(LegRefusal::InReview);
        }
        let taken = self.after(leg, TaskRole::Receiver).is_some();
        (!taken).then(|| LegRefusal::NotTaken(self.state(), leg))
    }

    /// The plain phase of `state` for a test fixture: working on nothing, a question, a
    /// delivered cancel.
    #[cfg(test)]
    pub(crate) fn of_state(state: TaskState) -> Self {
        match state {
            TaskState::Working => Self::Working(WorkWait::Free),
            TaskState::InputRequired | TaskState::AuthRequired => Self::Asked,
            TaskState::Completed => Self::Ended(TaskEnd::Completed),
            TaskState::Failed => Self::Ended(TaskEnd::Failed),
            TaskState::Rejected => Self::Ended(TaskEnd::Rejected),
            TaskState::Canceled => Self::Ended(TaskEnd::Canceled),
            TaskState::Submitted | TaskState::Unspecified => Self::Offered,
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

/// Why the worker's agent may not send a leg.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LegRefusal {
    AlreadyCompleted,
    Ended(TaskState),
    InReview,
    NotTaken(TaskState, PhaseLeg),
    /// Not final: the task takes the leg or not, by the verdict of an own leg sent before it.
    EarlierLegOpen(PhaseLeg),
}

impl fmt::Display for LegRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyCompleted => formatter.write_str(ALREADY_COMPLETED),
            Self::Ended(state) => {
                let state = state.friendly_name();
                write!(
                    formatter,
                    "the task already ended as {state}: nothing more can be sent on it"
                )
            }
            Self::InReview => formatter.write_str(IN_REVIEW),
            Self::NotTaken(state, leg) => {
                let (state, leg) = (state.friendly_name(), leg.name());
                write!(
                    formatter,
                    "a task that is {state} takes no {leg} from its worker"
                )
            }
            Self::EarlierLegOpen(leg) => {
                let leg = leg.name();
                write!(
                    formatter,
                    "an earlier leg of this task is not confirmed yet, and the task takes no {leg} if that leg is lost. Send it again after the earlier leg is confirmed or failed, or end the task with failed or canceled now"
                )
            }
        }
    }
}

/// Every phase that a task can be in once its queued own legs have their verdict. A leg whose send
/// fails is dropped, so the phase before it stays possible.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ReachablePhases {
    /// The phase when every queued leg arrives.
    projected: TaskPhase,
    /// Whether the task can be in the phase of each [`TaskPhase::place`].
    possible: [bool; TaskPhase::ALL.len()],
}

impl ReachablePhases {
    /// The phase of a record with no queued leg.
    pub(crate) fn of(phase: TaskPhase) -> Self {
        let mut only = Self {
            projected: phase,
            possible: [false; TaskPhase::ALL.len()],
        };
        only.add(phase);
        only
    }

    /// The phases after `leg` of `sender` joins the queue.
    pub(crate) fn with_queued(self, leg: PhaseLeg, sender: TaskRole) -> Self {
        let mut wider = self;
        wider.projected = self.projected.after(leg, sender).unwrap_or(self.projected);
        for phase in TaskPhase::ALL {
            if self.holds(phase)
                && let Some(next) = phase.after(leg, sender)
            {
                wider.add(next);
            }
        }
        wider
    }

    /// An ended phase that the task can reach: the projected phase if it is ended, else the first
    /// reachable one in the order of [`TaskPhase::ALL`].
    pub(crate) fn possible_end(self) -> Option<TaskPhase> {
        let ends = |phase: &TaskPhase| phase.is_ended() && self.holds(*phase);
        std::iter::once(self.projected)
            .chain(TaskPhase::ALL)
            .find(ends)
    }

    fn holds(self, phase: TaskPhase) -> bool {
        self.possible[phase.place()]
    }

    fn add(&mut self, phase: TaskPhase) {
        self.possible[phase.place()] = true;
    }

    /// Why the worker's agent may not send `leg` now. A leg goes out only when each reachable
    /// phase takes it: the agent hears that it arrived, so no record may refuse it then.
    ///
    /// This holds for the verdicts that say whether the peer got the leg. An unconfirmed leg leaves
    /// the queue, and the peer can hold it: the set does not know the phase that the peer is in then.
    pub(crate) fn worker_refusal(self, leg: PhaseLeg) -> Option<LegRefusal> {
        let by_projection = self.projected.worker_refusal(leg);
        let can_refuse = |phase| self.holds(phase) && phase.worker_refusal(leg).is_some();
        let by_a_lost_leg = TaskPhase::ALL.into_iter().any(can_refuse);
        by_projection.or_else(|| by_a_lost_leg.then_some(LegRefusal::EarlierLegOpen(leg)))
    }
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use super::{LegRefusal, PhaseLeg, ReachablePhases, TaskEnd, TaskPhase, WorkWait};
    use crate::a2a::task_record::{Review, TaskRole};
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

    const LEGS: [PhaseLeg; 12] = [
        PhaseLeg::Checkin(Waiting::Nobody),
        PhaseLeg::Checkin(Waiting::User),
        PhaseLeg::Checkin(Waiting::Initiator),
        PhaseLeg::Question,
        PhaseLeg::Result,
        PhaseLeg::End(TaskEnd::Completed),
        PhaseLeg::End(TaskEnd::Failed),
        PhaseLeg::End(TaskEnd::Rejected),
        PhaseLeg::End(TaskEnd::Canceled),
        PhaseLeg::Message,
        PhaseLeg::Touch,
        PhaseLeg::Unsent,
    ];

    /// The transition table, written out row by row: what each party's leg does in each open
    /// phase. An ended task takes nothing.
    fn expected(phase: TaskPhase, leg: PhaseLeg, sender: TaskRole) -> Option<TaskPhase> {
        use TaskPhase::{Approved, Asked, Ended, InReview, Offered, Parked, Working};
        let asked_or_in_review = matches!(phase, Asked | InReview);
        let row: Option<TaskPhase> = match (sender, leg) {
            (_, PhaseLeg::Touch) | (TaskRole::Receiver, PhaseLeg::Message) => Some(phase),
            (_, PhaseLeg::End(TaskEnd::Canceled)) => Some(Ended(TaskEnd::Canceled)),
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
                Asked | InReview | Parked | Approved => Working(WorkWait::Free),
                Offered | Working(_) | Ended(_) => phase,
            }),
            (_, PhaseLeg::Unsent) | (TaskRole::Initiator, _) => None,
        };
        row.filter(|_| !phase.is_ended())
    }

    #[test]
    fn every_leg_of_either_party_in_every_phase_follows_the_table() {
        let mut checked = 0;
        let cases = TaskPhase::ALL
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
        assert_eq!(
            checked,
            TaskPhase::ALL.len() * LEGS.len() * 2,
            "every case was checked"
        );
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

    /// The worker's send table: the receiving table, less a check-in or a question while its
    /// result waits on review, and nothing at all once the task ended.
    #[test]
    fn the_worker_may_send_what_the_table_takes_except_a_status_in_review() {
        for (phase, leg) in TaskPhase::ALL
            .into_iter()
            .flat_map(|phase| LEGS.map(|leg| (phase, leg)))
        {
            let withdraws_result = phase == TaskPhase::InReview
                && matches!(leg, PhaseLeg::Checkin(_) | PhaseLeg::Question);
            let refused = phase.is_ended()
                || withdraws_result
                || phase.after(leg, TaskRole::Receiver).is_none();
            assert_eq!(
                phase.worker_refusal(leg).is_some(),
                refused,
                "{phase:?} + {leg:?}"
            );
        }
    }

    /// The set at a send, and each phase that the record can reach once the legs before it have
    /// their outcome.
    type SentQueue = (ReachablePhases, Vec<TaskPhase>);

    /// Each queue that 1 more leg of the worker makes out of `queue`.
    fn one_leg_longer((set, records): &SentQueue) -> impl Iterator<Item = SentQueue> {
        let open = LEGS
            .into_iter()
            .filter(|leg| set.worker_refusal(*leg).is_none());
        open.map(move |leg| {
            let arrived = records
                .iter()
                .filter_map(|record| record.after(leg, TaskRole::Receiver));
            let outcomes = records.iter().copied().chain(arrived).collect();
            (set.with_queued(leg, TaskRole::Receiver), outcomes)
        })
    }

    /// `records`, and each of them once a message of the initiator crossed the queue.
    fn with_an_answer(records: &[TaskPhase]) -> impl Iterator<Item = TaskPhase> {
        let answered = records
            .iter()
            .filter_map(|record| record.after(PhaseLeg::Message, TaskRole::Initiator));
        records.iter().copied().chain(answered)
    }

    /// A rejection that is not confirmed needs no text of its own: the record takes each one that
    /// went out, whatever became of the legs before it.
    #[test]
    fn the_record_takes_an_admitted_rejection_after_each_outcome_of_the_legs_before_it() {
        let rejection = PhaseLeg::End(TaskEnd::Rejected);
        let mut queues = TaskPhase::ALL
            .map(|phase| (ReachablePhases::of(phase), vec![phase]))
            .to_vec();
        let mut admitted = 0;
        for _ in 0..=3 {
            let open = queues
                .iter()
                .filter(|(set, _)| set.worker_refusal(rejection).is_none());
            for phase in open.flat_map(|(_, records)| with_an_answer(records)) {
                admitted += 1;
                assert!(
                    phase.after(rejection, TaskRole::Receiver).is_some(),
                    "{phase:?} refuses a rejection that went out"
                );
            }
            queues = queues.iter().flat_map(one_leg_longer).collect();
        }
        assert!(admitted > 0, "no rejection was admitted");
    }

    /// A leg that waits on an earlier one costs the agent a second call, so the set may cost it only
    /// for the one leg that a phase of an open task refuses.
    #[test]
    fn a_queue_of_2_legs_holds_back_only_a_rejection() {
        let mut sets = TaskPhase::ALL.map(ReachablePhases::of).to_vec();
        let mut held_back = Vec::new();
        for _ in 0..=2 {
            let cases = sets.iter().flat_map(|set| LEGS.map(|leg| (*set, leg)));
            let cases: Vec<(ReachablePhases, PhaseLeg)> = cases.collect();
            let open = cases.iter().filter(|(set, leg)| {
                matches!(
                    set.worker_refusal(*leg),
                    Some(LegRefusal::EarlierLegOpen(_))
                )
            });
            held_back.extend(open.map(|(_, leg)| *leg));
            let admitted = cases
                .into_iter()
                .filter(|(set, leg)| set.worker_refusal(*leg).is_none());
            sets = admitted
                .map(|(set, leg)| set.with_queued(leg, TaskRole::Receiver))
                .collect();
        }
        held_back.dedup();
        assert_eq!(
            held_back,
            [PhaseLeg::End(TaskEnd::Rejected)],
            "every other leg would cost the agent a call that it did not need before"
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
        for phase in TaskPhase::ALL {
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
