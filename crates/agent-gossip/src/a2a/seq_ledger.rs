use crate::a2a::approval_verdict::ApprovedResult;
use crate::a2a::result_chain::{ResultChain, ResultGap};

/// The `mesh:seq` counters of one task on one node.
///
/// This node numbers its own legs, and the peer numbers its legs apart from that. An own leg takes
/// its seq when it is built. It takes its state when it was delivered, or when it is an end with an
/// unknown outcome. So `applied` can stay behind `sent`, and it never passes it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SeqLedger {
    sent: u64,
    applied: u64,
    taken_in: u64,
    /// The seq of the last own result that a leg in the record is or names. An end can name a result
    /// whose send fails after it: the peer can hold that end, so each later copy says the same.
    own_result: u64,
    /// The seq of the last own result that the record did not take, because its send failed or was not
    /// confirmed, and 0 for none. One is enough: an approval means the newest result.
    dropped_result: u64,
    /// The results of the peer. None has a seq above `taken_in`.
    results: ResultChain,
}

/// Whether a leg of the peer is new to this node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SeqVerdict {
    /// The seq is above each one that this node took in.
    New(u64),
    /// A leg that this node holds, one that arrives behind a newer one, or one with no seq.
    Replay,
}

impl SeqLedger {
    /// The seq of the last leg that this node sent. The opening of the initiator is 1 and each
    /// follow-up one more; the worker numbers its status and artifact legs from 1.
    pub(crate) fn sent(self) -> u64 {
        self.sent
    }

    /// The highest seq among the own legs that the record has taken. A beat, `GetTask` and an end
    /// state this one: they carry the state of the record, so the seq must be of that state too.
    pub(crate) fn applied(self) -> u64 {
        self.applied
    }

    /// The highest seq that this node took in from the peer.
    pub(crate) fn taken_in(self) -> u64 {
        self.taken_in
    }

    /// The seq for the next leg, or `None` when the task has used every seq. It consumes nothing,
    /// so a leg that fails before it leaves the node leaves the counter where it was.
    pub(crate) fn next(self) -> Option<u64> {
        self.sent.checked_add(1)
    }

    /// Count `seq` as sent: the leg that carries it is about to leave.
    pub(crate) fn send(&mut self, seq: u64) {
        self.sent = self.sent.max(seq);
    }

    /// Give `seq` back when the send returned an error before each shard of the leg was handed to the
    /// engine. The verdict of a shard that was handed over comes through its handle, and never as this
    /// error. The peer can hold some shards of that leg, but it never gets the rest: the shards enter the
    /// shard cache only when every one was sent, so no repair has them. So only 1 leg with this seq can
    /// arrive. It stays when a later leg took a higher one, and when the send of this one had an outcome:
    /// the record then holds its state, or knows it as dropped.
    pub(crate) fn give_back(&mut self, seq: u64) {
        if self.sent == seq && self.applied < seq && self.dropped_result < seq {
            self.sent = seq - 1;
        }
    }

    /// Take the state of the own leg `seq` into the record.
    pub(crate) fn apply(&mut self, seq: u64) {
        self.send(seq);
        self.applied = self.applied.max(seq);
    }

    /// Take a seq for an end that this node makes, and hold its state at once. An end must be
    /// stated, so a task that used every seq states the last one again; no task sends 2^64 legs.
    pub(crate) fn apply_next(&mut self) {
        self.apply(self.sent.saturating_add(1));
    }

    /// Hold the state of the last leg that was sent.
    pub(crate) fn apply_sent(&mut self) {
        self.applied = self.sent;
    }

    /// Judge a leg of the peer by its seq.
    pub(crate) fn judge(self, seq: Option<u64>) -> SeqVerdict {
        seq.filter(|seq| *seq > self.taken_in)
            .map_or(SeqVerdict::Replay, SeqVerdict::New)
    }

    /// Count `seq` of the peer as taken in.
    pub(crate) fn take_in(&mut self, seq: u64) {
        self.taken_in = self.taken_in.max(seq);
    }

    /// Take the own leg `seq` into the record, with the last result that it speaks of: a result is that
    /// one itself, and an end names it. 0 for none.
    pub(crate) fn apply_with_result(&mut self, seq: u64, result: u64) {
        self.apply(seq);
        self.own_result = self.own_result.max(result);
    }

    /// The seq of the last own result that the record knows of, and 0 for none.
    pub(crate) fn own_result(self) -> u64 {
        self.own_result
    }

    /// The record does not take the own result `seq`: its agent heard that the send went wrong.
    pub(crate) fn drop_result(&mut self, seq: u64) {
        self.dropped_result = seq;
    }

    /// The initiator wants more work, so no later approval means a result from before.
    pub(crate) fn forget_dropped_result(&mut self) {
        self.dropped_result = 0;
    }

    /// The dropped own result that `approved` names. A node of this version names only a result that it
    /// holds, so the result arrived, whatever its send said; a guess ends only the own task of that
    /// initiator. An approval with no name cannot say which result it means. A later leg in the record
    /// ended the review of the dropped result, and then its name means nothing.
    pub(crate) fn proven_result(self, approved: ApprovedResult) -> Option<u64> {
        let ApprovedResult::Seq(named) = approved else {
            return None;
        };
        (named == self.dropped_result && named > self.applied).then_some(named)
    }

    /// Take in the content of the result `seq` of the peer, which names the result `previous` before
    /// it. Says what [`ResultChain::receive`] says.
    pub(crate) fn take_in_result(
        &mut self,
        seq: u64,
        previous: Option<u64>,
    ) -> (bool, Option<ResultGap>) {
        self.take_in(seq);
        self.results.receive(seq, previous)
    }

    /// Count `seq` as taken in by a snapshot that shows a result in review. A snapshot carries no
    /// result, so this node still misses it.
    ///
    /// The seq is that of the result: while the worker is in review, the last leg that its record
    /// took is its last result.
    pub(crate) fn miss_result(&mut self, seq: u64) {
        self.take_in(seq);
        self.results.miss(seq);
    }

    /// Count the end `seq` of the peer as taken in. It names `last` as its last result.
    pub(crate) fn take_in_end(&mut self, seq: u64, last: Option<u64>) {
        self.take_in(seq);
        self.results.end_names(last.unwrap_or_default());
    }

    /// Whether the content of the result `seq` is not here. Its leg is then no replay, whatever
    /// arrived since.
    pub(crate) fn misses_result(self, seq: Option<u64>) -> bool {
        seq.is_some_and(|seq| !self.results.holds(seq))
    }

    pub(crate) fn results(self) -> ResultChain {
        self.results
    }

    /// The agent hears of each missing result now.
    pub(crate) fn tell_results(&mut self) -> Option<ResultGap> {
        let gap = self.results.untold_gap();
        self.results.tell();
        gap
    }
}

#[cfg(any(test, kani))]
impl SeqLedger {
    /// A ledger in the middle of a task.
    pub(crate) fn at((sent, applied): (u64, u64), taken_in: u64) -> Self {
        assert!(applied <= sent, "a record holds no state that was not sent");
        Self {
            sent,
            applied,
            taken_in,
            own_result: 0,
            dropped_result: 0,
            results: ResultChain::default(),
        }
    }
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use super::{SeqLedger, SeqVerdict};

    #[test]
    fn a_leg_that_did_not_leave_gives_its_seq_back() {
        let mut ledger = SeqLedger::at((3, 3), 0);
        ledger.send(4);
        ledger.give_back(4);
        assert_eq!(ledger.next(), Some(4), "the next leg takes the same seq");
    }

    #[test]
    fn a_seq_below_a_later_one_is_not_given_back() {
        let mut ledger = SeqLedger::at((3, 2), 0);
        ledger.send(5);
        ledger.give_back(4);
        assert_eq!(ledger.sent(), 5, "the later leg holds the counter");
    }

    #[test]
    fn a_seq_whose_state_is_held_is_not_given_back() {
        let mut ledger = SeqLedger::at((4, 3), 0);
        ledger.apply(4);
        ledger.give_back(4);
        assert_eq!(
            (ledger.sent(), ledger.applied()),
            (4, 4),
            "a record cannot state a seq that a later leg takes again"
        );
    }

    /// The next leg has a send error behind a result that was dropped: it gives back only its own seq.
    #[test]
    fn a_dropped_result_keeps_its_seq() {
        let mut ledger = SeqLedger::at((4, 3), 0);
        ledger.drop_result(4);
        ledger.send(5);
        ledger.give_back(5);
        ledger.give_back(4);
        assert_eq!(
            ledger.sent(),
            4,
            "a later leg would take the seq of a result that the peer can hold"
        );
    }

    #[test]
    fn an_end_of_this_node_takes_a_seq_of_its_own() {
        let mut ledger = SeqLedger::at((4, 2), 0);
        ledger.apply_next();
        assert_eq!(
            (ledger.sent(), ledger.applied()),
            (5, 5),
            "the peer can hold seq 4 from the leg in flight"
        );
    }

    #[test]
    fn a_leg_of_the_peer_is_new_only_above_the_last_one() {
        let mut ledger = SeqLedger::at((9, 9), 2);
        assert_eq!(ledger.judge(Some(3)), SeqVerdict::New(3), "3 is above 2");
        assert_eq!(ledger.judge(Some(2)), SeqVerdict::Replay, "2 is held");
        assert_eq!(ledger.judge(None), SeqVerdict::Replay, "no seq is no news");
        ledger.take_in(1);
        assert_eq!(ledger.taken_in(), 2, "a late leg moves nothing back");
    }
}
