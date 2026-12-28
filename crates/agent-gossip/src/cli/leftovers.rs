use std::fs::{File, TryLockError};
use std::io::Read;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use habilis_network::runtime::{DaemonState, read_record, registry, state_file};
use habilis_network::util::mesh_runtime_dir;

use super::{base_check, private_folder};
use crate::a2a::task_list_file::{StatePathKind, TaskListFile};

/// The name that a sweep adds to a chunk folder that it sets aside, then the pid of the sweep.
const ASIDE_MARK: &str = ".removing-";

/// The tracing log of a member that does not run is the record of why its run ended. It stays this long
/// before the scan removes it.
const DEAD_LOG_KEEP: Duration = Duration::from_hours(7 * 24);

/// Bounded wait for `<state>.key.lock` after `wait_daemon_lock` confirms a clean exit: on
/// `process::exit(0)` the kernel closes file descriptors in table order, so `daemon_lock` can
/// release a few milliseconds before `key.lock`.
const CLEAN_LEAVE_KEY_LOCK_WAIT: Duration = Duration::from_millis(500);

/// Poll interval while waiting for an exiting daemon's `key.lock` descriptor to close.
const CLEAN_LEAVE_KEY_LOCK_POLL: Duration = Duration::from_millis(5);

/// Maximum size of a daemon readiness JSON snapshot read during stale-file cleanup. A legitimate
/// state file is a few hundred bytes; anything larger is left untouched rather than buffered.
const MAX_STATE_FILE_BYTES: usize = 64 * 1024;

/// Remove the tracing logs in the runtime base that are old and have no member behind them, and the mesh
/// folder that this removal emptied. It takes no lock and asks no daemon: it reads only the age of a file
/// and whether a socket sits beside it.
///
/// A daemon removes its own socket and chunk folder at a clean stop. What a killed daemon leaves is
/// removed by [`sweep_dead_members`].
pub(super) fn sweep_logs(base: &Path) {
    // Removes nothing from a base that another user can change; the refusal is reported by `doctor`, `leave`, `session`
    // and `send`, not here.
    if base_check::trusted(base).is_err() {
        return;
    }
    sweep_orphan_logs(base, SystemTime::now());
}

/// Remove the control socket and the chunk folder of each member whose daemon was killed. A member is
/// dead when its lock file holds a record that names a process that is gone, or a process with another
/// start (the pid was reused), and nobody holds its lock.
///
/// Nothing waits, and no daemon is asked. The lock is tried without blocking and kept while the socket
/// is removed and the chunk folder is renamed, 2 steps with no cost that grows with the files: a daemon
/// that starts for the member takes the lock first, so it never loses the socket that it just made, and
/// a start that comes in that moment is refused as it is in the stop wait of `leave`. The renamed folder
/// is deleted after the lock is let go, because the delete takes as long as the folder is large.
pub(super) fn sweep_dead_members(base: &Path) {
    // Removes nothing from a base that another user can change, as `sweep_logs`: a foreground start
    // sweeps before the engine checks the base.
    if base_check::trusted(base).is_err() {
        return;
    }
    super::session_claim::sweep_ended(base);
    let Ok(locks) = registry(base) else {
        return;
    };
    for lock in locks.flatten() {
        sweep_dead_member(base, &lock);
    }
}

fn sweep_dead_member(base: &Path, lock: &Path) {
    let dead =
        |record: &habilis_network::runtime::DaemonRecord| record.state() == DaemonState::Gone;
    let Some(record) = read_record(lock).ok().flatten().filter(dead) else {
        return;
    };
    let Ok(file) = File::open(lock) else {
        return;
    };
    // A running daemon holds this lock, and so does a daemon that is starting. Either way nothing is
    // removed. Any other failure of the try also leaves the files.
    if file.try_lock().is_err() {
        return;
    }
    // The record is read again with the lock kept: a daemon that ended its start before the try wrote a
    // new record, and that record is not the one that was judged.
    if read_record(lock).ok().flatten().as_ref() != Some(&record) {
        return;
    }
    remove_stale_state_file(&record.state_file, record.pid);
    let dir = mesh_runtime_dir(base, record.mesh.as_str());
    // A link in the place of the mesh folder points at files that are not of this member, and the
    // paths below would follow it. The scan of old logs skips such a folder in the same way.
    if !std::fs::symlink_metadata(&dir).is_ok_and(|meta| meta.file_type().is_dir()) {
        return;
    }
    remove_socket(&dir.join(format!("{}.ipc.sock", record.nickname.as_str())));
    set_aside(&dir.join(format!("{}.chunks", record.nickname.as_str())));
    drop(file);
    remove_set_aside(&dir, record.nickname.as_str());
}

/// Open `<state_file>.key.lock` with `O_NOFOLLOW | O_NONBLOCK` after verifying that no other user
/// can swap files in the parent folder ([`private_folder::is_private`]), and checking `fstat`
/// ownership on the opened handle.
fn open_key_lock_file(state_file: &Path) -> Option<File> {
    let euid = rustix::process::geteuid().as_raw();
    let named_parent = state_file
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty());
    let parent = named_parent.unwrap_or_else(|| Path::new("."));
    let parent_meta = std::fs::metadata(parent).ok()?;
    if !parent_meta.file_type().is_dir() || !private_folder::is_private(&parent_meta) {
        return None;
    }
    let lock_path = state_file.with_extension("key.lock");
    let no_link = (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits();
    let flags = i32::try_from(no_link).unwrap_or(0);
    let mut lock_options = std::fs::OpenOptions::new();
    lock_options.read(true).write(true).create(true);
    lock_options.truncate(false).mode(0o600).custom_flags(flags);
    let lock_file = lock_options.open(&lock_path).ok()?;
    let lock_meta = lock_file.metadata().ok()?;
    if !lock_meta.is_file() || lock_meta.uid() != euid {
        return None;
    }
    Some(lock_file)
}

/// Acquire a non-blocking exclusive lock on `<state_file>.key.lock`.
fn try_lock_key_file(state_file: &Path) -> Option<File> {
    let lock_file = open_key_lock_file(state_file)?;
    lock_file.try_lock().ok()?;
    Some(lock_file)
}

/// Whether `daemon_lock` already records a different daemon than `exited` (even if it already
/// crashed, its identity files belong to that replacement run).
fn has_replacement_daemon(daemon_lock: &Path, exited: (u32, u64)) -> bool {
    let record = read_record(daemon_lock).ok().flatten();
    record.is_some_and(|record| (record.pid, u64::from(record.start)) != exited)
}

/// Remove a crashed daemon's stale state file (regular file only, never a symlink) without
/// touching its `.key` or `.run` files, only while holding `<state>.key.lock` and only when the
/// JSON snapshot's `"pid"` matches `expected_pid` (so a fresh `ready: false` `start_failure`
/// snapshot or a restarted daemon's state file is never unlinked).
fn remove_stale_state_file(path: &Path, expected_pid: u32) {
    let Some(key_lock) = try_lock_key_file(path) else {
        return;
    };
    let euid = rustix::process::geteuid().as_raw();
    let no_link = (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits();
    let flags = i32::try_from(no_link).unwrap_or(0);
    let mut open_opts = std::fs::OpenOptions::new();
    open_opts.read(true).custom_flags(flags);
    let Ok(state_file) = open_opts.open(path) else {
        return;
    };
    let Ok(meta) = state_file.metadata() else {
        return;
    };
    if !meta.is_file() || meta.uid() != euid {
        return;
    }
    let limit = u64::try_from(MAX_STATE_FILE_BYTES + 1).unwrap_or(u64::MAX);
    let mut bytes = Vec::new();
    if state_file.take(limit).read_to_end(&mut bytes).is_err() {
        return;
    }
    if bytes.len() > MAX_STATE_FILE_BYTES {
        return;
    }
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return;
    };
    let pid = json.get("pid").and_then(serde_json::Value::as_u64);
    if pid == Some(u64::from(expected_pid)) && state_file::check_state_file(path).is_ok() {
        // The task list beside it goes: its labels are the user's words. The sweep does not know who chose the
        // path, so only a list that names its writer goes.
        let list = TaskListFile::beside(path);
        if TaskListFile::check(&list, StatePathKind::Named).is_ok() {
            let _ = std::fs::remove_file(list);
        }
        // A leave of a replaced run keeps the keys of the member only while the state file is there.
        if json.get("superseded_by").is_none() {
            let _ = std::fs::remove_file(path);
        }
    }
    drop(key_lock);
}

/// Remove the `.key` and `.run` files beside `state_file` after an explicit `agent-gossip leave`
/// confirmed that the daemon exited cleanly. Acquires `<state>.key.lock` first (retrying briefly
/// if the exiting process's kernel FD teardown closed `daemon_lock` ahead of `key.lock`), and
/// aborts without removing anything if a new daemon has already started or recreated `state_file`. A replaced
/// run leaves its state file, which stops this too.
pub(super) fn remove_clean_leave_keys(state_file: &Path, daemon_lock: &Path, exited: (u32, u64)) {
    let Some(lock_file) = open_key_lock_file(state_file) else {
        return;
    };
    let deadline = Instant::now() + CLEAN_LEAVE_KEY_LOCK_WAIT;
    loop {
        match lock_file.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) => {
                if has_replacement_daemon(daemon_lock, exited)
                    || std::fs::symlink_metadata(state_file).is_ok()
                    || Instant::now() >= deadline
                {
                    return;
                }
                std::thread::sleep(CLEAN_LEAVE_KEY_LOCK_POLL);
            }
            Err(TryLockError::Error(_)) => return,
        }
    }
    if has_replacement_daemon(daemon_lock, exited) || std::fs::symlink_metadata(state_file).is_ok()
    {
        drop(lock_file);
        return;
    }
    // A file that no run wrote can be at one of these names by now. The cleanup asks what a run wrote, not who can
    // read it.
    if state_file::check_state_path(state_file).is_err() {
        return;
    }
    let euid = rustix::process::geteuid().as_raw();
    for extension in ["key", "run", "run.tmp"] {
        let target = state_file.with_extension(extension);
        if std::fs::symlink_metadata(&target)
            .is_ok_and(|meta| meta.file_type().is_file() && meta.uid() == euid)
        {
            let _ = std::fs::remove_file(&target);
        }
    }
    drop(lock_file);
}

/// The folder of the chunks goes by a rename to a name that no daemon uses, so that the lock is not kept
/// for the delete.
fn set_aside(path: &Path) {
    let is_folder = std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_dir());
    if !is_folder {
        return;
    }
    let mut aside = path.as_os_str().to_owned();
    aside.push(format!("{ASIDE_MARK}{}", std::process::id()));
    let _ = std::fs::rename(path, aside);
}

/// Delete each folder that a sweep set aside for this member, the one of this sweep and the one of an
/// earlier sweep that ended before its delete.
fn remove_set_aside(dir: &Path, nickname: &str) {
    let prefix = format!("{nickname}.chunks{ASIDE_MARK}");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            remove_folder(&entry.path());
        }
    }
}

fn remove_socket(path: &Path) {
    // `symlink_metadata` does not follow a link, so a link in this place is never removed.
    let is_socket = std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_socket());
    if is_socket {
        let _ = std::fs::remove_file(path);
    }
}

fn remove_folder(path: &Path) {
    let is_folder = std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_dir());
    if is_folder {
        let _ = std::fs::remove_dir_all(path);
    }
}

/// A log with no socket beside it that is 7 days old. A member that runs has its socket, so its log is
/// skipped.
fn sweep_orphan_logs(base: &Path, now: SystemTime) {
    let member_folders = std::fs::read_dir(base).into_iter().flatten().flatten();
    for folder in member_folders {
        let dir = folder.path();
        let is_folder = std::fs::symlink_metadata(&dir).is_ok_and(|meta| meta.file_type().is_dir());
        if !is_folder {
            continue;
        }
        let mut removed_any = false;
        for file in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = file.file_name();
            let Some(nickname) = name
                .to_str()
                .and_then(|name| name.strip_suffix(".tracing.log"))
            else {
                continue;
            };
            let socket = dir.join(format!("{nickname}.ipc.sock"));
            if std::fs::symlink_metadata(socket).is_err() && remove_old_log(&file.path(), now) {
                removed_any = true;
            }
        }
        // `remove_dir` refuses a folder that holds anything. Only a folder that this scan emptied goes: an
        // empty folder that the scan did not empty can be the folder that a starting daemon just made.
        if removed_any {
            let _ = std::fs::remove_dir(&dir);
        }
    }
}

fn remove_old_log(path: &Path, now: SystemTime) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !metadata.file_type().is_file() {
        return false;
    }
    let Ok(modified) = metadata.modified() else {
        return false;
    };
    // A file dated in the future gives no age, and it is not old.
    let Ok(age) = now.duration_since(modified) else {
        return false;
    };
    age >= DEAD_LOG_KEEP && std::fs::remove_file(path).is_ok()
}

#[cfg(test)]
mod tests {
    use std::fs::DirBuilder;
    use std::os::unix::fs::{DirBuilderExt as _, symlink};
    use std::os::unix::net::UnixListener;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    use habilis_network::protocol::MeshId;
    use habilis_network::util::mesh_runtime_dir;

    use super::{DEAD_LOG_KEEP, sweep_dead_members, sweep_logs, sweep_orphan_logs};
    use crate::cli::base_check::fixtures::Bases;

    fn scratch(name: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("leftovers-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        // Mode 0700 at any umask: create_dir_all gives 0775 at umask 002, which the registry refuses.
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&base)
            .expect("the temp dir is writable");
        base
    }

    /// A socket file that no process listens at: what a `SIGKILL`ed daemon leaves.
    fn stale_socket(path: &Path) {
        drop(UnixListener::bind(path).expect("the folder is writable"));
    }

    #[test]
    fn an_old_log_with_no_socket_goes_and_one_beside_a_socket_stays() {
        let base = scratch("orphan");
        let gone = base.join("goneone");
        let running = base.join("runnings");
        std::fs::create_dir_all(&gone).expect("writable");
        std::fs::create_dir_all(&running).expect("writable");
        let orphan = gone.join("dead-one.tracing.log");
        std::fs::write(&orphan, "log").expect("writable");
        let kept = running.join("live-two.tracing.log");
        std::fs::write(&kept, "log").expect("writable");
        stale_socket(&running.join("live-two.ipc.sock"));
        let much_later = SystemTime::now() + DEAD_LOG_KEEP * 2;

        sweep_orphan_logs(&base, SystemTime::now());
        assert!(
            orphan.exists(),
            "a log that is not old is the record of a recent run"
        );

        sweep_orphan_logs(&base, much_later);
        assert!(
            !orphan.exists(),
            "a week-old log of a member that is not running is only disk use"
        );
        assert!(!gone.exists(), "and its empty folder with it");
        assert!(
            kept.exists(),
            "a log beside a socket is a member that this scan does not judge"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// An old log of a member that does not run, in a mesh folder of `base`.
    fn plant_old_log(base: &Path) -> PathBuf {
        let folder = base.join("deadmesh");
        std::fs::create_dir_all(&folder).expect("the base is writable");
        let log = folder.join("dead-one.tracing.log");
        std::fs::write(&log, "log").expect("the folder is writable");
        let eight_days = Duration::from_hours(8 * 24);
        let file = std::fs::File::options()
            .write(true)
            .open(&log)
            .expect("the log was just made");
        file.set_modified(SystemTime::now() - eight_days)
            .expect("the file system keeps a modified time");
        log
    }

    #[test]
    fn a_base_that_is_a_link_or_open_to_others_is_not_swept() {
        let bases = Bases::new("sweep");
        for (what, base) in [("a link", &bases.linked), ("a 0777 folder", &bases.open)] {
            let log = plant_old_log(base);
            sweep_logs(base);
            assert!(
                log.exists(),
                "{what}: a sweep removes nothing from a base that another user can change"
            );
        }
    }

    #[test]
    fn a_dead_member_sweep_leaves_a_base_that_is_a_link_or_open_to_others_alone() {
        let bases = Bases::new("sweep-members");
        for (what, base) in [("a link", &bases.linked), ("a 0777 folder", &bases.open)] {
            // An ended session's claim: the sweep would remove it from a private base.
            let claim = base.join("session-999999-1.lock");
            std::fs::write(&claim, "").expect("the folder is writable");
            sweep_dead_members(base);
            assert!(
                claim.exists(),
                "{what}: a sweep removes nothing from a base that another user can change"
            );
        }
        let claim = bases.private.join("session-999999-1.lock");
        std::fs::write(&claim, "").expect("the folder is writable");
        sweep_dead_members(&bases.private);
        assert!(
            !claim.exists(),
            "an ended session's claim in a private base is removed"
        );
    }

    #[test]
    fn a_private_base_is_still_swept() {
        let bases = Bases::new("sweep-private");
        let log = plant_old_log(&bases.private);
        sweep_logs(&bases.private);
        assert!(!log.exists(), "a week-old log in a private base is removed");
    }

    #[test]
    fn an_empty_folder_that_the_scan_did_not_empty_stays() {
        let base = scratch("fresh-folder");
        let fresh = base.join("freshfolder");
        std::fs::create_dir_all(&fresh).expect("writable");

        sweep_orphan_logs(&base, SystemTime::now() + DEAD_LOG_KEEP * 2);

        assert!(
            fresh.exists(),
            "a folder that the scan did not empty can be the folder of a daemon that is starting"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_sweep_removes_the_chunk_folder_that_an_earlier_sweep_set_aside() {
        let base = scratch("set-aside");
        let mesh = MeshId::from("AbCdEf1234");
        let dir = mesh_runtime_dir(&base, mesh.as_str());
        let chunks = dir.join("swift-cedar.chunks");
        let earlier = dir.join("swift-cedar.chunks.removing-77");
        let other_member = dir.join("calm-reef.chunks.removing-77");
        for folder in [&chunks, &earlier, &other_member] {
            std::fs::create_dir_all(folder).expect("writable");
            std::fs::write(folder.join("chunk"), "bytes").expect("writable");
        }
        let locks = base.join("locks");
        std::fs::create_dir_all(&locks).expect("writable");
        let record = serde_json::json!({
            "pid": 2_000_000_000_u32,
            "start": 1,
            "mesh": mesh.as_str(),
            "nickname": "swift-cedar",
            "state_file": base.join("session.json"),
        });
        std::fs::write(locks.join("dead.lock"), format!("{record}\n")).expect("writable");

        sweep_dead_members(&base);

        assert!(
            !chunks.exists() && !earlier.exists(),
            "the chunk folder and the one that an earlier sweep set aside are removed"
        );
        assert!(
            other_member.exists(),
            "the folder of another member is not the business of this sweep"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The state file of a daemon of the process `pid`.
    fn dead_snapshot(pid: u32) -> String {
        format!(r#"{{"ready":true,"last_updated":1,"pid":{pid}}}"#)
    }

    /// The member key file of a run with no recorded run: a seed and 8 bytes of zeros.
    fn key_of_a_run() -> Vec<u8> {
        [[7_u8; 32].as_slice(), [0; 8].as_slice()].concat()
    }

    fn place_private(path: &Path, contents: &[u8]) {
        use std::os::unix::fs::PermissionsExt as _;

        std::fs::write(path, contents).expect("writable");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .expect("an own file");
    }

    #[test]
    fn a_sweep_keeps_a_file_at_the_state_path_that_no_run_wrote() {
        let base = scratch("foreign-state");
        let mesh = MeshId::from("AbCdEf1234");
        std::fs::create_dir_all(mesh_runtime_dir(&base, mesh.as_str())).expect("writable");
        let notes = base.join("notes.json");
        let dead_pid = 2_000_000_000_u32;
        let words = format!(r#"{{"pid":{dead_pid},"note":"mine"}}"#);
        std::fs::write(&notes, &words).expect("writable");
        let locks = base.join("locks");
        std::fs::create_dir_all(&locks).expect("writable");
        let record = serde_json::json!({
            "pid": dead_pid,
            "start": 1,
            "mesh": mesh.as_str(),
            "nickname": "swift-cedar",
            "state_file": notes,
        });
        std::fs::write(locks.join("dead.lock"), format!("{record}\n")).expect("writable");

        sweep_dead_members(&base);

        let kept = std::fs::read_to_string(&notes).expect("the file stays");
        assert_eq!(kept, words, "the words of the user are not lost");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_clean_leave_keeps_a_file_at_a_key_path_that_no_run_wrote() {
        use std::os::unix::fs::PermissionsExt as _;

        let base = scratch("clean-leave-foreign");
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700))
            .expect("the temp base is owned by this user");
        let state_file = base.join("member.json");
        let notes = state_file.with_extension("key");
        place_private(&notes, b"keep me\n");
        let daemon_lock = base.join("daemon.lock");
        let record = serde_json::json!({
            "pid": 2_000_000_011_u32,
            "start": 1,
            "mesh": "AbCdEf1234",
            "nickname": "warm-larch",
            "state_file": state_file,
        });
        std::fs::write(&daemon_lock, format!("{record}\n")).expect("writable");

        super::remove_clean_leave_keys(&state_file, &daemon_lock, (2_000_000_011_u32, 1));

        let kept = std::fs::read_to_string(&notes).expect("the file stays");
        assert_eq!(kept, "keep me\n", "the words of the user are not lost");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_clean_leave_removes_the_key_of_a_run_whatever_its_mode() {
        use std::os::unix::fs::PermissionsExt as _;

        let base = scratch("clean-leave-open-key");
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700))
            .expect("the temp base is owned by this user");
        let state_file = base.join("member.json");
        let key_file = state_file.with_extension("key");
        std::fs::write(&key_file, key_of_a_run()).expect("writable");
        std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o644))
            .expect("an own file");
        let daemon_lock = base.join("daemon.lock");
        let record = serde_json::json!({
            "pid": 2_000_000_012_u32,
            "start": 1,
            "mesh": "AbCdEf1234",
            "nickname": "warm-larch",
            "state_file": state_file,
        });
        std::fs::write(&daemon_lock, format!("{record}\n")).expect("writable");

        super::remove_clean_leave_keys(&state_file, &daemon_lock, (2_000_000_012_u32, 1));

        assert!(!key_file.exists(), "the key of the run stays");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A daemon killed with `SIGKILL` leaves its task list beside its state
    /// file; the sweep that removes the state file removes the list too.
    #[test]
    fn a_sweep_removes_the_task_list_of_a_dead_member() {
        let base = scratch("task-list");
        let mesh = MeshId::from("AbCdEf1234");
        std::fs::create_dir_all(mesh_runtime_dir(&base, mesh.as_str())).expect("writable");
        let state_file = base.join("session.json");
        let dead_pid = 2_000_000_000_u32;
        std::fs::write(&state_file, dead_snapshot(dead_pid)).expect("writable");
        let tasks_file = base.join("session.json.tasks");
        std::fs::write(&tasks_file, r#"{"tasks":[],"writer":"agent-gossip"}"#).expect("writable");
        let locks = base.join("locks");
        std::fs::create_dir_all(&locks).expect("writable");
        let record = serde_json::json!({
            "pid": dead_pid,
            "start": 1,
            "mesh": mesh.as_str(),
            "nickname": "swift-cedar",
            "state_file": state_file,
        });
        std::fs::write(locks.join("dead.lock"), format!("{record}\n")).expect("writable");

        sweep_dead_members(&base);

        assert!(
            !state_file.exists(),
            "the state file of the dead member goes"
        );
        assert!(!tasks_file.exists(), "its task list goes with it");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_sweep_keeps_a_file_at_the_list_path_that_no_run_wrote() {
        let unmarked = r#"{"tasks":[]}"#;
        for (name, words) in [("foreign-list", "keep me\n"), ("unmarked-list", unmarked)] {
            let base = scratch(name);
            let mesh = MeshId::from("AbCdEf1234");
            std::fs::create_dir_all(mesh_runtime_dir(&base, mesh.as_str())).expect("writable");
            let state_file = base.join("session.json");
            let dead_pid = 2_000_000_000_u32;
            std::fs::write(&state_file, dead_snapshot(dead_pid)).expect("writable");
            let notes = base.join("session.json.tasks");
            std::fs::write(&notes, words).expect("writable");
            let locks = base.join("locks");
            std::fs::create_dir_all(&locks).expect("writable");
            let record = serde_json::json!({
                "pid": dead_pid,
                "start": 1,
                "mesh": mesh.as_str(),
                "nickname": "swift-cedar",
                "state_file": state_file,
            });
            std::fs::write(locks.join("dead.lock"), format!("{record}\n")).expect("writable");

            sweep_dead_members(&base);

            assert!(
                !state_file.exists(),
                "the state file of the dead member goes"
            );
            let kept = std::fs::read_to_string(&notes).expect("the file stays");
            assert_eq!(kept, words, "the words of the user are not lost");
            let _ = std::fs::remove_dir_all(&base);
        }
    }

    #[test]
    fn a_lock_file_that_is_a_link_is_not_swept_through() {
        let base = scratch("linked-lock");
        let mesh = MeshId::from("AbCdEf1234");
        let dir = mesh_runtime_dir(&base, mesh.as_str());
        std::fs::create_dir_all(&dir).expect("writable");
        let chunks = dir.join("swift-cedar.chunks");
        std::fs::create_dir_all(&chunks).expect("writable");
        let behind = base.join("behind");
        std::fs::create_dir_all(&behind).expect("writable");
        let record = serde_json::json!({
            "pid": 2_000_000_000_u32,
            "start": 1,
            "mesh": mesh.as_str(),
            "nickname": "swift-cedar",
            "state_file": base.join("session.json"),
        });
        std::fs::write(behind.join("real.lock"), format!("{record}\n")).expect("writable");
        let locks = base.join("locks");
        std::fs::create_dir_all(&locks).expect("writable");
        symlink(behind.join("real.lock"), locks.join("linked.lock"))
            .expect("the test makes the link");

        sweep_dead_members(&base);

        assert!(
            chunks.exists(),
            "a link in the locks folder is no lock file, so the member behind it is not swept"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_daemon_locks_folder_of_the_base_is_never_swept() {
        let base = scratch("locks");
        let dir = base.join("meshfolder");
        let locks = base.join("locks");
        std::fs::create_dir_all(&dir).expect("writable");
        std::fs::create_dir_all(&locks).expect("writable");
        let lock = locks.join("meshfolder-one-two.lock");
        std::fs::write(&lock, "4242").expect("writable");
        std::fs::write(dir.join("one-two.tracing.log"), "log").expect("writable");

        sweep_orphan_logs(&base, SystemTime::now() + DEAD_LOG_KEEP * 10);

        assert!(!dir.exists(), "the folder that the scan emptied goes");
        assert!(
            lock.exists(),
            "a lock file is never removed, so that two starts keep one lock"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_sweep_keeps_the_state_file_of_a_replaced_run() {
        let base = scratch("replaced-state-file");
        let state_file = base.join("replaced.json");
        std::fs::write(
            &state_file,
            r#"{"ready":false,"last_updated":1,"pid":2000000000,"superseded_by":5}"#,
        )
        .expect("writable");

        super::remove_stale_state_file(&state_file, 2_000_000_000);

        assert!(
            state_file.exists(),
            "a leave of the replaced run keeps the keys of the member only while this file is there"
        );
    }

    #[test]
    fn a_sweep_of_a_dead_run_keeps_the_task_list_of_a_run_with_a_near_state_file_name() {
        let base = scratch("near-name-task-list");
        let dead = base.join("alice.json");
        std::fs::write(&dead, dead_snapshot(2_000_000_000)).expect("writable");
        // The list of a run with `--state-file alice.state.json`, which lives.
        let live_list = super::TaskListFile::beside(&base.join("alice.state.json"));
        std::fs::write(&live_list, br#"{"tasks":[]}"#).expect("writable");

        super::remove_stale_state_file(&dead, 2_000_000_000);

        assert!(
            !dead.exists(),
            "the sweep left the state file of the dead run"
        );
        assert!(
            live_list.exists(),
            "the sweep removed the list of the live run"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_sweep_removes_the_task_list_of_a_replaced_run() {
        let base = scratch("replaced-task-list");
        let state_file = base.join("replaced.json");
        std::fs::write(
            &state_file,
            r#"{"ready":false,"last_updated":1,"pid":2000000000,"superseded_by":5}"#,
        )
        .expect("writable");
        let task_list = super::TaskListFile::beside(&state_file);
        std::fs::write(&task_list, br#"{"tasks":[],"writer":"agent-gossip"}"#).expect("writable");

        super::remove_stale_state_file(&state_file, 2_000_000_000);

        assert!(
            !task_list.exists(),
            "the task list of a run that ended stays, with the words of the user"
        );
        assert!(state_file.exists(), "the state file of a replaced run went");
    }

    #[test]
    fn a_sweep_removes_the_state_file_of_a_dead_member_while_keeping_its_key_and_respecting_locks()
    {
        use std::os::unix::fs::PermissionsExt as _;

        let base = scratch("dead-state-file");
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700))
            .expect("the temp base is owned by this user");
        let mesh = MeshId::from("AbCdEf1234");
        let locks = base.join("locks");
        std::fs::create_dir_all(&locks).expect("writable");

        // 1. Dead member with a regular state file whose pid matches the dead record.
        let sessions = base.join("sessions");
        std::fs::create_dir_all(&sessions).expect("writable");
        std::fs::set_permissions(&sessions, std::fs::Permissions::from_mode(0o700))
            .expect("the sessions folder is owned by this user");
        let state_file = sessions.join("dead-session.json");
        std::fs::write(&state_file, dead_snapshot(2_000_000_000)).expect("writable");
        let key_file = state_file.with_extension("key");
        let run_file = state_file.with_extension("run");
        std::fs::write(&key_file, key_of_a_run()).expect("writable");
        std::fs::write(&run_file, 1_u64.to_le_bytes()).expect("writable");
        let dead_record = serde_json::json!({
            "pid": 2_000_000_000_u32,
            "start": 1,
            "mesh": mesh.as_str(),
            "nickname": "swift-cedar",
            "state_file": state_file,
        });
        std::fs::write(locks.join("dead-regular.lock"), format!("{dead_record}\n"))
            .expect("writable");

        // 2. Dead member whose state_file holds a start_failure snapshot (no pid) — must stay.
        let failure_state = sessions.join("start-failure.json");
        std::fs::write(
            &failure_state,
            r#"{"ready":false,"last_updated":1,"error":"failed"}"#,
        )
        .expect("writable");
        let failure_record = serde_json::json!({
            "pid": 2_000_000_003_u32,
            "start": 1,
            "mesh": mesh.as_str(),
            "nickname": "amber-brook",
            "state_file": failure_state,
        });
        std::fs::write(
            locks.join("dead-failure.lock"),
            format!("{failure_record}\n"),
        )
        .expect("writable");

        // 3. Dead member whose state_file path is a symlink — must never be removed.
        let real_target = base.join("target.json");
        std::fs::write(&real_target, dead_snapshot(2_000_000_001)).expect("writable");
        let linked_state = base.join("linked-state.json");
        symlink(&real_target, &linked_state).expect("the test creates the link");
        let linked_record = serde_json::json!({
            "pid": 2_000_000_001_u32,
            "start": 1,
            "mesh": mesh.as_str(),
            "nickname": "calm-reef",
            "state_file": linked_state,
        });
        std::fs::write(locks.join("dead-link.lock"), format!("{linked_record}\n"))
            .expect("writable");

        // 4. Dead member whose state_file is now held by another live daemon via key.lock.
        let reused_state = base.join("reused.json");
        std::fs::write(&reused_state, dead_snapshot(2_000_000_002)).expect("writable");
        let mut lock_opts = std::fs::OpenOptions::new();
        lock_opts
            .read(true)
            .write(true)
            .create(true)
            .truncate(false);
        let key_lock: std::fs::File = lock_opts
            .open(reused_state.with_extension("key.lock"))
            .expect("the temp dir accepts a lock file");
        key_lock
            .lock()
            .expect("no other process holds this test lock");
        let reused_record = serde_json::json!({
            "pid": 2_000_000_002_u32,
            "start": 1,
            "mesh": mesh.as_str(),
            "nickname": "bold-pine",
            "state_file": reused_state,
        });
        std::fs::write(locks.join("dead-reused.lock"), format!("{reused_record}\n"))
            .expect("writable");

        sweep_dead_members(&base);

        assert!(
            !state_file.exists(),
            "a dead member's regular state file with matching pid is removed by the sweep"
        );
        assert!(
            failure_state.exists(),
            "a start_failure snapshot with no pid must not be deleted by a dead-member sweep"
        );
        assert!(
            key_file.exists() && run_file.exists(),
            "a crashed member's key and run counter stay for restart"
        );
        assert!(
            linked_state.symlink_metadata().is_ok() && real_target.exists(),
            "a symlink in the state_file slot is never removed or followed"
        );
        assert!(
            reused_state.exists(),
            "a state file whose key.lock is held by a live starter/daemon is not removed"
        );
        drop(key_lock);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn remove_clean_leave_keys_waits_for_exiting_daemon_to_close_key_lock() {
        use std::os::unix::fs::PermissionsExt as _;

        let base = scratch("clean-leave-lock-race");
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700))
            .expect("the temp base is owned by this user");
        let state_file = base.join("member.json");
        let key_file = state_file.with_extension("key");
        let run_file = state_file.with_extension("run");
        let run_tmp = state_file.with_extension("run.tmp");
        place_private(&key_file, &key_of_a_run());
        std::fs::write(&run_file, 1_u64.to_le_bytes()).expect("writable");
        std::fs::write(&run_tmp, "1").expect("writable");
        let daemon_lock = base.join("daemon.lock");
        let mesh = MeshId::from("AbCdEf1234");
        let record = serde_json::json!({
            "pid": 2_000_000_010_u32,
            "start": 1,
            "mesh": mesh.as_str(),
            "nickname": "warm-larch",
            "state_file": state_file,
        });
        std::fs::write(&daemon_lock, format!("{record}\n")).expect("writable");

        // Hold `key.lock` briefly on another thread to simulate `process::exit(0)` closing
        // `daemon_lock` a few milliseconds before `key.lock`.
        let mut lock_opts = std::fs::OpenOptions::new();
        lock_opts
            .read(true)
            .write(true)
            .create(true)
            .truncate(false);
        let held_lock: std::fs::File = lock_opts
            .open(state_file.with_extension("key.lock"))
            .expect("the temp dir accepts a lock file");
        held_lock
            .lock()
            .expect("no other process holds this test lock");
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            drop(held_lock);
        });

        super::remove_clean_leave_keys(&state_file, &daemon_lock, (2_000_000_010_u32, 1));
        releaser.join().expect("lock releaser thread completed");

        assert!(
            !key_file.exists(),
            "clean leave removes .key once the exiting daemon finishes closing key.lock"
        );
        assert!(
            !run_file.exists() && !run_tmp.exists(),
            "clean leave removes .run and .run.tmp beside the removed key"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn remove_clean_leave_keys_skips_when_state_file_was_recreated() {
        let base = scratch("clean-leave-restarted");
        let state_file = base.join("member.json");
        let key_file = state_file.with_extension("key");
        std::fs::write(&state_file, dead_snapshot(42)).expect("writable");
        place_private(&key_file, &key_of_a_run());
        let daemon_lock = base.join("daemon.lock");

        super::remove_clean_leave_keys(&state_file, &daemon_lock, (2_000_000_011_u32, 1));

        assert!(
            key_file.exists(),
            "a racing restart that already recreated the state file must keep its .key file"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
