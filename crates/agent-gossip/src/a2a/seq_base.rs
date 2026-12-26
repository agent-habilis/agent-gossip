use rand::rngs::OsRng;

/// A run starts below 2 to this power. Its start and each count after it then stay below 2^53, the last integer
/// that each JSON reader holds exactly.
const START_BITS: u32 = 52;

/// The `seq` before the first one of a run of the daemon. A run draws it from the OS, so a `seq` names the run
/// that gave it, and no clock has a part. A number of another run falls in the range of this one with odds of
/// about its count of events in 2^52.
#[derive(Clone, Copy, Default)]
pub(crate) struct SeqBase(u64);

impl SeqBase {
    pub(crate) fn drawn() -> Self {
        use rand::TryRngCore as _;

        let bits = OsRng
            .try_next_u64()
            .expect("a host with no random bytes can also not make a member key");
        Self::at(bits >> (u64::BITS - START_BITS))
    }

    pub(crate) fn at(start: u64) -> Self {
        Self(start)
    }

    pub(crate) fn before_first(self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::{START_BITS, SeqBase};

    #[test]
    fn a_drawn_start_uses_the_range_and_leaves_room_to_count() {
        let starts: Vec<u64> = (0..1000).map(|_| SeqBase::drawn().before_first()).collect();

        assert!(
            starts.iter().all(|start| *start < 1 << START_BITS),
            "a run can count 2^52 events and stay below 2^53: {starts:?}"
        );
        assert!(
            starts.iter().any(|start| *start >= 1 << (START_BITS - 1)),
            "a draw from a part of the range gives 2 runs better odds to meet: {starts:?}"
        );
    }
}
