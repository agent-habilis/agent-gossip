use crate::a2a::approval_verdict::ApprovedResult;
use crate::a2a::result_chain::proofs;
use crate::a2a::seq_ledger::{SeqLedger, SeqVerdict};

fn any_ledger() -> SeqLedger {
    let sent: u64 = kani::any();
    let applied: u64 = kani::any();
    kani::assume(applied <= sent);
    let mut ledger = SeqLedger::at((sent, applied), kani::any());
    ledger.own_result = kani::any();
    kani::assume(ledger.own_result <= applied);
    ledger.dropped_result = kani::any();
    kani::assume(ledger.dropped_result <= sent);
    ledger
}

/// 1 step of the own legs from any state, and then any approval. The asserts keep the start state true
/// for the next step, so this holds for a task of any length.
#[kani::proof]
fn an_approval_proves_only_a_result_that_was_sent() {
    let before = any_ledger();
    let mut ledger = before;
    let seq: u64 = kani::any();
    let step: u8 = kani::any();
    match step {
        0 => ledger.send(seq),
        1 => ledger.give_back(seq),
        2 => ledger.apply(seq),
        3 => {
            kani::assume(seq <= before.sent());
            ledger.drop_result(seq);
        }
        4 => ledger.apply_sent(),
        _ => ledger.forget_dropped_result(),
    }
    let approved = if kani::any() {
        ApprovedResult::Seq(kani::any())
    } else {
        ApprovedResult::Unnamed
    };
    let proven = ledger.proven_result(approved);

    kani::cover!(step == 3 && proven == Some(seq), "a dropped result arrived");
    kani::cover!(step == 1 && ledger != before, "a seq goes back");
    kani::cover!(
        step == 2 && before.proven_result(approved).is_some() && proven.is_none(),
        "a later leg ends the review"
    );
    kani::cover!(
        matches!(approved, ApprovedResult::Seq(_))
            && ledger.dropped_result > ledger.applied()
            && proven.is_none(),
        "the approval names another result"
    );
    kani::cover!(
        approved == ApprovedResult::Unnamed && ledger.dropped_result > ledger.applied(),
        "an approval with no name comes while a result is dropped"
    );
    assert!(
        proven.is_none_or(|seq| seq <= ledger.sent()),
        "the task would close on a result that was never sent"
    );
    assert!(
        proven.is_none_or(|seq| approved == ApprovedResult::Seq(seq)),
        "the task would close on a result that the approval does not name"
    );
    // From the step and the start state, because the ledger cannot testify that it forgot nothing.
    let reached = match step {
        2 => seq,
        4 => before.sent(),
        _ => before.applied(),
    };
    assert!(
        proven.is_none_or(|named| named > reached),
        "the review would name a leg after its result"
    );
    assert!(
        step != 3
            || seq <= before.applied()
            || approved != ApprovedResult::Seq(seq)
            || proven == Some(seq),
        "a result that arrived would leave its task open"
    );
    assert!(
        step < 5 || proven.is_none(),
        "an approval would mean a result from before the new work"
    );
    assert!(
        ledger.dropped_result <= ledger.sent(),
        "the next step starts from a different state"
    );
}

/// The state that a record holds is of a leg that was sent, after each step and for every seq.
#[kani::proof]
#[kani::unwind(7)]
fn no_step_applies_a_seq_that_was_not_sent() {
    let before = any_ledger();
    let mut ledger = before;
    let seq: u64 = kani::any();
    let result: u64 = kani::any();
    // The parse takes a name only below the seq of its leg, and a result gives its own seq.
    kani::assume(result <= seq);
    let step: u8 = kani::any();
    match step {
        0 => ledger.send(seq),
        1 => ledger.give_back(seq),
        2 => ledger.apply(seq),
        3 => ledger.apply_next(),
        4 => {
            ledger.apply_sent();
        }
        5 => {
            ledger.take_in_result(seq, None);
        }
        6 => ledger.miss_result(seq),
        7 => ledger.apply_with_result(seq, result),
        _ => ledger.take_in(seq),
    }
    kani::cover!(step == 1 && ledger != before, "a seq goes back");
    kani::cover!(ledger.applied() < ledger.sent(), "a leg is in flight");
    kani::cover!(
        step == 7 && before.own_result() < result && result < seq,
        "an end names a result that the record did not take"
    );
    kani::cover!(
        step == 7 && result < seq && ledger.own_result() == before.own_result(),
        "an end names nothing new"
    );
    assert!(
        ledger.own_result() >= before.own_result(),
        "a later copy of an end would name an older result"
    );
    assert!(
        step != 7 || ledger.own_result() >= result,
        "a later copy of an end would hide the result that the first one named"
    );
    assert!(
        ledger.own_result() <= ledger.applied(),
        "an end would name a result that the record does not reach"
    );
    assert!(
        ledger.applied() <= ledger.sent(),
        "a beat or an end would state a seq that no leg carried"
    );
    assert!(
        ledger.applied() >= before.applied(),
        "the peer would drop the end as a replay"
    );
    assert!(
        ledger.taken_in() >= before.taken_in(),
        "a replay would be news again"
    );
}

/// 1 leg or snapshot of the worker with any seq, from any state: an approval names only a result that
/// this node read, and a new result is the newest one.
#[kani::proof]
#[kani::unwind(7)]
fn an_approval_names_only_a_result_that_this_node_read() {
    let mut before = any_ledger();
    before.taken_in = proofs::any_seq();
    before.results = proofs::any_chain();
    kani::assume(before.results.newest() <= before.taken_in);
    let mut ledger = before;
    let seq: u64 = proofs::any_seq();
    let is_result: bool = kani::any();
    let is_snapshot: bool = kani::any();

    let is_new = before.judge(Some(seq)) == SeqVerdict::New(seq);
    let is_late = !is_new && before.misses_result(Some(seq));
    if is_result && !is_snapshot && (is_new || is_late) {
        ledger.take_in_result(seq, kani::any::<bool>().then(proofs::any_seq));
    } else if is_new && is_result {
        ledger.miss_result(seq);
    } else if is_new {
        ledger.take_in(seq);
    }

    let approvable = ledger.results.approvable();
    kani::cover!(
        is_result && !is_snapshot && is_late,
        "a result arrives late"
    );
    kani::cover!(approvable.is_some(), "an approval is open");
    kani::cover!(is_new && is_result && is_snapshot, "a result is lost");
    assert!(
        approvable.is_none_or(|named| ledger.results.holds(named)),
        "an approval would name a result that nobody read"
    );
    assert!(
        !(is_new && is_result) || ledger.results.newest() == seq,
        "an approval would name the result before this one"
    );
    assert!(
        ledger.results.newest() <= ledger.taken_in(),
        "the next leg starts from a different state"
    );
}

/// A seq that a leg took goes to no later leg, unless that leg gave it back.
#[kani::proof]
fn two_legs_never_share_a_seq() {
    let mut ledger = any_ledger();
    let Some(first) = ledger.next() else {
        return;
    };
    ledger.send(first);
    let has_failed: bool = kani::any();
    if has_failed {
        ledger.give_back(first);
    }
    let second = ledger.next();
    kani::cover!(
        has_failed && second == Some(first),
        "a failed leg frees its seq"
    );
    kani::cover!(second.is_none(), "the last seq is used");
    assert!(
        has_failed || second != Some(first),
        "the peer would drop the second leg as a replay"
    );
    assert!(
        !has_failed || second == Some(first),
        "a failed leg would leave a gap that the peer asks about"
    );
}

/// An end that no leg carries takes the next seq as a leg does, also with a leg in flight.
#[kani::proof]
fn an_end_takes_a_seq_of_its_own() {
    let before = any_ledger();
    let mut ledger = before;
    ledger.apply_next();
    kani::cover!(before.applied() < before.sent(), "a leg is in flight");
    kani::cover!(before.next().is_none(), "the task used every seq");
    assert!(
        before.next().is_none_or(|seq| ledger.applied() == seq),
        "the peer would drop the end as a replay of the leg in flight"
    );
}

/// A leg that this node took in is a replay the second time, and so is each leg behind it.
#[kani::proof]
fn a_leg_is_new_once() {
    let mut ledger = any_ledger();
    let seq: Option<u64> = kani::any();
    let SeqVerdict::New(taken) = ledger.judge(seq) else {
        return;
    };
    ledger.take_in(taken);
    let later: u64 = kani::any();
    kani::cover!(later > taken, "a newer leg follows");
    kani::cover!(later < taken, "an older leg arrives late");
    assert!(
        (ledger.judge(Some(later)) == SeqVerdict::New(later)) == (later > taken),
        "only a leg above the last one is news"
    );
}
