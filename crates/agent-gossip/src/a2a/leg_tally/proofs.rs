use std::time::Duration;

use crate::a2a::leg_tally::{Arrival, LEGS_MAX, LegTally, RESEND_COOLDOWN};

fn any_arrival() -> Arrival {
    match kani::any::<u8>() {
        0 => Arrival::Awaited,
        1 => Arrival::Unknown,
        2 => Arrival::Proven,
        _ => Arrival::Refuted,
    }
}

/// The list takes a leg only while it has room, so no tally counts more than [`LEGS_MAX`]:
/// [`a_cancel_leaves_the_list_only_for_a_reason`] shows that 1 more leg keeps this.
fn any_tally() -> LegTally {
    let tally = LegTally {
        awaited: kani::any(),
        unknown: kani::any(),
        is_proven: kani::any(),
    };
    kani::assume(tally.awaited <= LEGS_MAX && tally.unknown <= LEGS_MAX - tally.awaited);
    tally
}

fn room(tally: LegTally) -> usize {
    LEGS_MAX - tally.awaited - tally.unknown
}

/// The syncs of a peer that never answers stop: a listed cancel has room for the leg of the next
/// sync, and that leg takes room for good. No sync sends a leg that the list has no room for, so no
/// receipt goes unread.
///
/// The step here stands for `UnconfirmedCancels::note_resent`. The unit tests of that type show
/// that the list obeys the tally.
#[kani::proof]
fn a_silent_peer_ends_the_syncs() {
    let tally = any_tally();
    kani::assume(tally.stays() && tally.awaited == 0);
    assert!(
        tally.is_due(Some(RESEND_COOLDOWN)),
        "a listed cancel with no leg in flight would never go out"
    );
    assert!(
        tally.has_room(),
        "a receipt for this leg would find no cancel"
    );
    let mut resent = tally;
    resent.count(Arrival::Unknown);
    kani::cover!(resent.stays(), "a later sync sends the cancel again");
    kani::cover!(!resent.stays(), "the last sync of a silent peer");
    assert!(
        room(resent) < room(tally),
        "a sync would repeat the cancel for ever"
    );
}

/// Whatever the verdict of one more leg, the cancel stays while it can still arrive or be sent, and
/// only then.
#[kani::proof]
fn a_cancel_leaves_the_list_only_for_a_reason() {
    let before = any_tally();
    kani::assume(before.has_room());
    let arrival = any_arrival();
    let mut after = before;
    after.count(arrival);
    let taken = usize::from(matches!(arrival, Arrival::Awaited | Arrival::Unknown));
    assert!(
        room(after) + taken == room(before),
        "the list would hold more legs, or fewer, than the cap allows"
    );
    let is_proven = before.is_proven || arrival == Arrival::Proven;
    let in_flight = before.awaited > 0 || arrival == Arrival::Awaited;
    kani::cover!(
        is_proven && in_flight,
        "one leg arrived while another is in flight"
    );
    kani::cover!(!after.stays() && !is_proven, "the cap forgets a cancel");
    if after.stays() {
        assert!(!is_proven, "the peer has the cancel, so a copy is noise");
    } else {
        assert!(
            is_proven || (arrival == Arrival::Unknown && room(before) == 1 && !in_flight),
            "a cancel is forgotten before the peer can know of it"
        );
    }
    let since = Duration::from_secs(kani::any());
    if since < RESEND_COOLDOWN {
        assert!(
            !after.is_due(Some(since)),
            "each sync would send the cancel again before the peer can answer"
        );
    }
    if in_flight {
        assert!(
            !after.is_due(Some(since)),
            "a sync would send a copy of a leg that may still arrive"
        );
    }
}
