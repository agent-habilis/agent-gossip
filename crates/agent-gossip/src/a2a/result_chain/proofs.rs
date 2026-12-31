use super::{RUN_CAP, ResultChain, ResultGap, Run};

/// Any seq. The proof is sound because the code does no arithmetic on a seq and knows no constant
/// but 0: it only compares. A step from any state holds at most 15 seqs beside the 0, so 16
/// values give every order of them. A `seq + 1` in the code would make this wrong with no red sign.
pub(in crate::a2a) fn any_seq() -> u64 {
    u64::from(kani::any::<u8>() & 15)
}

pub(in crate::a2a) fn any_chain() -> ResultChain {
    let run = || {
        kani::any::<bool>().then(|| Run {
            last: any_seq(),
            named: any_seq(),
        })
    };
    let chain = ResultChain {
        floor: any_seq(),
        newest: any_seq(),
        told: any_seq(),
        answered: any_seq(),
        runs: [run(), run(), run(), run()],
    };
    kani::assume(chain.is_valid());
    chain
}

#[kani::proof]
#[kani::unwind(7)]
fn the_first_state_is_valid() {
    let chain = ResultChain::default();
    kani::cover!(chain.newest == 0, "no result is known");
    assert!(
        chain.is_valid(),
        "the first event starts from a different state"
    );
}

/// What a result did to the chain. Each value has its own proof, because 1 proof for all of them takes
/// more than 3 minutes in CI. The `match` in `Step::outcome` has no other case, so the 3 proofs leave
/// nothing out.
#[derive(PartialEq, Eq)]
enum Outcome {
    NoNews,
    News,
    /// The result found no place at first, so the agent hears of the losses.
    Sign,
}

/// 1 result, from any state and with any claim of the worker, a wrong one included.
struct Step {
    before: ResultChain,
    chain: ResultChain,
    seq: u64,
    named: Option<u64>,
    is_news: bool,
    gap: Option<ResultGap>,
}

/// A result that was missing before the step, other than the one that came.
struct Hole {
    is_given_up: bool,
    is_known: bool,
}

impl Step {
    fn any_with(outcome: Outcome) -> Self {
        let before = any_chain();
        let mut chain = before;
        let seq: u64 = any_seq();
        let named: Option<u64> = kani::any::<bool>().then(any_seq);
        let (is_news, gap) = chain.receive(seq, named);
        let step = Self {
            before,
            chain,
            seq,
            named,
            is_news,
            gap,
        };
        kani::assume(step.outcome() == outcome);
        step
    }

    fn outcome(&self) -> Outcome {
        match (self.is_news, self.gap) {
            (_, Some(_)) => Outcome::Sign,
            (true, None) => Outcome::News,
            (false, None) => Outcome::NoNews,
        }
    }

    fn is_full(&self) -> bool {
        self.before.held_runs().count() == RUN_CAP
    }

    /// The state stays valid. A result is news 1 time, and each result is news, except a late one that no
    /// other result names, at a full chain.
    fn check(&self) {
        let Self {
            before,
            chain,
            seq,
            named,
            is_news,
            gap,
        } = *self;
        let is_known_hole = before.holes().any(|hole| hole == seq);
        let known = before.known_below(seq);
        let claimed = named.filter(|named| *named < seq);
        let start = claimed.map_or(known, |named| named.max(known));
        let joins = before.held_runs().any(|run| run.last == start);
        let has_no_place = self.is_full() && !is_known_hole && !joins && seq < before.newest;
        assert!(
            chain.is_valid(),
            "the next event starts from a different state"
        );
        assert!(chain.floor >= before.floor, "a replay would be news again");
        assert!(
            gap.is_some() || chain.told == before.told,
            "the mark of the sign moved with no sign"
        );
        assert!(
            is_news || gap.is_some() || chain == before,
            "a result with no news left a trace"
        );
        assert!(
            chain.told >= before.told && chain.answered >= before.answered,
            "a sign was forgotten"
        );
        assert!(
            !is_news || (chain.holds(seq) && !before.holds(seq)),
            "a result is news 2 times"
        );
        assert!(
            seq < before.newest || before.holds(seq) || is_news,
            "the newest result was dropped"
        );
        assert!(
            is_news || before.holds(seq) || has_no_place,
            "a late result was dropped"
        );
        assert!(
            is_news || chain.untold_gap().is_none() || before.holds(seq),
            "a drop with no sign"
        );
        assert!(
            gap.is_none() || gap == before.untold_gap(),
            "the sign skips a loss"
        );
        assert!(
            gap.is_none() || chain.approvable().is_none(),
            "the sign opened the approval"
        );
        assert!(
            gap.is_none() || chain.untold_gap().is_none(),
            "the agent would hear of 1 loss 2 times"
        );
    }

    /// A hole closes only when its content comes, or when a newer result needs its place after the sign.
    fn check_any_hole(&self) -> Hole {
        let Self {
            before,
            chain,
            seq,
            gap,
            ..
        } = *self;
        let hole: u64 = any_seq();
        kani::assume(before.holes().any(|other| other == hole) && hole != seq);
        let is_given_up = chain.holds(hole);
        let is_known = hole <= before.told || gap.is_some();
        assert!(
            !is_given_up || (is_known && seq >= before.told),
            "a loss was given up with no sign, or for a result older than the sign"
        );
        assert!(
            chain.approvable().is_none()
                || hole <= before.answered
                || (hole <= before.told && seq > before.newest),
            "the approval opened over a loss that nobody answered"
        );
        Hole {
            is_given_up,
            is_known,
        }
    }
}

#[kani::proof]
#[kani::unwind(7)]
fn a_result_with_no_news_keeps_the_chain_true() {
    let step = Step::any_with(Outcome::NoNews);
    kani::cover!(step.before.holds(step.seq), "a replay");
    kani::cover!(
        !step.before.holds(step.seq),
        "a late result finds no place, and the agent knows of each loss"
    );
    step.check();
    let hole = step.check_any_hole();
    kani::cover!(!hole.is_known, "a replay tells of no loss");
}

#[kani::proof]
#[kani::unwind(7)]
fn a_result_with_a_place_keeps_the_chain_true() {
    let step = Step::any_with(Outcome::News);
    let (before, chain, seq) = (step.before, step.chain, step.seq);
    kani::cover!(step.named.is_none(), "a result that names nothing is news");
    kani::cover!(
        step.is_full() && before.answered < before.told,
        "a full chain waits for the answer to a sign"
    );
    step.check();
    let hole = step.check_any_hole();
    kani::cover!(hole.is_given_up, "a full chain gives up its lowest hole");
    kani::cover!(
        hole.is_given_up && seq == before.told,
        "the newest result of the sign pushes out a hole"
    );
    kani::cover!(
        hole.is_given_up && seq < before.newest,
        "a late result pushes out a told hole"
    );
    kani::cover!(
        before.approvable().is_none() && seq > before.newest && chain.approvable().is_some(),
        "the answer to a sign opens the approval"
    );
    kani::cover!(
        seq == before.newest && chain.approvable().is_some(),
        "a result comes after its snapshot and opens the approval"
    );
    let is_new_hole = |hole| !before.holes().any(|other| other == hole);
    kani::cover!(
        seq < before.newest
            && chain
                .holes()
                .any(|hole| is_new_hole(hole) && hole <= chain.answered),
        "a late result shows a hole inside the range of an answered sign"
    );
    kani::cover!(
        !hole.is_given_up && !hole.is_known,
        "a hole that nobody told stays open"
    );
}

#[kani::proof]
#[kani::unwind(7)]
fn a_result_after_a_sign_keeps_the_chain_true() {
    let step = Step::any_with(Outcome::Sign);
    kani::cover!(
        step.is_full() && step.before.untold_gap().is_some(),
        "a full chain waits for the sign"
    );
    kani::cover!(step.is_news, "a new result comes after the sign");
    kani::cover!(
        !step.is_news && !step.before.holds(step.seq),
        "a late result finds no place after the sign"
    );
    step.check();
    let hole = step.check_any_hole();
    kani::cover!(
        hole.is_given_up,
        "the sign and the loss of the first hole come in 1 step"
    );
}

/// A result that is here stays here, so its replay is never news again. With the 3
/// proofs above and the next one this holds over any number of steps: a result reaches the agent at most
/// 1 time.
#[kani::proof]
#[kani::unwind(7)]
fn a_result_that_is_here_stays_here() {
    let before = any_chain();
    let mut chain = before;
    let held: u64 = any_seq();
    kani::assume(before.holds(held));
    chain.receive(any_seq(), kani::any::<bool>().then(any_seq));
    kani::cover!(
        held > before.floor && held <= chain.floor && chain.newest > chain.floor,
        "the floor takes in the run of a result"
    );
    kani::cover!(
        before.held_runs().count() == RUN_CAP && held > before.floor && held <= chain.floor,
        "a full chain gives up a loss below a result"
    );
    assert!(chain.holds(held), "a replay of it would be news again");
}

/// Only a result brings content. Each other event leaves what is here, and what is not, as it was.
#[kani::proof]
#[kani::unwind(7)]
fn no_other_event_brings_or_drops_a_result() {
    let before = any_chain();
    let mut chain = before;
    let seq: u64 = any_seq();
    match kani::any::<u8>() % 3 {
        0 => chain.miss(seq),
        1 => chain.end_names(seq),
        _ => chain.tell(),
    }
    let asked: u64 = any_seq();
    kani::cover!(
        asked == seq && chain.newest > before.newest && !chain.holds(asked),
        "an event shows a result that is not here"
    );
    kani::cover!(
        asked > before.floor && before.holds(asked) && chain != before,
        "a result above a loss stays here"
    );
    assert!(
        chain.holds(asked) == before.holds(asked),
        "a replay would be news again, or a lost result would never be"
    );
}

/// The end names any result, and the state stays valid. A new hole is untold.
#[kani::proof]
#[kani::unwind(7)]
fn an_end_hides_no_missing_result() {
    let before = any_chain();
    let mut chain = before;
    let seq: u64 = any_seq();
    chain.end_names(seq);
    kani::cover!(chain.untold_gap().is_some(), "the end overtook its result");
    kani::cover!(chain == before, "the last result is known");
    assert!(
        chain.is_valid(),
        "the next event starts from a different state"
    );
    assert!(
        seq <= before.newest || chain.untold_gap().is_some(),
        "nobody would hear that the last result is missing"
    );
}

/// A sign and a snapshot never open the approval.
#[kani::proof]
#[kani::unwind(7)]
fn a_sign_and_a_snapshot_open_no_approval() {
    let before = any_chain();
    let mut chain = before;
    let seq: u64 = any_seq();
    let is_snapshot: bool = kani::any();
    if is_snapshot {
        chain.miss(seq);
    } else {
        chain.tell();
    }
    kani::cover!(
        is_snapshot && seq > before.newest && before.approvable().is_some(),
        "a newer result is lost"
    );
    kani::cover!(
        is_snapshot && before.answered < before.told && chain.answered == before.told,
        "a snapshot answers a sign"
    );
    kani::cover!(before.untold_gap().is_some(), "the agent hears of a hole");
    assert!(
        chain.is_valid(),
        "the next event starts from a different state"
    );
    assert!(
        chain.untold_gap().is_none(),
        "the agent would hear of it 2 times"
    );
    assert!(
        chain.told == chain.newest,
        "the sign covers each known result"
    );
    let shows_newer = is_snapshot && seq > before.newest;
    assert!(
        chain.approvable().is_none() || (!shows_newer && chain.approvable() == before.approvable()),
        "a sign is no answer of the worker"
    );
    assert!(
        chain.told >= before.told && chain.answered >= before.answered,
        "a sign was forgotten"
    );
}
