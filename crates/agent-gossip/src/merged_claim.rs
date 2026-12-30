#[cfg(kani)]
mod proofs;

/// One answer, ordered by what makes it the one to show: an end does not come undone, and the
/// worker knows its own work best.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Told<R> {
    ended: bool,
    by_worker: bool,
    row: R,
}

/// What the two parties of a task tell about it, as one. The order in which they are joined
/// does not matter, so neither does the order of the answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MergedClaim<R> {
    /// The greatest of the answers.
    told: Told<R>,
    /// Only the sender runs the alarm of a late worker.
    sender_overdue: bool,
}

impl<R: Ord + Copy> MergedClaim<R> {
    pub(crate) fn of(ended: bool, by_worker: bool, overdue: bool, row: R) -> Self {
        Self {
            told: Told {
                ended,
                by_worker,
                row,
            },
            sender_overdue: overdue && !by_worker,
        }
    }

    pub(crate) fn join(self, other: Self) -> Self {
        Self {
            told: self.told.max(other.told),
            sender_overdue: self.sender_overdue || other.sender_overdue,
        }
    }

    pub(crate) fn is_ended(self) -> bool {
        self.told.ended
    }

    pub(crate) fn is_by_worker(self) -> bool {
        self.told.by_worker
    }

    pub(crate) fn row(self) -> R {
        self.told.row
    }

    pub(crate) fn is_overdue(self) -> bool {
        self.sender_overdue && !self.is_ended()
    }
}
