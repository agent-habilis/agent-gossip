use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use habilis_network::runtime::{DaemonRecord, DaemonState, read_record, registry};

/// How long the daemons get to be gone after `SIGKILL`.
const END_WAIT: Duration = Duration::from_secs(30);

/// Kills each daemon that a lock record of `base` names, and waits until each one is gone.
///
/// A detached daemon outlives the program that started it, so a test calls this before it removes the
/// folder. The daemons get no time to leave their gossips: a graceful leave takes seconds, and nothing
/// reads it at the end of a test.
///
/// # Panics
///
/// Panics if a daemon still runs after the wait, unless the thread unwinds already.
pub fn stop_daemons_of(base: &Path) {
    let daemons = live_daemons_of(base);
    // `kill` reads pid 0 as the process group of the caller.
    let targets = daemons.iter().filter(|daemon| daemon.pid != 0);
    let pids: Vec<String> = targets.map(|daemon| daemon.pid.to_string()).collect();
    if !pids.is_empty() {
        let _ = Command::new("kill").arg("-KILL").args(&pids).status();
    }
    let end = Instant::now() + END_WAIT;
    while daemons.iter().any(is_live) && Instant::now() < end {
        thread::sleep(Duration::from_millis(10));
    }
    let survivors = daemons.iter().filter(|daemon| is_live(daemon));
    let left: Vec<u32> = survivors.map(|daemon| daemon.pid).collect();
    assert!(
        left.is_empty() || thread::panicking(),
        "daemons still run after SIGKILL: {left:?}"
    );
}

fn live_daemons_of(base: &Path) -> Vec<DaemonRecord> {
    let locks = registry(base).into_iter().flatten().filter_map(Result::ok);
    let records = locks.filter_map(|lock| read_record(&lock).ok().flatten());
    records.filter(is_live).collect()
}

fn is_live(daemon: &DaemonRecord) -> bool {
    daemon.state() == DaemonState::Live
}
