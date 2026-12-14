use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use habilis_network::protocol::UnixSecs;
use habilis_network::runtime::state_file;

use super::ready_state_file;

/// How many seconds before the start of a `ready` an error may be dated and still be the error of
/// the start that this `ready` waits for. The launcher and `ready` run side by side, so the daemon
/// can fail a moment before `ready` looks. An older error belongs to an earlier start of the same
/// session, which has the same state file.
const BEFORE_READY_SECS: u64 = 2;

/// The clock in whole seconds, as the state file writes it.
pub(super) fn now_secs() -> u64 {
    u64::try_from(UnixSecs::now().as_secs()).unwrap_or(0)
}

/// Whether a daemon is serving through `state_file` now. A start that fails must not write over it.
fn serving(state_file: &Path) -> bool {
    matches!(
        state_file::read_snapshot(state_file),
        Ok(Some(snapshot)) if snapshot.ready && ready_state_file::ready_is_fresh(snapshot.last_updated)
    )
}

/// Write `text` to `path` as one file that only the user reads, in one step: a reader sees the old
/// file or the new one, never half of it. The scratch name holds the pid, and the file is made new, so
/// 2 starts that fail at the same time never write into one scratch file.
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".tmp-failed-{}", std::process::id()));
    let scratch = PathBuf::from(name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    // A scratch file of this pid that an earlier crash left would make `create_new` fail.
    let _ = std::fs::remove_file(&scratch);
    let mut file = options.open(&scratch)?;
    let written = file
        .write_all(text.as_bytes())
        .and_then(|()| std::fs::rename(&scratch, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&scratch);
    }
    written
}

/// Put the error of a start that failed into `state_file`, as a snapshot that is not ready, for
/// `ready`: the same file and the same freshness rule as a daemon that serves. Takes a non-blocking
/// exclusive lock on `<state>.key.lock` before checking `serving` and renaming so a racing live
/// starter or serving daemon is never overwritten. A write that fails changes nothing for the
/// caller: `ready` then waits its limit, as it did before.
pub(super) fn record(state_file: &Path, error: &anyhow::Error) {
    let euid = rustix::process::geteuid().as_raw();
    let named_parent = state_file
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty());
    let parent = named_parent.unwrap_or_else(|| Path::new("."));
    let Ok(parent_meta) = std::fs::metadata(parent) else {
        return;
    };
    let foreign_owner = parent_meta.uid() != euid && parent_meta.uid() != 0;
    let writable_without_sticky =
        parent_meta.mode() & 0o022 != 0 && parent_meta.mode() & 0o1000 == 0;
    if foreign_owner || writable_without_sticky {
        return;
    }
    let lock_path = state_file.with_extension("key.lock");
    let no_link = (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits();
    let flags = i32::try_from(no_link).unwrap_or(0);
    let mut lock_options = std::fs::OpenOptions::new();
    lock_options.read(true).write(true).create(true);
    lock_options.truncate(false).mode(0o600).custom_flags(flags);
    let Ok(lock_file) = lock_options.open(&lock_path) else {
        return;
    };
    let Ok(lock_meta) = lock_file.metadata() else {
        return;
    };
    if !lock_meta.is_file() || lock_meta.uid() != euid {
        return;
    }
    if lock_file.try_lock().is_err() {
        return;
    }
    if serving(state_file) {
        return;
    }
    let snapshot = serde_json::json!({
        "ready": false,
        "last_updated": now_secs(),
        "error": format!("{error:#}"),
    });
    let _ = write_private(state_file, &snapshot.to_string());
    drop(lock_file);
}

/// The error of a start that failed, if `state_file` holds one that this `ready` may act on: the
/// snapshot is not ready, it is fresh, and it is not older than the start of the `ready` (`ready_began`,
/// in seconds) by more than a moment.
pub(super) fn read(state_file: &Path, ready_began: u64) -> Option<String> {
    let contents = std::fs::read_to_string(state_file).ok()?;
    let snapshot: serde_json::Value = serde_json::from_str(&contents).ok()?;
    if snapshot["ready"].as_bool()? {
        return None;
    }
    let last_updated = snapshot["last_updated"].as_u64()?;
    if !ready_state_file::ready_is_fresh(last_updated)
        || last_updated.saturating_add(BEFORE_READY_SECS) < ready_began
    {
        return None;
    }
    snapshot["error"].as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("start-failure-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the temp dir is writable");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .expect("the temp dir is owned by this user");
        dir.join("session.json")
    }

    fn remove_scratch(state_file: &std::path::Path) {
        let _ = std::fs::remove_dir_all(
            state_file
                .parent()
                .expect("a state file sits in its scratch folder"),
        );
    }

    #[test]
    fn a_recorded_error_is_read_back_by_a_ready_that_began_after_it() {
        let state_file = scratch("round-trip");
        assert_eq!(
            super::read(&state_file, 0),
            None,
            "a session that never failed has no error"
        );
        super::record(&state_file, &anyhow::anyhow!("max connections is 4"));
        let now = super::now_secs();
        assert_eq!(
            super::read(&state_file, now).as_deref(),
            Some("max connections is 4"),
            "the error that a failed start recorded is the one that is read"
        );
        remove_scratch(&state_file);
    }

    #[test]
    fn an_error_older_than_the_ready_that_looks_is_not_read() {
        let state_file = scratch("stale");
        super::record(&state_file, &anyhow::anyhow!("an earlier start"));
        let later = super::now_secs() + 10;
        assert_eq!(
            super::read(&state_file, later),
            None,
            "the error of an earlier start of the session must not end the wait of a later one"
        );
        remove_scratch(&state_file);
    }

    #[test]
    fn a_failed_start_does_not_write_over_a_daemon_that_serves() {
        let state_file = scratch("serving");
        let now = super::now_secs();
        std::fs::write(
            &state_file,
            format!(r#"{{"ready": true, "last_updated": {now}, "nickname": "alive"}}"#),
        )
        .expect("the temp dir is writable");
        super::record(&state_file, &anyhow::anyhow!("another daemon already runs"));
        let kept = std::fs::read_to_string(&state_file).expect("the file is still there");
        assert!(
            kept.contains(r#""ready": true"#) && kept.contains("alive"),
            "the state of the daemon that serves is kept: {kept}"
        );
        assert_eq!(
            super::read(&state_file, now),
            None,
            "a serving file is no failure"
        );
        remove_scratch(&state_file);
    }

    #[test]
    fn the_snapshot_of_a_failed_start_is_private_to_the_user() {
        let state_file = scratch("mode");
        super::record(&state_file, &anyhow::anyhow!("a start that failed"));
        let mode = std::fs::metadata(&state_file)
            .expect("the file was written")
            .permissions()
            .mode();
        assert_eq!(
            mode & 0o777,
            0o600,
            "the state file of the engine is private, and so is this"
        );
        remove_scratch(&state_file);
    }

    #[test]
    fn a_held_key_lock_prevents_record_from_writing_over_a_starting_daemon() {
        let state_file = scratch("locked");
        let lock_path = state_file.with_extension("key.lock");
        let mut holder_options = std::fs::OpenOptions::new();
        holder_options.read(true).write(true).create(true);
        holder_options.truncate(false);
        let holder = holder_options
            .open(&lock_path)
            .expect("the temp dir accepts a lock file");
        holder
            .lock()
            .expect("no other process holds this test lock");

        super::record(&state_file, &anyhow::anyhow!("second start raced"));
        assert!(
            !state_file.exists(),
            "while another daemon holds the key lock, a failed start must not touch the state file"
        );

        // A child that a parallel test spawns can hold a copy of the descriptor until it execs, and the
        // close does not free the lock for that copy; only an explicit unlock frees it for every copy.
        holder
            .unlock()
            .expect("the lock is held by this test, so it can be released");
        drop(holder);
        super::record(&state_file, &anyhow::anyhow!("lock is free now"));
        let now = super::now_secs();
        assert_eq!(
            super::read(&state_file, now).as_deref(),
            Some("lock is free now"),
            "once the key lock is free, a failed start records its error"
        );
        remove_scratch(&state_file);
    }
}
