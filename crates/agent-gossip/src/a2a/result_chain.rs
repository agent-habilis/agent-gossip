/// Results held behind a hole. A sign comes within about 1 beat, and after it the lowest hole gives
/// its place to a new result, so more than a few never wait. At the cap a new result is not stored:
/// the approval stays refused until the agent was told and 1 more result came.
const ABOVE_CAP: usize = 4;

/// A result that is here, and the seq of the result that it names as the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Link {
    seq: u64,
    named: u64,
}

/// The results of a worker, as the initiator knows them. Each result names the one before it, so a
/// lost one shows as a hole.
///
/// A hole is a seq above the floor that a result names, or the newest one, whose content is not here.
/// The hole of a snapshot leaves the set when a newer result names another one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ResultChain {
    /// Every result up to this seq is here, or was given up for 4 later ones.
    floor: u64,
    /// The highest seq of a result that this node knows of.
    newest: u64,
    /// The agent knows of each hole at or below this seq.
    told: u64,
    /// The results above the floor.
    above: [Option<Link>; ABOVE_CAP],
}

/// What the agent must ask for: every result after `after`. `missing` is the first one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ResultGap {
    pub(crate) missing: u64,
    pub(crate) after: u64,
}

impl ResultChain {
    /// Take in the result `seq`, which names the result `named` before it. Says whether its content
    /// is news. A worker that names nothing, or no earlier seq, claims no loss.
    pub(crate) fn receive(&mut self, seq: u64, named: Option<u64>) -> bool {
        if self.holds(seq) {
            return false;
        }
        let known = if seq > self.newest {
            self.newest
        } else {
            self.floor
        };
        let named = named.filter(|named| *named < seq).unwrap_or(known);
        self.newest = self.newest.max(seq);
        if named <= self.floor {
            self.raise_floor(seq);
        } else {
            // Only a result that came after the sign may push a hole out. A late one would open the
            // approval with no answer to the sign.
            if seq > self.told {
                self.make_room();
            }
            self.store(Link { seq, named });
        }
        while let Some(reached) = self.reached() {
            self.raise_floor(reached);
        }
        true
    }

    /// A snapshot shows the result `seq` in review, without its content. Its notice tells the agent.
    pub(crate) fn miss(&mut self, seq: u64) {
        self.newest = self.newest.max(seq);
        self.tell();
    }

    /// The agent hears of each hole now.
    pub(crate) fn tell(&mut self) {
        self.told = self.newest;
    }

    /// The hole that the agent does not know of.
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

    /// The result that an approval means: the newest one, when no loss is open. A newest result that
    /// is not here is a hole too. A loss is open until the agent was told and a newer result came.
    pub(crate) fn approvable(self) -> Option<u64> {
        let is_answered = self.newest > self.told && self.untold_gap().is_none();
        let is_open = self.gap().is_none() || is_answered;
        Some(self.newest).filter(|newest| *newest > 0 && is_open)
    }

    /// The seq of the newest result that this node knows of.
    pub(crate) fn newest(self) -> u64 {
        self.newest
    }

    /// Whether the content of the result `seq` is here, or was given up.
    pub(crate) fn holds(self, seq: u64) -> bool {
        seq <= self.floor || self.links().any(|link| link.seq == seq)
    }

    fn links(self) -> impl Iterator<Item = Link> {
        self.above.into_iter().flatten()
    }

    fn holes(self) -> impl Iterator<Item = u64> {
        let named = self.links().map(|link| link.named);
        named
            .chain(std::iter::once(self.newest))
            .filter(move |seq| !self.holds(*seq))
    }

    /// The highest result above the floor that names a result at or below it.
    fn reached(self) -> Option<u64> {
        let on_floor = self.links().filter(|link| link.named <= self.floor);
        on_floor.map(|link| link.seq).max()
    }

    /// The floor only rises, and no link stays at or below it.
    fn raise_floor(&mut self, seq: u64) {
        self.floor = self.floor.max(seq);
        for slot in &mut self.above {
            *slot = slot.filter(|link| link.seq > self.floor);
        }
    }

    /// Give up the holes below the lowest link when there is no room and the agent knows of them.
    fn make_room(&mut self) {
        let is_full = self.above.iter().all(Option::is_some);
        let Some(lowest) = self.links().map(|link| link.seq).min() else {
            return;
        };
        let told = self.told;
        let is_known = self
            .holes()
            .filter(|hole| *hole < lowest)
            .all(|hole| hole <= told);
        if is_full && is_known {
            self.raise_floor(lowest);
        }
    }

    fn store(&mut self, link: Link) {
        let free = self.above.iter_mut().find(|slot| slot.is_none());
        if let Some(slot) = free.filter(|_| link.seq > self.floor) {
            *slot = Some(link);
        }
    }
}

#[cfg(any(test, kani))]
impl Link {
    /// Whether the worker says with this link that `seq` is no result. If `seq` is one, the worker
    /// contradicts itself.
    fn excludes(self, seq: u64) -> bool {
        self.named < seq && seq < self.seq
    }
}

#[cfg(kani)]
pub(crate) mod proofs;

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{Link, ResultChain, ResultGap};

    fn chain_after(results: &[(u64, u64)]) -> ResultChain {
        let mut chain = ResultChain::default();
        for (seq, named) in results {
            assert!(chain.receive(*seq, Some(*named)), "{seq} arrives 1 time");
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
        assert!(chain.receive(4, Some(3)), "the worker sends it all again");
        assert_eq!(chain.approvable(), Some(4), "the answer came");
    }

    #[test]
    fn a_worker_that_names_nothing_claims_no_loss() {
        let mut chain = ResultChain::default();
        for seq in [2, 5, 9] {
            assert!(chain.receive(seq, None), "{seq} is new");
            assert_eq!(chain.approvable(), Some(seq), "as with no chain at all");
        }
    }

    #[test]
    fn a_name_that_is_not_before_its_result_claims_no_loss() {
        for bad in [3, 4, u64::MAX] {
            let mut chain = ResultChain::default();
            assert!(chain.receive(3, Some(bad)), "the content is news");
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
        assert!(late.receive(3, Some(2)), "its only copy is news");
        assert_eq!(late.approvable(), Some(3), "it is here now");
        assert!(chain.receive(4, Some(3)), "the worker sends it again");
        assert_eq!(chain.approvable(), Some(4), "the answer came");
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
        assert!(chain.receive(2, Some(0)), "the first one is only late");
        assert_eq!(chain.approvable(), Some(5), "the chain is complete");
    }

    /// Nothing is lost: result 2 is slow, the agent approves too early, and 4 was on its way.
    #[test]
    fn a_result_that_is_slower_than_the_answer_still_reaches_the_agent() {
        let mut chain = chain_after(&[(3, 2)]);
        chain.tell();
        assert!(chain.receive(4, Some(3)), "4 was on its way");
        assert_eq!(chain.approvable(), Some(4), "the agent knows of the hole");
        assert!(chain.receive(2, Some(0)), "the content of 2 is news");
        assert_eq!(chain.gap(), None, "nothing is missing any more");
    }

    #[test]
    fn a_late_result_at_a_full_chain_gives_up_no_hole() {
        let mut chain = chain_after(&[(4, 3), (5, 4), (6, 5), (7, 6)]);
        chain.tell();
        assert!(chain.receive(2, Some(1)), "its content is news");
        assert_eq!(chain.approvable(), None, "no answer came after the sign");
        assert!(chain.receive(8, Some(7)), "the answer");
        assert_eq!(chain.approvable(), Some(8), "it opens the approval");
    }

    #[test]
    fn a_full_chain_stays_closed_and_takes_the_missing_result() {
        let mut chain = chain_after(&[(3, 2)]);
        for seq in 4..40 {
            assert!(chain.receive(seq, Some(seq - 1)), "{seq} is new");
            assert_eq!(chain.approvable(), None, "nobody told the agent of 2");
        }
        assert!(
            chain.receive(39, Some(38)),
            "a result with no place is news again: 2 times is better than never"
        );
        assert!(chain.receive(2, Some(0)), "the lowest hole is still open");
        let gap = chain.gap().expect("result 7 found no place");
        assert_eq!(gap.after, 6, "the chain is complete up to the last link");
        chain.tell();
        assert!(chain.receive(40, Some(39)), "the answer");
        assert_eq!(chain.approvable(), Some(40), "the agent was told");
    }

    /// Result 5 says that 2 came before it, so 3 is no result. A send that failed on the side of the
    /// worker, and arrived all the same, looks like this: its agent heard of the failure and sent the
    /// content again.
    #[test]
    fn a_result_that_a_later_one_excludes_is_dropped_when_it_comes_after_it() {
        let later = Link { seq: 5, named: 2 };
        assert!(later.excludes(3), "the worker contradicts itself");

        let mut chain = chain_after(&[(2, 0), (5, 2)]);
        assert!(!chain.receive(3, Some(2)), "it reads as a replay");
        assert_eq!(chain.gap(), None, "and it gives no sign");
        assert_eq!(chain.approvable(), Some(5), "the approval stays open");

        let mut in_order = chain_after(&[(2, 0), (3, 2)]);
        assert!(
            in_order.receive(5, Some(2)),
            "in the order of the seqs, both are news"
        );
    }

    /// Result 3 says that no result came before it, and 5 named 2: the hole closes with no sign.
    #[test]
    fn a_result_that_excludes_a_hole_closes_it() {
        let earlier = Link { seq: 3, named: 0 };
        assert!(earlier.excludes(2), "the worker contradicts itself");

        let mut chain = chain_after(&[(5, 2)]);
        assert!(chain.receive(3, Some(0)), "its content is news");
        assert_eq!(chain.gap(), None, "the last word of the worker counts");
        assert_eq!(chain.approvable(), Some(5), "the approval opens");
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

    const LEGS: u64 = 4;
    const EVENTS: usize = 9;

    /// The history in plain sets, with no floor and no cap.
    #[derive(Default)]
    struct Model {
        arrived: BTreeSet<u64>,
        newest: u64,
        told: u64,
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

        fn approvable(&self, names: &[u64]) -> Option<u64> {
            let holes = self.holes(names);
            let is_answered =
                self.newest > self.told && holes.iter().all(|hole| *hole <= self.told);
            let is_here = self.arrived.contains(&self.newest);
            (is_here && (holes.is_empty() || is_answered)).then_some(self.newest)
        }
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
            model.told = model.newest;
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
                chain.receive(seq, Some(names[leg])),
                is_news,
                "{names:?} {seq}"
            );
        } else if seq > model.newest {
            chain.miss(seq);
            (model.newest, model.told) = (seq, seq);
        }
    }
}
