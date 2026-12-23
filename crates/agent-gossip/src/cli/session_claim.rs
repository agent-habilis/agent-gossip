use std::fs::File;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;

use super::{runtime_lock, session};
use crate::process_ref::{ProcessLife, ProcessRef};

/// How often a daemon that holds the claim of its session checks whether it serves yet.
const READY_CHECK_EVERY: Duration = Duration::from_millis(50);

/// How long a start waits for another start of its session to serve. Below the 30 s that the `--detach`
/// launcher waits for its daemon, so the launcher hears this refusal and not a timeout.
const CLAIM_WAIT: Duration = Duration::from_secs(20);

const LOCK_PREFIX: &str = "session-";
const LOCK_SUFFIX: &str = ".lock";

/// The right of one daemon to start for its session. A session is in at most one room, so the check that
/// it is in none and the start that puts it in one must be one step for every process of the session:
/// the MCP servers and the CLI. The claim holds a lock file of the session across both, until the daemon
/// serves, when its record and its state file show the room to the next start.
pub(super) struct SessionClaim {
    _lock: File,
}

impl SessionClaim {
    pub(super) fn take(owner: ProcessRef) -> Result<Self> {
        Self::take_in(&crate::runtime_base(), owner, CLAIM_WAIT)
    }

    /// The claim, once no other start of the session holds it, waiting up to `wait`: a start that
    /// holds it serves soon, and then its room is the refusal.
    fn take_in(base: &Path, owner: ProcessRef, wait: Duration) -> Result<Self> {
        let deadline = std::time::Instant::now() + wait;
        let lock = loop {
            if let Some(lock) = runtime_lock::try_hold(base, &lock_name(owner))? {
                break lock;
            }
            if std::time::Instant::now() >= deadline {
                anyhow::bail!(
                    "another start of this session is still under way — a session is in one gossip at a time"
                );
            }
            std::thread::sleep(READY_CHECK_EVERY);
        };
        if let Some(refusal) = refusal_in(base, owner) {
            anyhow::bail!("{refusal}");
        }
        Ok(Self { _lock: lock })
    }

    /// Hold the claim until `ready` is set. A start that fails before it ends the process, and the kernel
    /// lets the lock go.
    pub(super) async fn release_when_ready(self, ready: Arc<AtomicBool>) {
        while !ready.load(Ordering::Acquire) {
            tokio::time::sleep(READY_CHECK_EVERY).await;
        }
    }
}

/// The refusal of a start of `owner`'s session, if it is already in a room. The MCP join tools ask it
/// before a launch; the daemon asks it again under the claim, which is what holds against a race.
pub(crate) fn refusal(owner: ProcessRef) -> Option<String> {
    refusal_in(&crate::runtime_base(), owner)
}

/// The agent must hear which room holds the session, so the user can leave it on purpose: a silent
/// switch would drop a room that peers still talk to. A room that is not ready yet has no name, so its
/// gossip id stands in.
fn refusal_in(base: &Path, owner: ProcessRef) -> Option<String> {
    // A base the engine refuses could hide a room of the session, so nothing may start in it.
    let rooms = match session::owned_daemons_in(base, owner) {
        Ok(rooms) => rooms,
        Err(error) => return Some(super::base_check::refusal(&error).to_string()),
    };
    let room = rooms.first()?;
    let label = room
        .name
        .as_ref()
        .map_or_else(|| room.gossip.clone(), |name| format!("#{name}"));
    Some(format!(
        "already in {label} as `{}` — leave first: a session is in one gossip at a time",
        room.nickname
    ))
}

fn lock_name(owner: ProcessRef) -> String {
    format!("{LOCK_PREFIX}{}-{}{LOCK_SUFFIX}", owner.pid, owner.start)
}

fn owner_of_lock(file_name: &str) -> Option<ProcessRef> {
    let middle = file_name
        .strip_prefix(LOCK_PREFIX)?
        .strip_suffix(LOCK_SUFFIX)?;
    let (pid, start) = middle.split_once('-')?;
    Some(ProcessRef {
        pid: pid.parse().ok()?,
        start: start.parse().ok()?,
    })
}

/// Remove the claim lock of each session that has ended, so the runtime folder keeps one file per live
/// session and not one per session ever run. A lock that a process still holds stays: removing it would
/// split the lock across two inodes.
pub(super) fn sweep_ended(base: &Path) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let ended = name
            .to_str()
            .and_then(owner_of_lock)
            .is_some_and(|owner| owner.life() == ProcessLife::Ended);
        if !ended {
            continue;
        }
        let path = entry.path();
        let Ok(file) = File::open(&path) else {
            continue;
        };
        if file.try_lock().is_ok() {
            let _ = std::fs::remove_file(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Barrier};

    use super::{SessionClaim, lock_name, owner_of_lock, sweep_ended};
    use crate::process_ref::ProcessRef;

    /// A mesh id that the engine accepts, for the records that these tests write.
    const MESH: &str = "3HUwLw2tgo15FvgqRBckue6iTFfSwuAXidiQuA6vrpoYZpSug11nR6g5rzaEsLjyLnD2wctm";

    fn scratch(name: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("claim-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("locks")).expect("the temp dir is writable");
        base
    }

    fn own() -> ProcessRef {
        ProcessRef::live(std::process::id()).expect("the test process runs")
    }

    /// Write the registry record and the state file of a ready daemon that `owner` owns, served by
    /// this test process.
    fn plant_room(base: &Path, owner: ProcessRef) {
        let state = base.join("cool-team.state.json");
        let document = serde_json::json!({
            "name": "cool-team",
            "nickname": "one-two",
            "owner": owner,
        });
        std::fs::write(&state, document.to_string()).expect("the temp dir is writable");
        let record = serde_json::json!({
            "pid": own().pid,
            "start": own().start,
            "mesh": MESH,
            "nickname": "one-two",
            "state_file": state,
        });
        let lock = base.join("locks").join("3HUwLw2tgo15FvgqRBc-one-two.lock");
        std::fs::write(lock, format!("{record}\n")).expect("the temp dir is writable");
    }

    #[test]
    fn a_session_in_a_room_is_refused_a_second_one_with_the_room_named() {
        let base = scratch("refused");
        let owner = own();
        plant_room(&base, owner);

        let refused = SessionClaim::take_in(&base, owner, super::CLAIM_WAIT).map(drop);

        let _ = std::fs::remove_dir_all(&base);
        let error = refused
            .expect_err("a session is in one gossip at a time")
            .to_string();
        assert!(
            error.contains("already in #cool-team as `one-two` — leave first"),
            "the agent can tell the user which room to leave: {error}"
        );
    }

    #[test]
    fn a_room_of_another_session_does_not_hold_this_one() {
        let base = scratch("other-session");
        let other = ProcessRef {
            start: own().start + 1,
            ..own()
        };
        plant_room(&base, other);

        let taken = SessionClaim::take_in(&base, own(), super::CLAIM_WAIT).map(drop);

        let _ = std::fs::remove_dir_all(&base);
        assert!(taken.is_ok(), "each session has its own room: {taken:?}");
    }

    /// Two starts of one session at once: the second waits for the claim of the first, and then sees the
    /// room that the first one started, so it is refused. Here the first start plants its room while
    /// it holds the claim, as a daemon writes its record and its state file before it serves.
    #[test]
    fn two_starts_of_one_session_at_once_put_it_in_one_room() {
        let base = scratch("race");
        let owner = own();
        let at_once = Arc::new(Barrier::new(2));
        let starts: Vec<_> = (0..2)
            .map(|_| {
                let base = base.clone();
                let at_once = Arc::clone(&at_once);
                std::thread::spawn(move || {
                    at_once.wait();
                    let claim = SessionClaim::take_in(&base, owner, super::CLAIM_WAIT)?;
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    plant_room(&base, owner);
                    drop(claim);
                    anyhow::Ok(())
                })
            })
            .collect();
        let joined = starts.into_iter().map(std::thread::JoinHandle::join);
        let results: Vec<anyhow::Result<()>> = joined
            .map(|start| start.expect("a start thread does not panic"))
            .collect();

        let _ = std::fs::remove_dir_all(&base);
        let started = results.iter().filter(|result| result.is_ok()).count();
        assert_eq!(
            started, 1,
            "the check and the start are one step: {results:?}"
        );
    }

    /// A start still under way past the wait is named, so the caller does not see a bare timeout.
    #[test]
    fn a_start_that_holds_the_claim_too_long_is_named_in_the_refusal() {
        let base = scratch("held");
        let owner = own();
        let held = SessionClaim::take_in(&base, owner, super::CLAIM_WAIT)
            .expect("no other start holds the claim");

        let refused =
            SessionClaim::take_in(&base, owner, std::time::Duration::from_millis(100)).map(drop);

        drop(held);
        let _ = std::fs::remove_dir_all(&base);
        let error = refused
            .expect_err("the first start still holds the claim")
            .to_string();
        assert!(
            error.contains("another start of this session is still under way"),
            "{error}"
        );
    }

    #[test]
    fn the_lock_name_gives_back_its_session() {
        let owner = ProcessRef {
            pid: 4242,
            start: 17,
        };
        assert_eq!(
            owner_of_lock(&lock_name(owner)),
            Some(owner),
            "a round trip"
        );
        assert_eq!(owner_of_lock("plug.lock"), None, "another lock is no claim");
        assert_eq!(owner_of_lock("session-4242.lock"), None, "a cut name");
    }

    #[test]
    fn the_sweep_removes_the_lock_of_an_ended_session_and_keeps_a_live_one() {
        let base = scratch("sweep");
        let live = own();
        let ended = ProcessRef {
            start: live.start + 1,
            ..live
        };
        for owner in [live, ended] {
            std::fs::write(base.join(lock_name(owner)), "").expect("the temp dir is writable");
        }

        sweep_ended(&base);

        let live_kept = base.join(lock_name(live)).exists();
        let ended_kept = base.join(lock_name(ended)).exists();
        let _ = std::fs::remove_dir_all(&base);
        assert!(live_kept, "a live session can still claim");
        assert!(!ended_kept, "nobody claims for an ended session");
    }
}
