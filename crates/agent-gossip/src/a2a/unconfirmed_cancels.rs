use std::collections::VecDeque;
use std::time::{Duration, Instant};

use habilis_network::ops::{Delivered, SendVerdict};
use habilis_network::protocol::AuthorKey;
use tokio::sync::oneshot::Receiver;
use tokio::sync::oneshot::error::TryRecvError;

use crate::a2a::{TaskId, tuning};

/// Back-to-back syncs of a peer send it the same cancel only this often.
const RESEND_COOLDOWN: Duration = Duration::from_secs(10);

/// How many legs of one cancel may go without proof.
///
/// A peer that has the cancel answers no copy of it, so the proof can be lost for good, and the
/// syncs of that peer must not bring the cancel back for ever.
const LEGS_MAX: usize = 8;

/// The cancels of this node that no peer has confirmed, oldest first.
///
/// A cancel is here from the call until proof that the peer has it: the verdict of a send, a
/// receipt for the leg, or an end of the peer's own. So being listed is the one mark of an
/// unconfirmed cancel, and the task record says only that the task is canceled.
///
/// Holds at most [`tuning::TASKS_CAP`] cancels, as the reaped tasks do, each for at most
/// [`LEGS_MAX`] legs. Past the first the oldest is forgotten, and past the second the cancel itself:
/// a sync no longer repeats it, and a beat of the peer on the task still does.
#[derive(Default)]
pub(crate) struct UnconfirmedCancels {
    cancels: VecDeque<UnconfirmedCancel>,
}

struct UnconfirmedCancel {
    task_id: TaskId,
    peer_key: AuthorKey,
    /// The legs that may have arrived. At most [`LEGS_MAX`]: a beat asks for the cancel whatever
    /// the count, and a leg past the cap is not listed.
    legs: Vec<Leg>,
    /// When the cancel last went out again. `None` until then, and the next sync sends it.
    resent_at: Option<Instant>,
}

/// One frame that carried the cancel.
struct Leg {
    /// The frame id, which a receipt names.
    id: String,
    arrival: Arrival,
}

/// What this node knows of the arrival of a leg.
enum Arrival {
    /// The send has no verdict yet.
    Awaited(Receiver<SendVerdict>),
    /// Nothing will tell but a receipt. The first leg is here whatever its verdict: the next sync
    /// sends the cancel again in any case.
    Unknown,
    Proven,
    Refuted,
}

impl Leg {
    /// Take in the verdict of the send, if it arrived.
    fn settle(&mut self) {
        let Arrival::Awaited(verdict) = &mut self.arrival else {
            return;
        };
        self.arrival = match verdict.try_recv() {
            Err(TryRecvError::Empty) => return,
            Ok(SendVerdict::Delivered) => Arrival::Proven,
            Ok(SendVerdict::NotDelivered(_)) => Arrival::Refuted,
            Ok(SendVerdict::Unconfirmed(_)) | Err(TryRecvError::Closed) => Arrival::Unknown,
        };
    }
}

impl UnconfirmedCancel {
    /// Take in the verdicts that arrived. Answers whether the cancel stays: not once a leg is
    /// proven, nor with [`LEGS_MAX`] legs that nothing will prove.
    fn settle(&mut self) -> bool {
        self.legs.iter_mut().for_each(Leg::settle);
        self.legs
            .retain(|leg| !matches!(leg.arrival, Arrival::Refuted));
        let proven = self
            .legs
            .iter()
            .any(|leg| matches!(leg.arrival, Arrival::Proven));
        !proven && (self.legs.len() < LEGS_MAX || self.awaits_verdict())
    }

    fn awaits_verdict(&self) -> bool {
        self.legs
            .iter()
            .any(|leg| matches!(leg.arrival, Arrival::Awaited(_)))
    }

    /// Whether a sync at `now` sends the cancel again. A send with no verdict may still arrive.
    fn is_due(&self, now: Instant) -> bool {
        self.resent_at
            .is_none_or(|at| !self.awaits_verdict() && now.duration_since(at) >= RESEND_COOLDOWN)
    }
}

impl UnconfirmedCancels {
    /// List the cancel of `task_id` that this node just made.
    pub(crate) fn add(&mut self, task_id: TaskId, peer_key: AuthorKey, first_leg: Option<String>) {
        if self.cancels.len() >= tuning::TASKS_CAP {
            self.cancels.pop_front();
        }
        self.cancels.push_back(UnconfirmedCancel {
            task_id,
            peer_key,
            legs: first_leg
                .into_iter()
                .map(|id| Leg {
                    id,
                    arrival: Arrival::Unknown,
                })
                .collect(),
            resent_at: None,
        });
    }

    /// `peer_key` ended the task itself, so it needs no cancel.
    pub(crate) fn confirm_ended(&mut self, task_id: &TaskId, peer_key: &AuthorKey) {
        self.cancels
            .retain(|cancel| cancel.task_id != *task_id || cancel.peer_key != *peer_key);
    }

    /// `peer_key` sent a receipt for the frame `ref_id`.
    pub(crate) fn confirm_receipt(&mut self, ref_id: &str, peer_key: &AuthorKey) {
        self.cancels.retain(|cancel| {
            cancel.peer_key != *peer_key || !cancel.legs.iter().any(|leg| leg.id == ref_id)
        });
    }

    /// The cancel of `task_id` went out again at `at`, as the frame `id`.
    ///
    /// A cancel that is confirmed or forgotten, which a beat of the peer still asks for, has
    /// nothing to follow. The legs before this one stay listed: the peer answers only the one that
    /// arrives first.
    pub(crate) fn note_resent(
        &mut self,
        task_id: &TaskId,
        (id, delivered): (String, Delivered),
        at: Instant,
    ) {
        let Some(index) = self
            .cancels
            .iter()
            .position(|cancel| cancel.task_id == *task_id)
        else {
            return;
        };
        let cancel = &mut self.cancels[index];
        if !cancel.settle() {
            self.cancels.remove(index);
            return;
        }
        let arrival = match delivered {
            Delivered::Done => {
                self.cancels.remove(index);
                return;
            }
            Delivered::Pending(verdict) => Arrival::Awaited(verdict),
            _ => Arrival::Unknown,
        };
        cancel.resent_at = Some(at);
        if cancel.legs.len() < LEGS_MAX {
            cancel.legs.push(Leg { id, arrival });
        }
    }

    /// The tasks whose cancel a sync of `peer_key` sends again now.
    pub(crate) fn due_for(&mut self, peer_key: &AuthorKey, now: Instant) -> Vec<TaskId> {
        self.settle();
        let due = self
            .cancels
            .iter()
            .filter(|cancel| cancel.peer_key == *peer_key && cancel.is_due(now));
        due.map(|cancel| cancel.task_id.clone()).collect()
    }

    /// Keep only the cancels of the tasks that this node still knows.
    pub(crate) fn retain_known(&mut self, known: impl Fn(&TaskId) -> bool) {
        self.cancels.retain(|cancel| known(&cancel.task_id));
    }

    /// Settle every cancel. Polled, because a wait would stop the event loop.
    fn settle(&mut self) {
        self.cancels.retain_mut(UnconfirmedCancel::settle);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use habilis_network::ops::{Delivered, SendVerdict};
    use habilis_network::protocol::AuthorKey;
    use tokio::sync::oneshot;

    use super::{LEGS_MAX, RESEND_COOLDOWN, UnconfirmedCancels};
    use crate::a2a::{TaskId, tuning};

    fn bob() -> AuthorKey {
        AuthorKey::from([0xb0; 32])
    }

    fn carol() -> AuthorKey {
        AuthorKey::from([0xca; 32])
    }

    fn resent(leg: &str, verdict: oneshot::Receiver<SendVerdict>) -> (String, Delivered) {
        (leg.to_owned(), Delivered::Pending(verdict))
    }

    fn one_cancel() -> (UnconfirmedCancels, TaskId) {
        let mut cancels = UnconfirmedCancels::default();
        let task_id = TaskId::random();
        cancels.add(task_id.clone(), bob(), Some("leg-1".to_owned()));
        (cancels, task_id)
    }

    #[test]
    fn a_sync_repeats_the_cancels_of_its_own_peer_in_the_order_they_were_made() {
        let mut cancels = UnconfirmedCancels::default();
        let of_bob: Vec<TaskId> = (0..20).map(|_| TaskId::random()).collect();
        for task_id in &of_bob {
            cancels.add(task_id.clone(), bob(), None);
            cancels.add(TaskId::random(), carol(), None);
        }
        assert_eq!(
            cancels.due_for(&bob(), Instant::now()),
            of_bob,
            "carol's cancels are not bob's to hear"
        );
    }

    #[test]
    fn only_the_peer_of_the_task_confirms_its_cancel() {
        let now = Instant::now();
        let (mut cancels, task_id) = one_cancel();
        cancels.confirm_ended(&task_id, &carol());
        cancels.confirm_receipt("leg-1", &carol());
        cancels.confirm_receipt("leg-2", &bob());
        assert_eq!(
            cancels.due_for(&bob(), now),
            vec![task_id.clone()],
            "a third peer and a receipt for another frame prove nothing"
        );

        cancels.confirm_receipt("leg-1", &bob());
        assert!(
            cancels.due_for(&bob(), now).is_empty(),
            "the receipt shows that bob has the cancel"
        );

        let (mut ended, ended_id) = one_cancel();
        ended.confirm_ended(&ended_id, &bob());
        assert!(
            ended.due_for(&bob(), now).is_empty(),
            "bob ended the task, so there is nothing left to cancel"
        );
    }

    #[test]
    fn a_resend_waits_for_its_verdict_then_for_the_cooldown() {
        let start = Instant::now();
        let long_after = start + RESEND_COOLDOWN * 5;
        let (mut cancels, task_id) = one_cancel();
        let (verdict_tx, verdict) = oneshot::channel();
        cancels.note_resent(&task_id, resent("leg-2", verdict), start);
        assert!(
            cancels.due_for(&bob(), long_after).is_empty(),
            "a send with no verdict may still arrive, however long it takes"
        );

        verdict_tx
            .send(SendVerdict::NotDelivered("no dial".to_owned()))
            .expect("the list holds the receiver");
        assert!(
            cancels
                .due_for(&bob(), start + RESEND_COOLDOWN / 2)
                .is_empty(),
            "syncs in a row must not flood the peer"
        );
        assert_eq!(
            cancels.due_for(&bob(), start + RESEND_COOLDOWN),
            vec![task_id],
            "the send failed and the cooldown is over"
        );
    }

    /// A sweep, or a call whose leg did not leave, lists a cancel with no leg yet.
    #[test]
    fn a_receipt_for_a_resend_confirms_the_cancel() {
        let start = Instant::now();
        let mut cancels = UnconfirmedCancels::default();
        let task_id = TaskId::random();
        cancels.add(task_id.clone(), bob(), None);
        let (_verdict_tx, verdict) = oneshot::channel();
        cancels.note_resent(&task_id, resent("leg-2", verdict), start);
        cancels.confirm_receipt("leg-2", &bob());
        assert!(
            cancels
                .due_for(&bob(), start + RESEND_COOLDOWN * 5)
                .is_empty(),
            "bob has the cancel, before the send has a verdict"
        );
    }

    /// A beat that the peer sent before the cancel reached it makes this node send a copy, and the
    /// peer answers only the leg that came first.
    #[test]
    fn a_receipt_for_a_leg_that_a_copy_overtook_confirms_the_cancel() {
        let start = Instant::now();
        let (mut cancels, task_id) = one_cancel();
        let (_first_tx, first) = oneshot::channel();
        cancels.note_resent(&task_id, resent("leg-2", first), start);
        let (copy_tx, copy) = oneshot::channel();
        cancels.note_resent(&task_id, resent("leg-3", copy), start);
        copy_tx
            .send(SendVerdict::Unconfirmed("no answer".to_owned()))
            .expect("the list holds the receiver");
        cancels.confirm_receipt("leg-2", &bob());
        assert!(
            cancels
                .due_for(&bob(), start + RESEND_COOLDOWN * 5)
                .is_empty(),
            "bob has the cancel, and the copy told him nothing new"
        );
    }

    /// The beats of a peer ask for copies while no send has a verdict yet, and every send fails.
    #[test]
    fn a_leg_that_a_copy_overtook_does_not_count_once_it_provably_failed() {
        let start = Instant::now();
        let (mut cancels, task_id) = one_cancel();
        for _ in 0..10 {
            let mut verdicts = Vec::new();
            for copy in 0..LEGS_MAX - 1 {
                let (verdict_tx, verdict) = oneshot::channel();
                cancels.note_resent(&task_id, resent(&format!("copy-{copy}"), verdict), start);
                verdicts.push(verdict_tx);
            }
            for verdict_tx in verdicts {
                verdict_tx
                    .send(SendVerdict::NotDelivered("no dial".to_owned()))
                    .expect("the list holds the receiver");
            }
            assert_eq!(
                cancels.due_for(&bob(), start + RESEND_COOLDOWN),
                vec![task_id.clone()],
                "bob never got one, so the next sync must bring it"
            );
        }
    }

    /// No sync read the verdict before the beat came.
    #[test]
    fn a_copy_for_a_cancel_that_arrived_brings_nothing_back() {
        let start = Instant::now();
        let (mut cancels, task_id) = one_cancel();
        let (verdict_tx, verdict) = oneshot::channel();
        cancels.note_resent(&task_id, resent("leg-2", verdict), start);
        verdict_tx
            .send(SendVerdict::Delivered)
            .expect("the list holds the receiver");
        let (_copy_tx, copy) = oneshot::channel();
        cancels.note_resent(&task_id, resent("leg-3", copy), start);
        assert!(
            cancels.cancels.is_empty(),
            "the verdict is the proof, whatever becomes of the copy"
        );
    }

    #[test]
    fn beats_past_the_cap_add_no_leg() {
        let start = Instant::now();
        let (mut cancels, task_id) = one_cancel();
        let mut verdicts = Vec::new();
        for copy in 0..10 * LEGS_MAX {
            let (verdict_tx, verdict) = oneshot::channel();
            cancels.note_resent(&task_id, resent(&format!("copy-{copy}"), verdict), start);
            verdicts.push(verdict_tx);
        }
        assert_eq!(
            cancels.cancels[0].legs.len(),
            LEGS_MAX,
            "the list is bounded"
        );
        drop(verdicts);
        assert!(
            cancels.due_for(&bob(), start + RESEND_COOLDOWN).is_empty(),
            "nothing will prove any of them, so the syncs stop"
        );
    }

    #[test]
    fn a_cancel_that_nothing_ever_confirms_stops_going_out() {
        let (mut cancels, task_id) = one_cancel();
        let mut now = Instant::now();
        let mut resends = 0;
        for sync in 0..10 * LEGS_MAX {
            now += RESEND_COOLDOWN;
            for due in cancels.due_for(&bob(), now) {
                let (verdict_tx, verdict) = oneshot::channel();
                cancels.note_resent(&due, resent(&format!("copy-{sync}"), verdict), now);
                verdict_tx
                    .send(SendVerdict::Unconfirmed("no answer".to_owned()))
                    .expect("the list holds the receiver");
                resends += 1;
            }
        }
        assert_eq!(
            resends,
            LEGS_MAX - 1,
            "the first leg of {task_id} left at the call, and the others repeat it"
        );
    }

    #[test]
    fn a_cancel_that_provably_did_not_arrive_keeps_going_out() {
        let (mut cancels, task_id) = one_cancel();
        let mut now = Instant::now();
        for _ in 0..10 * LEGS_MAX {
            now += RESEND_COOLDOWN;
            assert_eq!(
                cancels.due_for(&bob(), now),
                vec![task_id.clone()],
                "bob still works on the task"
            );
            let (verdict_tx, verdict) = oneshot::channel();
            cancels.note_resent(&task_id, resent("copy", verdict), now);
            verdict_tx
                .send(SendVerdict::NotDelivered("no dial".to_owned()))
                .expect("the list holds the receiver");
        }
    }

    #[test]
    fn a_delivered_resend_confirms_the_cancel() {
        let start = Instant::now();
        let long_after = start + RESEND_COOLDOWN * 5;
        let (mut cancels, task_id) = one_cancel();
        let (verdict_tx, verdict) = oneshot::channel();
        cancels.note_resent(&task_id, resent("leg-2", verdict), start);
        verdict_tx
            .send(SendVerdict::Delivered)
            .expect("the list holds the receiver");
        assert!(
            cancels.due_for(&bob(), long_after).is_empty(),
            "the verdict is the proof"
        );

        let (mut at_once, done_id) = one_cancel();
        at_once.note_resent(&done_id, ("leg-2".to_owned(), Delivered::Done), start);
        assert!(
            at_once.due_for(&bob(), long_after).is_empty(),
            "a send that was done at the call needs no verdict"
        );
    }

    #[test]
    fn the_list_stops_at_its_cap_and_forgets_the_oldest() {
        let mut cancels = UnconfirmedCancels::default();
        let made: Vec<TaskId> = (0..10 * tuning::TASKS_CAP)
            .map(|_| TaskId::random())
            .collect();
        for task_id in &made {
            cancels.add(task_id.clone(), bob(), None);
        }
        assert_eq!(
            cancels.due_for(&bob(), Instant::now()),
            made[made.len() - tuning::TASKS_CAP..],
            "the newest cancels are the ones a peer most likely missed"
        );
    }
}
