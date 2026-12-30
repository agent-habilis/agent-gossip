/// The `mesh:seq` counters of one task on one node.
///
/// This node numbers its own legs, and the peer numbers its legs apart from that. An own leg takes
/// its seq when it is built and its state when it has been delivered, so `applied` can stay behind
/// `sent` while a leg is in flight, and it never passes it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SeqLedger {
    sent: u64,
    applied: u64,
    taken_in: u64,
    /// The newest result of the peer that this node knows of. Its seq is never above `taken_in`.
    result: LastResult,
}

/// The newest result of the worker, as the initiator knows it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum LastResult {
    #[default]
    None,
    /// The result with this seq arrived, so an approval can name it.
    Held(u64),
    /// A snapshot showed the result with this seq in review, and its content never arrived.
    Missing(u64),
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
    /// arrive. It stays when a later leg took a higher one, and when the record already holds the state of
    /// this one.
    pub(crate) fn give_back(&mut self, seq: u64) {
        if self.sent == seq && self.applied < seq {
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

    /// Count the result `seq` of the peer as taken in: this node holds the content of the result
    /// that the task waits on.
    pub(crate) fn take_in_result(&mut self, seq: u64) {
        self.take_in(seq);
        self.result = LastResult::Held(seq);
    }

    /// Count `seq` as taken in by a snapshot that shows a result in review. A snapshot carries no
    /// result, so this node still misses it.
    ///
    /// The seq is that of the result: while the worker is in review, the last leg that its record
    /// took is its last result.
    pub(crate) fn miss_result(&mut self, seq: u64) {
        self.take_in(seq);
        self.result = LastResult::Missing(seq);
    }

    /// Whether `seq` is that of the missing result. Its leg is no replay, whatever arrived since.
    pub(crate) fn is_missing_result(self, seq: Option<u64>) -> bool {
        seq.is_some_and(|seq| self.result == LastResult::Missing(seq))
    }

    /// The seq of the newest result, when this node holds its content: what an approval names.
    pub(crate) fn held_result(self) -> Option<u64> {
        match self.result {
            LastResult::Held(seq) => Some(seq),
            LastResult::None | LastResult::Missing(_) => None,
        }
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
            result: LastResult::None,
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
