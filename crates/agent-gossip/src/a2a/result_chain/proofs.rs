use crate::a2a::result_chain::{ABOVE_CAP, Link, ResultChain};

/// The rules of each state: the floor and the sign never pass the newest result, and a link lies
/// above the floor and names a result between the two.
fn is_valid(chain: ResultChain) -> bool {
    let is_link_valid =
        |link: Link| chain.floor < link.named && link.named < link.seq && link.seq <= chain.newest;
    chain.floor <= chain.newest
        && chain.told <= chain.newest
        && chain.links().all(is_link_valid)
        && has_no_double(chain)
}

fn has_no_double(chain: ResultChain) -> bool {
    (0..ABOVE_CAP).all(|place| {
        let earlier = &chain.above[..place];
        chain.above[place]
            .is_none_or(|link| !earlier.iter().flatten().any(|other| other.seq == link.seq))
    })
}

/// Whether `link` excludes no result that this node knows of.
fn is_consistent(chain: ResultChain, link: Link) -> bool {
    let is_excluded = |other: Link| link.excludes(other.seq) || link.excludes(other.named);
    !link.excludes(chain.floor) && !link.excludes(chain.newest) && !chain.links().any(is_excluded)
}

/// Any seq. The chain only compares seqs, and a step from any state holds at most 15 different ones, 0
/// included. So 16 values give every order of them, and the proof is much faster than with 64 bits.
pub(crate) fn any_seq() -> u64 {
    u64::from(kani::any::<u8>() & 15)
}

pub(crate) fn any_chain() -> ResultChain {
    let link = || {
        kani::any::<bool>().then(|| Link {
            seq: any_seq(),
            named: any_seq(),
        })
    };
    let chain = ResultChain {
        floor: any_seq(),
        newest: any_seq(),
        told: any_seq(),
        above: [link(), link(), link(), link()],
    };
    kani::assume(is_valid(chain));
    chain
}

/// 1 result, from any state and with any claim: the state stays valid, and a result above the floor
/// that is not here is news. A result at or below the floor is dropped, also one that a later result
/// excluded.
///
/// When the worker does not contradict itself, a hole goes out of the chain only for a result that
/// came after the agent was told of it.
#[kani::proof]
#[kani::unwind(7)]
fn a_result_keeps_the_chain_true() {
    let before = any_chain();
    let mut chain = before;
    let seq: u64 = any_seq();
    let named: Option<u64> = kani::any::<bool>().then(any_seq);
    let is_news = chain.receive(seq, named);

    assert!(
        is_valid(chain),
        "the next event starts from a different state"
    );
    assert!(chain.floor >= before.floor, "a replay would be news again");
    assert!(
        is_news || seq <= before.floor || before.links().any(|link| link.seq == seq),
        "a result that is not here was dropped"
    );
    // From here on, the worker names its results, and it does not contradict itself.
    let Some(named) = named.filter(|named| *named < seq) else {
        return;
    };
    kani::assume(before.links().all(|link| is_consistent(before, link)));
    kani::assume(is_consistent(before, Link { seq, named }));
    let hole: u64 = any_seq();
    kani::assume(before.holes().any(|other| other == hole) && hole != seq);
    let is_given_up = chain.holds(hole);
    kani::cover!(is_given_up, "a full chain gives up its lowest hole");
    kani::cover!(
        chain.approvable().is_some(),
        "the answer to a sign opens the approval"
    );
    kani::cover!(
        !is_given_up && is_news && hole <= before.told,
        "a hole that the agent knows of stays open"
    );
    kani::cover!(
        !is_given_up && is_news && hole > before.told,
        "a hole that the agent does not know of stays open"
    );
    kani::cover!(
        before.links().count() == ABOVE_CAP && is_given_up,
        "the floor rises over a told hole at a full chain"
    );
    assert!(
        !is_given_up || (hole <= before.told && seq > before.told),
        "a hole that the agent does not know of, or did not get an answer to, was given up"
    );
    assert!(
        chain.approvable().is_none() || hole <= before.told && chain.newest > before.told,
        "the approval opened over a loss that nobody answered"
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
        kani::assume(seq > before.newest);
        chain.miss(seq);
    } else {
        chain.tell();
    }
    kani::cover!(
        is_snapshot && before.approvable().is_some(),
        "a newer result is lost"
    );
    kani::cover!(before.untold_gap().is_some(), "the agent hears of a hole");
    assert!(
        is_valid(chain),
        "the next event starts from a different state"
    );
    assert!(
        chain.untold_gap().is_none(),
        "the agent would hear of it 2 times"
    );
    assert!(
        chain.approvable().is_none() || (!is_snapshot && before.gap().is_none()),
        "a sign is no answer of the worker"
    );
}
