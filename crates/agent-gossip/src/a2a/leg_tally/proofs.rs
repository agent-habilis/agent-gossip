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

/// The syncs of a peer that never answers stop: each one adds a leg, and the cancel leaves the list
/// at the cap. No sync sends a leg that the list has no room for, so no receipt goes unread.
///
/// The loop here stands for `UnconfirmedCancels::note_resent`. The unit tests of that type show
/// that the list obeys the tally.
#[kani::proof]
#[kani::unwind(10)]
fn a_silent_peer_ends_the_syncs() {
    let mut tally = LegTally::default();
    let mut syncs = 0;
    let never_resent: bool = kani::any();
    if never_resent {
        tally.count(Arrival::Unknown);
    }
    while tally.stays() && syncs <= LEGS_MAX {
        assert!(
            tally.is_due(Some(RESEND_COOLDOWN)),
            "a listed cancel with no leg in flight would never go out"
        );
        assert!(
            tally.has_room(),
            "a receipt for this leg would find no cancel"
        );
        tally.count(Arrival::Unknown);
        syncs += 1;
    }
    kani::cover!(syncs == LEGS_MAX, "a cancel whose first leg did not leave");
    kani::cover!(syncs == LEGS_MAX - 1, "a cancel whose first leg left");
    assert!(syncs <= LEGS_MAX, "a sync would repeat the cancel for ever");
}

/// Whatever the verdicts of up to [`LEGS_MAX`] legs, the cancel stays while it can still arrive or
/// be sent, and only then.
#[kani::proof]
#[kani::unwind(9)]
fn a_cancel_leaves_the_list_only_for_a_reason() {
    let mut tally = LegTally::default();
    let (mut proven, mut open, mut in_flight) = (false, 0_usize, false);
    let legs: usize = kani::any();
    kani::assume(legs <= LEGS_MAX);
    for _ in 0..legs {
        let arrival = any_arrival();
        proven |= arrival == Arrival::Proven;
        in_flight |= arrival == Arrival::Awaited;
        open += usize::from(matches!(arrival, Arrival::Awaited | Arrival::Unknown));
        tally.count(arrival);
    }
    kani::cover!(
        proven && in_flight,
        "one leg arrived while another is in flight"
    );
    kani::cover!(!tally.stays() && !proven, "the cap forgets a cancel");
    if tally.stays() {
        assert!(!proven, "the peer has the cancel, so a copy is noise");
    } else {
        assert!(
            proven || (open == LEGS_MAX && !in_flight),
            "a cancel is forgotten before the peer can know of it"
        );
    }
    let since = Duration::from_secs(kani::any());
    if since < RESEND_COOLDOWN {
        assert!(
            !tally.is_due(Some(since)),
            "each sync would send the cancel again before the peer can answer"
        );
    }
    if in_flight {
        assert!(
            !tally.is_due(Some(since)),
            "a sync would send a copy of a leg that may still arrive"
        );
    }
}
