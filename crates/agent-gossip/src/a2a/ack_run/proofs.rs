use super::AckRun;

/// Any `ack` on any cursor. The start state is what `SurfacedState` keeps: no event is read before it
/// is handed out. The last assert keeps it true, so this holds for each later `ack` too.
#[kani::proof]
fn an_ack_confirms_only_what_this_run_handed_out() {
    let read: u64 = kani::any();
    let handed: u64 = kani::any();
    kani::assume(read <= handed);
    let through: u64 = kani::any();
    let run: u32 = kani::any();
    let named: Option<u32> = kani::any();
    let moved = AckRun::of(named, run).cursor((read, handed), through);
    let cursor = moved.unwrap_or(read);

    kani::cover!(named == Some(run) && cursor > read, "a batch is confirmed");
    kani::cover!(named.is_none() && cursor > read, "a reader names no run");
    kani::cover!(
        named.is_some_and(|named| named != run) && read < through && through <= handed,
        "an old ack fits the seqs of this run"
    );
    assert!(
        named.is_none_or(|named| named == run) || moved.is_none(),
        "a sender would hear that its message was read, and no reader got it"
    );
    assert!(cursor >= read, "a late ack would replay turns");
    assert!(
        cursor <= handed,
        "an ack would pass an event that no reader got"
    );
    assert!(
        named.is_some_and(|named| named != run) || through > handed || cursor >= through,
        "a confirmed batch would come again"
    );
}
