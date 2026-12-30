use tokio::sync::oneshot::error::TryRecvError;

use super::SendOutcome;

fn any_outcome() -> SendOutcome {
    match kani::any::<u8>() {
        0 => SendOutcome::Pending,
        1 => SendOutcome::Delivered,
        _ => SendOutcome::Failed,
    }
}

fn any_poll() -> Result<bool, TryRecvError> {
    match kani::any::<u8>() {
        0 => Ok(kani::any()),
        1 => Err(TryRecvError::Empty),
        _ => Err(TryRecvError::Closed),
    }
}

/// A verdict that is read 2 times is the same verdict. Only a verdict of the peer makes a leg
/// delivered.
#[kani::proof]
fn a_known_outcome_never_changes() {
    let before = any_outcome();
    let polled = any_poll();
    let after = before.after(&polled);

    kani::cover!(
        before == SendOutcome::Delivered && polled == Err(TryRecvError::Closed),
        "a delivered leg is read again"
    );
    kani::cover!(
        before == SendOutcome::Pending && after == SendOutcome::Delivered,
        "the verdict arrives"
    );
    kani::cover!(
        before == SendOutcome::Pending && after == SendOutcome::Pending,
        "the send is slow"
    );
    kani::cover!(
        before == SendOutcome::Failed && polled == Ok(true),
        "a failed leg is read again"
    );
    assert!(
        before == SendOutcome::Pending || after == before,
        "a second read would turn a delivered leg into a failed one"
    );
    assert!(
        after != SendOutcome::Delivered || before == after || polled == Ok(true),
        "the record would hold a leg that the peer never got"
    );
}
