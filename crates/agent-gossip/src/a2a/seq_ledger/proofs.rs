use crate::a2a::seq_ledger::{SeqLedger, SeqVerdict};

fn any_ledger() -> SeqLedger {
    let sent: u64 = kani::any();
    let applied: u64 = kani::any();
    kani::assume(applied <= sent);
    let mut ledger = SeqLedger::at((sent, applied), kani::any());
    ledger.missing_result = kani::any();
    kani::assume(
        ledger
            .missing_result
            .is_none_or(|seq| seq <= ledger.taken_in),
    );
    ledger
}

/// The state that a record holds is of a leg that was sent, after each step and for every seq.
#[kani::proof]
fn no_step_applies_a_seq_that_was_not_sent() {
    let before = any_ledger();
    let mut ledger = before;
    let seq: u64 = kani::any();
    let step: u8 = kani::any();
    match step {
        0 => ledger.send(seq),
        1 => ledger.give_back(seq),
        2 => ledger.apply(seq),
        3 => ledger.apply_next(),
        4 => {
            ledger.apply_sent();
        }
        5 => ledger.take_in_result(seq),
        6 => ledger.miss_result(seq),
        _ => ledger.take_in(seq),
    }
    kani::cover!(step == 1 && ledger != before, "a seq goes back");
    kani::cover!(ledger.applied() < ledger.sent(), "a leg is in flight");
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

/// The guard on the approval, as 1 step from any state. `shown` is the newest result that this node
/// knows of, and `held` says whether it has its content. The step keeps the 2 in line with the
/// ledger, so it holds for a task of any length.
#[kani::proof]
fn an_approval_is_of_a_result_that_this_node_holds() {
    let mut ledger = any_ledger();
    let mut shown: u64 = kani::any();
    let mut held: bool = kani::any();
    kani::assume(shown <= ledger.taken_in());
    kani::assume(ledger.missing_result == (!held).then_some(shown));

    let seq: u64 = kani::any();
    let is_result: bool = kani::any();
    let is_snapshot: bool = kani::any();
    let is_new = ledger.judge(Some(seq)) == SeqVerdict::New(seq);
    let is_late = is_result && !is_snapshot && ledger.is_missing_result(Some(seq));
    if is_new && is_snapshot && is_result {
        ledger.miss_result(seq);
        (shown, held) = (seq, false);
    } else if is_result && !is_snapshot && (is_new || is_late) {
        ledger.take_in_result(seq);
        (shown, held) = (seq, true);
    } else if is_new {
        ledger.take_in(seq);
    }

    kani::cover!(is_late, "a missing result arrives late");
    kani::cover!(
        is_new && !is_result && !held,
        "a later leg leaves the result missing"
    );
    kani::cover!(is_new && is_result && held, "a newer result arrives");
    assert!(
        ledger.misses_result() != held,
        "an approval would close the task on a result that nobody read"
    );
    assert!(
        !held || !ledger.is_missing_result(Some(shown)),
        "the agent would get 1 result 2 times"
    );
    assert!(
        !(is_result && !is_snapshot && seq == shown) || held,
        "a result that arrived would be dropped"
    );
    assert!(
        ledger.missing_result == (!held).then_some(shown) && shown <= ledger.taken_in(),
        "the next step starts from a different state"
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
