use habilis_network::ops::SendVerdict;
use tokio::sync::oneshot::error::TryRecvError;

use super::SendOutcome;

fn any_outcome() -> SendOutcome {
    match kani::any::<u8>() {
        0 => SendOutcome::Pending,
        1 => SendOutcome::Counts,
        _ => SendOutcome::Dropped,
    }
}

fn any_poll() -> Result<SendVerdict, TryRecvError> {
    match kani::any::<u8>() {
        0 => Ok(SendVerdict::Delivered),
        1 => Ok(SendVerdict::NotDelivered(String::new())),
        2 => Ok(SendVerdict::Unconfirmed(String::new())),
        3 => Err(TryRecvError::Empty),
        _ => Err(TryRecvError::Closed),
    }
}

/// A verdict that is read 2 times is the same verdict. A leg that the peer did not get counts only
/// if it is an end with an unknown outcome.
#[kani::proof]
fn a_known_outcome_never_changes() {
    let before = any_outcome();
    let polled = any_poll();
    let ends_the_task = kani::any();
    let after = before.after(&polled, ends_the_task);
    let is_unknown = matches!(
        polled,
        Ok(SendVerdict::Unconfirmed(_)) | Err(TryRecvError::Closed)
    );
    let arrived = matches!(polled, Ok(SendVerdict::Delivered));

    kani::cover!(
        before == SendOutcome::Counts && matches!(polled, Err(TryRecvError::Closed)),
        "a leg that counts is read again"
    );
    kani::cover!(
        before == SendOutcome::Pending && after == SendOutcome::Counts && is_unknown,
        "an end with an unknown outcome counts"
    );
    kani::cover!(
        before == SendOutcome::Pending && after == SendOutcome::Pending,
        "the send is slow"
    );
    kani::cover!(
        before == SendOutcome::Dropped && arrived,
        "a dropped leg is read again"
    );
    assert!(
        before == SendOutcome::Pending || after == before,
        "a second read would turn a leg that counts into a dropped one"
    );
    assert!(
        after != SendOutcome::Counts || before == after || arrived || (ends_the_task && is_unknown),
        "the record would hold a leg that the peer never got"
    );
    assert!(
        !(before == SendOutcome::Pending && ends_the_task && is_unknown)
            || after == SendOutcome::Counts,
        "a cancel would follow an end that the peer can hold"
    );
}
