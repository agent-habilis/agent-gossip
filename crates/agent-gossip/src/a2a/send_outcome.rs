use habilis_network::ops::SendVerdict;
use tokio::sync::oneshot::error::TryRecvError;

/// What a queued own leg is for the record of this node.
///
/// The channel gives its verdict 1 time and says `Closed` after that, and a leg behind a slow one is
/// read more than 1 time before it leaves the queue. So the first verdict is kept here, and no later
/// poll changes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SendOutcome {
    Pending,
    /// The record takes the leg.
    Counts,
    /// The record never sees the leg: its agent heard that the send failed.
    Dropped,
}

impl SendOutcome {
    /// The outcome after 1 poll of the channel. A send that ended with no verdict is unconfirmed.
    ///
    /// An end with an unknown outcome counts: the peer can hold it, and a task that this node then
    /// canceled would end in 2 ways. A beat of a peer that did not get it brings the end again, while
    /// that peer still beats.
    pub(crate) fn after(
        self,
        polled: &Result<SendVerdict, TryRecvError>,
        ends_the_task: bool,
    ) -> Self {
        match (self, polled) {
            (Self::Counts | Self::Dropped, _) => self,
            (Self::Pending, Err(TryRecvError::Empty)) => Self::Pending,
            (Self::Pending, Ok(SendVerdict::Delivered)) => Self::Counts,
            (Self::Pending, Ok(SendVerdict::NotDelivered(_))) => Self::Dropped,
            (Self::Pending, Ok(SendVerdict::Unconfirmed(_)) | Err(TryRecvError::Closed)) => {
                if ends_the_task {
                    Self::Counts
                } else {
                    Self::Dropped
                }
            }
        }
    }
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use habilis_network::ops::SendVerdict;
    use tokio::sync::oneshot::error::TryRecvError;

    use super::SendOutcome::{self, Counts, Dropped, Pending};

    /// Each state with each poll, by hand, for a leg that ends no task and for one that does.
    #[test]
    fn each_poll_of_each_outcome() {
        let polls = [
            Ok(SendVerdict::Delivered),
            Ok(SendVerdict::NotDelivered(String::new())),
            Ok(SendVerdict::Unconfirmed(String::new())),
            Err(TryRecvError::Empty),
            Err(TryRecvError::Closed),
        ];
        let table: [(SendOutcome, bool, [SendOutcome; 5]); 6] = [
            (Pending, false, [Counts, Dropped, Dropped, Pending, Dropped]),
            (Pending, true, [Counts, Dropped, Counts, Pending, Counts]),
            (Counts, false, [Counts; 5]),
            (Counts, true, [Counts; 5]),
            (Dropped, false, [Dropped; 5]),
            (Dropped, true, [Dropped; 5]),
        ];
        for (before, ends_the_task, row) in table {
            for (polled, expected) in polls.iter().zip(row) {
                assert_eq!(
                    before.after(polled, ends_the_task),
                    expected,
                    "{before:?}, {polled:?}, an end: {ends_the_task}"
                );
            }
        }
    }
}
