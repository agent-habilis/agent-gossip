/// Losses that wait above the first one. A sign comes within about 1 beat, so 5 open losses in 1 task
/// are rare. At the cap the agent hears of them at once, and the first one gives its place to a new
/// result.
const RUN_CAP: usize = 4;

/// Results with no loss between them: each one above `named`, up to `last`, is here. `named` is the
/// result before them, which is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    last: u64,
    named: u64,
}

impl Run {
    fn holds(self, seq: u64) -> bool {
        self.named < seq && seq <= self.last
    }

    /// Whether 1 run starts where the other one ends, so that no result is missing between them.
    fn touches(self, other: Self) -> bool {
        self.named == other.last || other.named == self.last
    }

    fn join(self, other: Self) -> Self {
        Self {
            last: self.last.max(other.last),
            named: self.named.min(other.named),
        }
    }
}

/// The results of a worker, as the initiator knows them. Each result names the one before it, so a
/// lost one shows as a hole.
///
/// A hole is a seq above the floor that a run names, or the newest one, whose content is not here.
/// The hole of a snapshot leaves the set when a newer result names another one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ResultChain {
    /// Every result up to this seq is here, or was given up after its sign.
    floor: u64,
    /// The highest seq of a result that this node knows of.
    newest: u64,
    /// The mark of the last sign. A sign asks for a range, so it covers each hole up to here, a hole that
    /// shows later too.
    told: u64,
    /// The mark of the last sign that is answered: a result that is newer than each one before it became
    /// known after the sign. It counts even if the worker sent it before the sign, because nothing says
    /// when that was.
    answered: u64,
    /// The results above the floor. No 2 runs touch.
    runs: [Option<Run>; RUN_CAP],
}

/// What the agent must ask for: every result after `after`. `missing` is the first one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ResultGap {
    pub(crate) missing: u64,
    pub(crate) after: u64,
}

impl ResultChain {
    /// Take in the result `seq`, which names the result `named` before it. Says whether its content is
    /// news, and which gap the agent must hear of before it.
    ///
    /// The gap is there when the result found no place at a full chain. The sign covers the result too, so
    /// only a later one answers it. A late result can still have no place after the sign: it is no news
    /// then, because the sign asks for it.
    pub(crate) fn receive(&mut self, seq: u64, named: Option<u64>) -> (bool, Option<ResultGap>) {
        if self.holds(seq) {
            return (false, None);
        }
        // A result that names an earlier one than this node knows of closes no hole by that: only the
        // content does. A worker that names nothing claims no loss.
        let known = self.known_below(seq);
        let run = Run {
            last: seq,
            named: named
                .filter(|named| *named < seq)
                .map_or(known, |named| named.max(known)),
        };
        self.know(seq);
        if self.place(run) {
            return (true, None);
        }
        let Some(gap) = self.untold_gap() else {
            return (false, None);
        };
        self.tell();
        (self.place(run), Some(gap))
    }

    /// The result `seq` exists, here or not. A newer one than before answers each sign.
    fn know(&mut self, seq: u64) {
        if seq > self.newest {
            self.answered = self.told;
            self.newest = seq;
        }
    }

    /// Put the results of `run` in the chain, and say whether there was a place. With none, the chain
    /// stays as it is.
    fn place(&mut self, mut run: Run) -> bool {
        for slot in &mut self.runs {
            if let Some(near) = slot.take_if(|other| other.touches(run)) {
                run = run.join(near);
            }
        }
        self.store(run)
    }

    /// A snapshot shows the result `seq` in review, without its content. Its notice tells the agent.
    pub(crate) fn miss(&mut self, seq: u64) {
        self.know(seq);
        self.tell();
    }

    /// An end names the last result of the worker. The sign waits, because the end can overtake it.
    pub(crate) fn end_names(&mut self, seq: u64) {
        self.know(seq);
    }

    /// The agent hears of each hole now.
    pub(crate) fn tell(&mut self) {
        self.told = self.newest;
    }

    /// The first hole, when the agent does not know of each one.
    pub(crate) fn untold_gap(self) -> Option<ResultGap> {
        self.gap()
            .filter(|_| self.holes().any(|hole| hole > self.told))
    }

    /// The first hole.
    pub(crate) fn gap(self) -> Option<ResultGap> {
        self.holes().min().map(|missing| ResultGap {
            missing,
            after: self.floor,
        })
    }

    /// The result that an approval means: the newest one, when the worker answered for each hole. A
    /// newest result that is not here is a hole that nobody answered for.
    pub(crate) fn approvable(self) -> Option<u64> {
        let is_open = self.holes().all(|hole| hole <= self.answered);
        Some(self.newest).filter(|newest| *newest > 0 && is_open)
    }

    /// The seq of the newest result that this node knows of.
    pub(crate) fn newest(self) -> u64 {
        self.newest
    }

    /// Whether the content of the result `seq` is here, or was given up.
    pub(crate) fn holds(self, seq: u64) -> bool {
        seq <= self.floor || self.held_runs().any(|run| run.holds(seq))
    }

    /// Whether the result `seq`, which is not here, can come right after `named`: this node knows of no
    /// result between them.
    pub(crate) fn fits(self, seq: u64, named: u64) -> bool {
        named >= self.known_below(seq)
    }

    fn held_runs(self) -> impl Iterator<Item = Run> {
        self.runs.into_iter().flatten()
    }

    fn holes(self) -> impl Iterator<Item = u64> {
        let newest = Some(self.newest).filter(|newest| !self.holds(*newest));
        self.held_runs().map(|run| run.named).chain(newest)
    }

    /// The highest seq below `seq` of a result that this node knows of.
    fn known_below(self, seq: u64) -> u64 {
        let of_runs = self.held_runs().flat_map(|run| [run.last, run.named]);
        let known = of_runs.chain([self.newest]).filter(|known| *known < seq);
        known.fold(self.floor, u64::max)
    }

    /// Put a run that touches no other one in its place, and say whether there is one.
    fn store(&mut self, run: Run) -> bool {
        if run.named == self.floor {
            self.floor = run.last;
            return true;
        }
        // A result below the newest one of the sign may push no hole out: it could open the approval
        // with no answer to the sign. The newest one itself may, when only a snapshot showed it.
        let first = self.held_runs().map(|held| held.named).min();
        let may_push = run.last >= self.told && first.is_some_and(|hole| hole <= self.told);
        if may_push && self.runs.iter().all(Option::is_some) {
            self.give_up_first_hole();
        }
        let free = self.runs.iter_mut().find(|slot| slot.is_none());
        free.map(|slot| *slot = Some(run)).is_some()
    }

    fn give_up_first_hole(&mut self) {
        let first = self
            .runs
            .iter_mut()
            .min_by_key(|slot| slot.map(|run| run.named));
        if let Some(run) = first.and_then(Option::take) {
            self.floor = run.last;
        }
    }
}

/// The rules of each state. The proofs start from any state that fits them, so each way to make a
/// state must keep them.
#[cfg(any(test, kani))]
impl ResultChain {
    /// The floor and the sign never pass the newest result, only a newer result answers a sign, and the
    /// runs lie above the floor with a hole between each 2 of them.
    fn is_valid(self) -> bool {
        let is_run_valid =
            |run: Run| self.floor < run.named && run.named < run.last && run.last <= self.newest;
        self.floor <= self.newest
            && self.answered <= self.told
            && self.told <= self.newest
            && (self.told == self.newest || self.answered == self.told)
            && (self.answered < self.newest || self.newest == 0)
            && self.held_runs().all(is_run_valid)
            && self.are_runs_apart()
    }

    fn are_runs_apart(self) -> bool {
        (0..RUN_CAP).all(|place| {
            let earlier = || self.runs[..place].iter().flatten();
            let is_apart =
                |run: Run| earlier().all(|other| run.last < other.named || other.last < run.named);
            self.runs[place].is_none_or(is_apart)
        })
    }
}

#[cfg(kani)]
pub(crate) mod proofs;

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{ResultChain, ResultGap, Run};

    const LEGS: u64 = 4;
    const EVENTS: usize = 9;

    fn chain_after(results: &[(u64, u64)]) -> ResultChain {
        let mut chain = ResultChain::default();
        for (seq, named) in results {
            assert!(chain.receive(*seq, Some(*named)).0, "{seq} arrives 1 time");
        }
        chain
    }

    #[test]
    fn a_lost_first_result_closes_the_approval_until_the_worker_answers() {
        let mut chain = chain_after(&[(3, 2)]);
        let gap = ResultGap {
            missing: 2,
            after: 0,
        };
        assert_eq!(chain.approvable(), None, "result 2 is lost");
        assert_eq!(chain.untold_gap(), Some(gap), "the agent must hear of it");
        chain.tell();
        assert_eq!(chain.untold_gap(), None, "the agent hears of it 1 time");
        assert_eq!(chain.approvable(), None, "the sign is no answer");
        assert!(chain.receive(4, Some(3)).0, "the worker sends it all again");
        assert_eq!(chain.approvable(), Some(4), "the answer came");
    }

    #[test]
    fn a_worker_that_names_nothing_claims_no_loss() {
        let mut chain = ResultChain::default();
        for seq in [2, 5, 9] {
            assert!(chain.receive(seq, None).0, "{seq} is new");
            assert_eq!(chain.approvable(), Some(seq), "as with no chain at all");
        }
    }

    #[test]
    fn a_name_that_is_not_before_its_result_claims_no_loss() {
        for bad in [3, 4, u64::MAX] {
            let mut chain = ResultChain::default();
            assert!(chain.receive(3, Some(bad)).0, "the content is news");
            assert_eq!(chain.approvable(), Some(3), "named {bad}");
        }
    }

    #[test]
    fn a_missing_result_of_a_snapshot_is_told_and_the_next_result_opens_the_approval() {
        let mut chain = chain_after(&[(2, 0)]);
        chain.miss(3);
        assert_eq!(
            chain.untold_gap(),
            None,
            "the snapshot has a notice of its own"
        );
        assert_eq!(chain.approvable(), None, "nobody read result 3");
        let mut late = chain;
        assert!(late.receive(3, Some(2)).0, "its only copy is news");
        assert_eq!(late.approvable(), Some(3), "it is here now");
        assert!(chain.receive(4, Some(3)).0, "the worker sends it again");
        assert_eq!(chain.approvable(), Some(4), "the answer came");
    }

    #[test]
    fn an_end_that_overtakes_its_result_shows_the_gap_until_the_result_comes() {
        let mut chain = ResultChain::default();
        chain.end_names(0);
        assert_eq!(chain.gap(), None, "the worker sent no result");
        chain.end_names(2);
        let gap = chain.untold_gap().expect("the agent does not know yet");
        assert_eq!(gap.missing, 2, "the result did not arrive");
        assert!(chain.receive(2, Some(0)).0, "it was only slow");
        assert_eq!(chain.gap(), None, "nothing is missing any more");
        chain.end_names(1);
        assert_eq!(chain.approvable(), Some(2), "an end takes no result back");
    }

    /// The end names result 10, which the agent does not know of yet, and 11 overtakes it.
    #[test]
    fn a_result_behind_an_end_that_names_a_lost_one_opens_no_approval() {
        let mut chain = full_chain();
        chain.end_names(10);
        let (is_news, sign) = chain.receive(11, Some(10));
        let missing = sign.map(|gap| gap.missing);
        assert_eq!((is_news, missing), (true, Some(2)), "the losses come first");
        assert_eq!(chain.approvable(), None, "nobody answered the sign");
    }

    /// Results 2 and 3 are slow, and 4 overtakes them.
    #[test]
    fn results_in_the_order_c_a_b_are_all_news_and_leave_no_gap() {
        let chain = chain_after(&[(4, 3), (2, 0), (3, 2)]);
        assert_eq!(chain.gap(), None, "every result is here");
        assert_eq!(chain.approvable(), Some(4), "the last one is approved");
    }

    #[test]
    fn a_late_result_names_only_a_result_that_is_not_here() {
        let mut chain = chain_after(&[(3, 2), (5, 4), (4, 3)]);
        let gap = chain.gap().expect("result 2 is lost");
        assert_eq!(gap.missing, 2, "3 and 4 are here");
        assert!(chain.receive(2, Some(0)).0, "the first one is only late");
        assert_eq!(chain.approvable(), Some(5), "the chain is complete");
    }

    /// Nothing is lost: result 2 is slow, the agent approves too early, and 4 was on its way.
    #[test]
    fn a_result_that_is_slower_than_the_answer_still_reaches_the_agent() {
        let mut chain = chain_after(&[(3, 2)]);
        chain.tell();
        assert!(chain.receive(4, Some(3)).0, "4 was on its way");
        assert_eq!(chain.approvable(), Some(4), "the agent knows of the hole");
        assert!(chain.receive(2, Some(0)).0, "the content of 2 is news");
        assert_eq!(chain.gap(), None, "nothing is missing any more");
    }

    /// 4 losses that nobody told, and a fifth one. The agent hears of them before it gets result 11,
    /// which is no answer.
    #[test]
    fn a_new_result_at_a_full_chain_comes_after_the_sign_and_opens_no_approval() {
        let mut chain = full_chain();
        let gap = ResultGap {
            missing: 2,
            after: 0,
        };
        assert_eq!(
            chain.receive(11, Some(10)),
            (true, Some(gap)),
            "the sign comes first"
        );
        assert_eq!(
            chain.receive(11, Some(10)),
            (false, None),
            "a replay is no news"
        );
        assert_eq!(chain.approvable(), None, "the worker answered nothing yet");
        assert_eq!(chain.untold_gap(), None, "1 sign covers all of them");
        assert_eq!(chain.receive(13, Some(11)), (true, None), "the answer");
        assert_eq!(chain.approvable(), Some(13), "the worker heard of the sign");
    }

    /// The proofs use 16 values for a seq. That is sound only while the chain compares seqs and does no
    /// arithmetic on them, so the same history on far seqs must give the same answers.
    #[test]
    fn only_the_order_of_the_seqs_counts() {
        const LAST: u64 = 16;
        let far = |seq: u64| match seq {
            0 => 0,
            _ => u64::MAX - 7 * (LAST - seq),
        };
        let near = answers(|seq| seq);
        let expected = near
            .iter()
            .map(|(is_news, approvable, gap)| (*is_news, approvable.map(far), gap.map(far)));
        let expected: Vec<_> = expected.collect();
        assert_eq!(
            answers(far),
            expected,
            "the chain reads a seq as a number, so the proofs miss states"
        );
    }

    /// For each leg of 1 history, with its seqs from `seq_of`: whether it is news, what an approval
    /// means then, and the first result that is missing.
    fn answers(seq_of: impl Fn(u64) -> u64) -> Vec<(bool, Option<u64>, Option<u64>)> {
        let legs = [
            (1, 0),
            (3, 2),
            (5, 4),
            (7, 6),
            (9, 8),
            (11, 10),
            (3, 2),
            (12, 11),
            (2, 1),
            (4, 3),
            (14, 13),
            (13, 12),
            (16, 14),
        ];
        let mut chain = ResultChain::default();
        let mut answer = |(seq, named): (u64, u64)| {
            let is_news = chain.receive(seq_of(seq), Some(seq_of(named))).0;
            let missing = chain.gap().map(|gap| gap.missing);
            (is_news, chain.approvable(), missing)
        };
        legs.map(&mut answer).to_vec()
    }

    /// Result 11 loses nothing after 9, so it needs no place of its own.
    #[test]
    fn a_result_that_joins_a_run_needs_no_sign_at_a_full_chain() {
        let mut chain = full_chain();
        assert_eq!(
            chain.receive(11, Some(9)),
            (true, None),
            "the beat gives the sign"
        );
        assert_eq!(chain.approvable(), None, "4 losses are open");
        assert!(chain.untold_gap().is_some(), "the agent does not know yet");
    }

    /// No result names 6, so it joins no run. The sign covers it, so it is not shown.
    #[test]
    fn a_late_result_with_no_place_is_no_news_after_the_sign() {
        let mut chain = chain_after(&[(4, 3), (8, 7), (12, 11), (16, 15)]);
        let (is_news, sign) = chain.receive(6, Some(5));
        assert!(!is_news, "it has no place");
        let gap = sign.expect("the agent did not know of a loss");
        assert_eq!((gap.missing, gap.after), (3, 0), "the sign covers result 6");
        assert_eq!(
            chain.receive(6, Some(5)),
            (false, None),
            "a replay is no news"
        );
        assert_eq!(chain.approvable(), None, "a late result is no answer");
    }

    /// The agent heard that 1 is missing, and 2 answered that. A snapshot shows 3 before 3 arrives.
    #[test]
    fn a_loss_that_was_answered_stays_closed_after_a_snapshot() {
        let mut chain = ResultChain::default();
        chain.miss(1);
        assert!(chain.receive(2, Some(1)).0, "the answer");
        assert_eq!(chain.approvable(), Some(2), "the worker heard of the sign");
        chain.miss(3);
        assert_eq!(chain.approvable(), None, "nobody read result 3");
        assert!(chain.receive(3, Some(2)).0, "it was only slow");
        assert_eq!(chain.approvable(), Some(3), "result 1 was answered for");
    }

    /// The agent hears that 1 is missing. A snapshot shows 2, which is the answer, and then 2 arrives.
    #[test]
    fn an_answer_that_a_snapshot_shows_first_is_an_answer() {
        let mut chain = ResultChain::default();
        chain.miss(1);
        chain.miss(2);
        assert_eq!(chain.approvable(), None, "nobody read result 2");
        assert!(chain.receive(2, Some(1)).0, "it was only slow");
        assert_eq!(
            chain.approvable(),
            Some(2),
            "the worker sent it after result 1"
        );
    }

    /// The sign asked for each result up to 9, so for 6 too, which only shows later.
    #[test]
    fn a_hole_that_shows_inside_the_range_of_a_sign_is_told() {
        let mut chain = chain_after(&[(5, 4)]);
        chain.tell();
        assert!(chain.receive(9, Some(8)).0, "the answer to the first sign");
        chain.tell();
        assert!(
            chain.receive(10, Some(9)).0,
            "the answer to the second sign"
        );
        assert!(chain.receive(7, Some(6)).0, "it comes late, and it is news");
        assert_eq!(chain.untold_gap(), None, "the second sign asked for 6");
        assert_eq!(
            chain.approvable(),
            Some(10),
            "10 is the answer to that sign"
        );
    }

    /// A snapshot shows result 12, and 11 before it is lost too. The content of 12 is still news.
    #[test]
    fn the_newest_result_has_a_place_at_a_full_chain() {
        let mut chain = full_chain();
        chain.miss(12);
        assert_eq!(
            chain.receive(12, Some(11)),
            (true, None),
            "the agent waits for it"
        );
        let missing = chain.gap().map(|gap| gap.missing);
        assert_eq!(missing, Some(4), "the first loss gave its place to 12");
        assert_eq!(chain.approvable(), None, "it is no answer to the sign");
        assert!(chain.receive(13, Some(12)).0, "the answer");
        assert_eq!(chain.approvable(), Some(13), "the worker heard of the sign");
    }

    /// The agent knows of each loss, and 12 came after the sign. Result 2 comes late and has no place.
    #[test]
    fn a_late_result_with_no_place_and_no_sign_changes_nothing() {
        let mut chain = chain_after(&[(5, 3), (7, 6), (9, 8), (11, 10)]);
        chain.tell();
        assert!(chain.receive(12, Some(11)).0, "the answer to the sign");
        let before = chain;
        assert_eq!(
            chain.receive(2, Some(1)),
            (false, None),
            "the sign asked for it"
        );
        assert_eq!(chain, before, "no sign goes out, so no mark moves");
    }

    /// A late result that fills a known hole has a place at a full chain too.
    #[test]
    fn each_known_hole_takes_its_result_at_a_full_chain() {
        let mut told = full_chain();
        told.tell();
        for (before, late) in [full_chain(), told]
            .into_iter()
            .flat_map(|chain| [2, 4, 6, 8].map(|late| (chain, late)))
        {
            let mut chain = before;
            assert_eq!(chain.receive(late, Some(late - 1)), (true, None), "{late}");
            let again = chain.receive(late, Some(late - 1));
            assert_eq!(again, (false, None), "a replay of {late} reaches nobody");
            assert_eq!(chain.approvable(), None, "the other losses are open");
        }
    }

    /// 1 loss takes 1 place, whatever comes after it.
    #[test]
    fn a_loss_stays_open_behind_any_number_of_results() {
        let mut chain = chain_after(&[(3, 2)]);
        for seq in 4..40 {
            assert_eq!(
                chain.receive(seq, Some(seq - 1)),
                (true, None),
                "{seq} is new"
            );
            assert_eq!(chain.approvable(), None, "nobody told the agent of 2");
        }
        assert!(chain.receive(2, Some(0)).0, "the hole is still open");
        assert_eq!(chain.approvable(), Some(39), "nothing is missing any more");
    }

    /// 10 times the cap: the chain holds the last losses, and each result is news 1 time.
    #[test]
    fn a_chain_far_past_its_cap_still_takes_each_new_result() {
        let mut chain = ResultChain::default();
        for loss in 1..=40 {
            let seq = 2 * loss + 1;
            assert!(
                chain.receive(seq, Some(seq - 1)).0,
                "the agent never saw {seq}"
            );
            assert!(!chain.receive(seq, Some(seq - 1)).0, "{seq} is a replay");
            assert_eq!(chain.approvable(), None, "no answer came");
        }
    }

    /// Result 12 names 7, and 9 is here: the name is wrong. Both holes stay open.
    #[test]
    fn a_name_below_a_known_result_closes_no_hole() {
        let mut chain = chain_after(&[(7, 6), (9, 8)]);
        assert!(
            !chain.fits(12, 7) && chain.fits(12, 9),
            "9 came between them"
        );
        assert!(chain.receive(12, Some(7)).0, "the agent never saw it");
        let missing: Vec<u64> = chain.holes().collect();
        assert_eq!(missing, [6, 8], "only the content closes a hole");
        assert!(chain.receive(8, Some(7)).0, "the content is not here yet");
    }

    fn full_chain() -> ResultChain {
        chain_after(&[(3, 2), (5, 4), (7, 6), (9, 8)])
    }

    /// A worker that names nothing claims no loss, so its result also closes none.
    #[test]
    fn a_result_with_no_name_gives_up_no_hole() {
        let mut chain = chain_after(&[(3, 2), (6, 5)]);
        assert!(chain.receive(4, None).0, "its content is new");
        let gap = chain.gap().expect("result 2 is still lost");
        assert_eq!((gap.missing, gap.after), (2, 0), "4 says nothing about 2");
        assert!(chain.receive(2, Some(0)).0, "it was only slow");
        let next = chain.gap().expect("result 5 is still lost");
        assert_eq!((next.missing, next.after), (5, 4), "2, 3 and 4 are here");
    }

    /// Result 5 says that 2 came before it, so 3 is no result. A send that failed on the side of the
    /// worker, and arrived all the same, looks like this: its agent heard of the failure and sent the
    /// content again.
    #[test]
    fn a_result_that_a_later_one_excludes_is_dropped_when_it_comes_after_it() {
        let later = Run { last: 5, named: 2 };
        assert!(later.holds(3), "the worker contradicts itself");

        let mut chain = chain_after(&[(2, 0), (5, 2)]);
        assert!(!chain.receive(3, Some(2)).0, "it reads as a replay");
        assert_eq!(chain.gap(), None, "and it gives no sign");
        assert_eq!(chain.approvable(), Some(5), "the approval stays open");

        let mut in_order = chain_after(&[(2, 0), (3, 2)]);
        assert!(
            in_order.receive(5, Some(2)).0,
            "in the order of the seqs, both are news"
        );
    }

    /// Result 5 names 2, and 3 names 0. One of the 2 is wrong, so the hole stays open: a sign too many
    /// costs a question, and a sign too few costs a result.
    #[test]
    fn a_worker_that_contradicts_itself_closes_no_hole() {
        let mut chain = chain_after(&[(5, 2)]);
        assert!(
            !chain.receive(3, Some(0)).0,
            "result 5 says that 3 is no result"
        );
        let gap = chain.gap().expect("result 2 is not here");
        assert_eq!(gap.missing, 2, "the agent hears of it");
    }

    /// The 6 orders of 3 results, with each set of them lost.
    #[test]
    fn three_results_in_each_order_open_the_approval_only_when_none_is_lost() {
        let results = [(2, 0), (3, 2), (4, 3)];
        let orders = [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ];
        for order in orders {
            for lost in 0..8_usize {
                let arrives = |place: &usize| lost >> place & 1 == 0;
                let here: Vec<usize> = order.into_iter().filter(arrives).collect();
                let legs: Vec<(u64, u64)> = here.iter().map(|place| results[*place]).collect();
                let newest = here.iter().max().copied();
                let is_whole = newest.is_some_and(|last| here.len() == last + 1);
                let expected = newest.filter(|_| is_whole).map(|last| results[last].0);
                assert_eq!(chain_after(&legs).approvable(), expected, "{legs:?}");
            }
        }
    }

    /// The history in plain sets, with no floor and no cap.
    #[derive(Default)]
    struct Model {
        arrived: BTreeSet<u64>,
        newest: u64,
        /// The newest result at the time of each sign.
        signs: Vec<u64>,
    }

    impl Model {
        /// The holes, when leg `seq` names `names[seq]`.
        fn holes(&self, names: &[u64]) -> BTreeSet<u64> {
            let before = self.arrived.iter().map(|seq| names[place(*seq)]);
            let known = before.chain([self.newest]);
            known
                .filter(|seq| *seq > 0 && !self.arrived.contains(seq))
                .collect()
        }

        /// 1 sign asked for the hole, and the worker has a result after that sign.
        fn is_closed(&self, hole: u64) -> bool {
            let mut signs = self.signs.iter();
            signs.any(|mark| hole <= *mark && *mark < self.newest)
        }

        fn approvable(&self, names: &[u64]) -> Option<u64> {
            let is_answered = self.holes(names).iter().all(|hole| self.is_closed(*hole));
            let is_here = self.arrived.contains(&self.newest);
            (is_here && is_answered).then_some(self.newest)
        }
    }

    /// The snapshot of 2 answers the sign for 1. Its own sign has the mark 2, so that one is open.
    #[test]
    fn the_model_closes_a_hole_only_by_a_newer_result_than_the_sign() {
        let mut model = Model {
            newest: 1,
            signs: vec![1],
            ..Model::default()
        };
        assert!(!model.is_closed(1), "the sign for 1 has no answer yet");
        model.newest = 2;
        model.signs.push(2);
        model.arrived.insert(2);
        assert!(
            model.is_closed(1) && !model.is_closed(2),
            "the mark of the second one is 2"
        );
        assert_eq!(model.approvable(&[0, 0, 1]), Some(2), "2 is here");
    }

    fn place(seq: u64) -> usize {
        usize::try_from(seq).expect("a test uses small seqs")
    }

    /// What each leg of the worker names, and 0 for a check-in, which takes a seq too.
    fn names_of(kinds: usize, legs: u64) -> (Vec<u64>, Vec<bool>) {
        let (mut names, mut is_result, mut last) = (vec![0], vec![false], 0);
        for seq in 1..=legs {
            let result = kinds >> (seq - 1) & 1 == 1;
            names.push(if result { last } else { 0 });
            is_result.push(result);
            last = if result { seq } else { last };
        }
        (names, is_result)
    }

    /// Every sequence of 5 events on 4 legs, each a result or a check-in: a leg arrives, a snapshot
    /// shows it, or the agent is told.
    #[test]
    fn the_chain_agrees_with_the_plain_history() {
        assert!(
            ResultChain::default().is_valid(),
            "the proofs start from it"
        );
        let (mut opened, mut answered) = (0, 0);
        for kinds in 0..1 << LEGS {
            let (names, is_result) = names_of(kinds, LEGS);
            for code in 0..EVENTS.pow(5) {
                let (is_open, has_hole) = run_history(code, (&names, &is_result));
                opened += usize::from(is_open);
                answered += usize::from(is_open && has_hole);
            }
        }
        assert!(
            opened > answered && answered > 0,
            "both ways to open it occur"
        );
    }

    /// Run the 5 events of `code`, and give whether the approval is open at the end, and whether a
    /// result is missing then. Both are compared with the model after each event.
    fn run_history(code: usize, legs: (&[u64], &[bool])) -> (bool, bool) {
        let names = legs.0;
        let mut chain = ResultChain::default();
        let mut model = Model::default();
        let mut rest = code;
        for _ in 0..5 {
            step(&mut chain, &mut model, rest % EVENTS, legs);
            assert!(chain.is_valid(), "a proof would not start from {chain:?}");
            rest /= EVENTS;
            let missing = model.holes(names).first().copied();
            assert_eq!(
                chain.approvable(),
                model.approvable(names),
                "{names:?} {code}"
            );
            assert_eq!(
                chain.gap().map(|gap| gap.missing),
                missing,
                "{names:?} {code}"
            );
        }
        (chain.approvable().is_some(), chain.gap().is_some())
    }

    /// Event 0 tells the agent. Then each leg has 2 events: it arrives, or a snapshot shows it.
    fn step(
        chain: &mut ResultChain,
        model: &mut Model,
        event: usize,
        (names, is_result): (&[u64], &[bool]),
    ) {
        let Some(code) = event.checked_sub(1) else {
            chain.tell();
            model.signs.push(model.newest);
            return;
        };
        let leg = code / 2 + 1;
        if !is_result[leg] {
            return;
        }
        let seq = u64::try_from(leg).expect("a small number");
        if code % 2 == 0 {
            let is_news = model.arrived.insert(seq);
            model.newest = model.newest.max(seq);
            assert_eq!(
                chain.receive(seq, Some(names[leg])).0,
                is_news,
                "{names:?} {seq}"
            );
        } else if seq > model.newest {
            chain.miss(seq);
            model.newest = seq;
            model.signs.push(seq);
        }
    }
}
