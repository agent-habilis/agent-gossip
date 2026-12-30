use tokio::sync::oneshot::error::TryRecvError;

/// What this node knows of the send of a queued own leg.
///
/// The channel gives its verdict 1 time and says `Closed` after that, and a leg behind a slow one is
/// read more than 1 time before it leaves the queue. So the first verdict is kept here, and no later
/// poll changes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SendOutcome {
    Pending,
    Delivered,
    Failed,
}

impl SendOutcome {
    /// The outcome after 1 poll of the channel. A send that ended with no verdict failed.
    pub(crate) fn after(self, polled: &Result<bool, TryRecvError>) -> Self {
        match (self, polled) {
            (Self::Delivered | Self::Failed, _) => self,
            (Self::Pending, Ok(true)) => Self::Delivered,
            (Self::Pending, Ok(false) | Err(TryRecvError::Closed)) => Self::Failed,
            (Self::Pending, Err(TryRecvError::Empty)) => Self::Pending,
        }
    }
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use tokio::sync::oneshot::error::TryRecvError;

    use super::SendOutcome::{self, Delivered, Failed, Pending};

    /// Each state with each poll, by hand.
    #[test]
    fn each_poll_of_each_outcome() {
        let polls = [
            Ok(true),
            Ok(false),
            Err(TryRecvError::Empty),
            Err(TryRecvError::Closed),
        ];
        let table: [(SendOutcome, [SendOutcome; 4]); 3] = [
            (Pending, [Delivered, Failed, Pending, Failed]),
            (Delivered, [Delivered; 4]),
            (Failed, [Failed; 4]),
        ];
        for (before, row) in table {
            for (polled, expected) in polls.iter().zip(row) {
                assert_eq!(before.after(polled), expected, "{before:?}, {polled:?}");
            }
        }
    }
}
