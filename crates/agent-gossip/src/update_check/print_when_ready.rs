use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::check_for_update::check_for_update;

const READY_POLL: Duration = Duration::from_millis(50);

/// For a daemon started without `--state-file`, print the update warning to
/// stderr once the engine has emitted `Ready`, so that it follows the identity
/// line and never leads it. Never stdout, which carries only JSON events.
///
/// Waits on the flag the sink sets, so a start that fails prints nothing: the
/// process ends and takes this task with it. A write error is dropped; a
/// closed stderr must not panic the daemon.
pub(crate) async fn print_when_ready(ready_seen: Arc<AtomicBool>) {
    // In scope here, where the one macro that needs it is called.
    use std::io::Write as _;

    let Some(notice) = check_for_update().await else {
        return;
    };
    while !ready_seen.load(Ordering::Acquire) {
        tokio::time::sleep(READY_POLL).await;
    }
    let _ = writeln!(std::io::stderr(), "{}", notice.display());
}
