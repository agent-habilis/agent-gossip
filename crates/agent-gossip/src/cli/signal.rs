//! Signal helpers for the foreground streaming commands (`discover`,
//! `a2a discover`). A directory session registers no signal handler, so a
//! streaming loop listens for SIGINT/SIGTERM itself: it leaves the mesh on
//! them, where the default action would end the process without the leave.

use tokio::signal::unix::{Signal, SignalKind, signal};

/// Resolves on SIGINT (ctrl-c) or SIGTERM — the signals a supervisor or an
/// agent uses to stop a foreground stream.
pub(super) async fn interrupted(sigterm: &mut Signal) {
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = sigterm.recv() => {}
    }
}

/// A SIGTERM stream (the project is Unix-only). Held across a loop and polled
/// via [`interrupted`].
pub(super) fn sigterm_stream() -> Signal {
    signal(SignalKind::terminate()).expect("register SIGTERM handler")
}
