/// Which run of the daemon an `ack` is for. Each run counts its events from 1, so the seq of an
/// `ack` says nothing to another run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AckRun {
    Same,
    Other,
    /// The reader does not name the run. Nothing tells an `ack` for an earlier run from one for this
    /// run then, so only `handed` bounds it.
    Unnamed,
}

impl AckRun {
    pub(crate) fn of(named: Option<u32>, run: u32) -> Self {
        match named {
            Some(named) if named == run => Self::Same,
            Some(_) => Self::Other,
            None => Self::Unnamed,
        }
    }

    /// Where the read cursor goes on an `ack` up to `through`, and `None` when it is not for this
    /// run. `read` is the cursor, and `handed` the highest seq that an `ack` can confirm.
    pub(crate) fn cursor(self, (read, handed): (u64, u64), through: u64) -> Option<u64> {
        match self {
            Self::Other => None,
            Self::Same | Self::Unnamed => Some(read.max(through.min(handed))),
        }
    }
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use super::AckRun::{self, Other, Same, Unnamed};

    #[test]
    fn a_run_is_known_by_its_id() {
        for (named, expected) in [(Some(7), Same), (Some(8), Other), (None, Unnamed)] {
            assert_eq!(AckRun::of(named, 7), expected, "{named:?}");
        }
    }

    /// The table, by hand: the cursor is at 5. In the first rows a reader got events up to 8, in the
    /// others nothing past the cursor.
    #[test]
    fn each_ack_moves_the_cursor_as_the_table_says() {
        for (handed, through, moved) in [
            (8, 3, 5),
            (8, 5, 5),
            (8, 7, 7),
            (8, 8, 8),
            (8, 50, 8),
            (5, 3, 5),
            (5, 5, 5),
            (5, 50, 5),
        ] {
            for (run, expected) in [(Same, Some(moved)), (Unnamed, Some(moved)), (Other, None)] {
                assert_eq!(
                    run.cursor((5, handed), through),
                    expected,
                    "{run:?}, handed out up to {handed}, ack up to {through}"
                );
            }
        }
    }
}
