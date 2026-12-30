use std::time::Duration;

/// Back-to-back syncs of a peer send it the same cancel only this often.
pub(crate) const RESEND_COOLDOWN: Duration = Duration::from_secs(10);

/// How many legs of one cancel may go without proof.
///
/// A peer that has the cancel answers no copy of it, so the proof can be lost for good, and the
/// syncs of that peer must not bring the cancel back for ever.
pub(crate) const LEGS_MAX: usize = 8;

/// What this node knows of the arrival of one leg of a cancel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Arrival {
    /// The send has no verdict yet.
    Awaited,
    /// Nothing will tell but a receipt.
    Unknown,
    Proven,
    Refuted,
}

/// The legs of one cancel, counted by what is known of their arrival. A refuted leg does not
/// count: the peer never got it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct LegTally {
    awaited: usize,
    unknown: usize,
    is_proven: bool,
}

impl LegTally {
    pub(crate) fn count(&mut self, arrival: Arrival) {
        match arrival {
            Arrival::Awaited => self.awaited += 1,
            Arrival::Unknown => self.unknown += 1,
            Arrival::Proven => self.is_proven = true,
            Arrival::Refuted => {}
        }
    }

    /// Whether the cancel stays listed: not once a leg is proven, nor with [`LEGS_MAX`] legs that
    /// nothing will prove.
    pub(crate) fn stays(self) -> bool {
        !self.is_proven && (self.has_room() || self.awaited > 0)
    }

    /// Whether one more leg can be listed.
    pub(crate) fn has_room(self) -> bool {
        self.awaited + self.unknown < LEGS_MAX
    }

    /// Whether a sync sends the cancel again, `since_resent` after the last time it went out again.
    /// `None` is a cancel that never did, and the next sync sends it. A send with no verdict may
    /// still arrive.
    pub(crate) fn is_due(self, since_resent: Option<Duration>) -> bool {
        since_resent.is_none_or(|since| self.awaited == 0 && since >= RESEND_COOLDOWN)
    }
}

#[cfg(kani)]
mod proofs;
