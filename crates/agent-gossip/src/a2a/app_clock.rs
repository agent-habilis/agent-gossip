use std::time::Instant;

/// The time of the task layer, read from the clock of the runtime: a test that pauses that clock
/// moves every deadline and every age with it.
pub(crate) fn now() -> Instant {
    tokio::time::Instant::now().into_std()
}
