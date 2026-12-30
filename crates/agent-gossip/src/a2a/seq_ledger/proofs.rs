use crate::a2a::seq_ledger::{LastResult, SeqLedger, SeqVerdict};

fn any_ledger() -> SeqLedger {
    let sent: u64 = kani::any();
    let applied: u64 = kani::any();
    kani::assume(applied <= sent);
    let mut ledger = SeqLedger::at((sent, applied), kani::any());
    ledger.result = match kani::any::<u8>() {
        0 => LastResult::None,
        1 => LastResult::Held(kani::any()),
        _ => LastResult::Missing(kani::any()),
    };
    kani::assume(result_seq(ledger) <= ledger.taken_in);
    ledger
}

/// The seq of the newest result, and 0 for none: the first leg of a worker has seq 1.
fn result_seq(ledger: SeqLedger) -> u64 {
    match ledger.result {
        LastResult::None => 0,
        LastResult::Held(seq) | LastResult::Missing(seq) => seq,
    }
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

/// What an approval names, as 1 step from any state: a leg or a snapshot of the worker with any seq.
#[kani::proof]
fn an_approval_names_only_a_result_that_this_node_read() {
    let before = any_ledger();
    let mut ledger = before;
    let seq: u64 = kani::any();
    let is_result: bool = kani::any();
    let is_snapshot: bool = kani::any();
    let brings_result = is_result && !is_snapshot;

    let is_new = before.judge(Some(seq)) == SeqVerdict::New(seq);
    let is_late = brings_result && before.is_missing_result(Some(seq));
    if is_new && is_result && is_snapshot {
        ledger.miss_result(seq);
    } else if brings_result && (is_new || is_late) {
        ledger.take_in_result(seq);
    } else if is_new {
        ledger.take_in(seq);
    }

    kani::cover!(is_late, "a missing result arrives late");
    kani::cover!(
        is_new && !is_result && before.held_result().is_none(),
        "a later leg leaves the result missing"
    );
    kani::cover!(
        is_new && is_snapshot && before.held_result().is_some(),
        "a newer result is lost"
    );
    if let Some(named) = ledger.held_result() {
        assert!(
            before.held_result() == Some(named) || (brings_result && seq == named),
            "an approval would name a result that nobody read"
        );
    }
    assert!(
        result_seq(ledger) >= result_seq(before) && result_seq(ledger) <= ledger.taken_in(),
        "an approval would name an older result than the one in review"
    );
    assert!(
        !(is_new && is_result) || result_seq(ledger) == seq,
        "an approval would name the result before this one"
    );
    assert!(
        !(brings_result && before.result == LastResult::Missing(seq))
            || ledger.held_result() == Some(seq),
        "a result that arrived would be dropped"
    );
    assert!(
        before.held_result() != Some(seq) || !(is_new || is_late),
        "the agent would get 1 result 2 times"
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
