use crate::a2a::seq_ledger::{SeqLedger, SeqVerdict};

fn any_ledger() -> SeqLedger {
    let sent: u64 = kani::any();
    let applied: u64 = kani::any();
    kani::assume(applied <= sent);
    SeqLedger::at((sent, applied), kani::any())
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
