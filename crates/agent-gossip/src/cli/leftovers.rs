use std::fs::File;
use std::os::unix::fs::FileTypeExt;
use std::path::Path;
use std::time::{Duration, SystemTime};

use habilis_network::runtime::{DaemonState, read_record, registry};
use habilis_network::util::mesh_runtime_dir;

/// The name that a sweep adds to a chunk folder that it sets aside, then the pid of the sweep.
const ASIDE_MARK: &str = ".removing-";

/// The tracing log of a member that does not run is the record of why its run ended. It stays this long
/// before the scan removes it.
const DEAD_LOG_KEEP: Duration = Duration::from_hours(7 * 24);

/// Remove the tracing logs in the runtime base that are old and have no member behind them, and the mesh
/// folder that this removal emptied. It takes no lock and asks no daemon: it reads only the age of a file
/// and whether a socket sits beside it.
///
/// A daemon removes its own socket and chunk folder at a clean stop. What a killed daemon leaves is
/// removed by [`sweep_dead_members`].
pub(super) fn sweep_logs(base: &Path) {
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
    remove_stale_state_file(&record.state_file);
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

/// Remove a crashed daemon's stale state file (regular file only, never a symlink) without
/// touching its `.key` or `.run` files, and only when no live starter/daemon holds the beside
/// `.key.lock`.
fn remove_stale_state_file(path: &Path) {
    let is_regular_file =
        std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file());
    if !is_regular_file {
        return;
    }
    let key_lock_path = path.with_extension("key.lock");
    let key_lock = match std::fs::symlink_metadata(&key_lock_path) {
        Ok(meta) if meta.file_type().is_file() => {
            let Ok(lock_file) = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&key_lock_path)
            else {
                return;
            };
            if lock_file.try_lock().is_err() {
                return;
            }
            Some(lock_file)
        }
        Ok(_) => return,
        Err(_) => None,
    };
    let _ = std::fs::remove_file(path);
    drop(key_lock);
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
    use std::os::unix::fs::symlink;
    use std::os::unix::net::UnixListener;
    use std::path::{Path, PathBuf};
    use std::time::SystemTime;

    use habilis_network::protocol::MeshId;
    use habilis_network::util::mesh_runtime_dir;

    use super::{DEAD_LOG_KEEP, sweep_orphan_logs};

    fn scratch(name: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("leftovers-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("the temp dir is writable");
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

        super::sweep_dead_members(&base);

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

        super::sweep_dead_members(&base);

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
    fn a_sweep_removes_the_state_file_of_a_dead_member_while_keeping_its_key_and_respecting_locks()
    {
        let base = scratch("dead-state-file");
        let mesh = MeshId::from("AbCdEf1234");
        let locks = base.join("locks");
        std::fs::create_dir_all(&locks).expect("writable");

        // 1. Dead member with a regular state file (outside mesh dir, like sessions/ or --state-file).
        let state_file = base.join("sessions").join("dead-session.json");
        std::fs::create_dir_all(state_file.parent().expect("parent")).expect("writable");
        std::fs::write(&state_file, r#"{"ready":true}"#).expect("writable");
        let key_file = state_file.with_extension("key");
        let run_file = state_file.with_extension("run");
        std::fs::write(&key_file, b"key-bytes").expect("writable");
        std::fs::write(&run_file, b"1").expect("writable");
        let dead_record = serde_json::json!({
            "pid": 2_000_000_000_u32,
            "start": 1,
            "mesh": mesh.as_str(),
            "nickname": "swift-cedar",
            "state_file": state_file,
        });
        std::fs::write(locks.join("dead-regular.lock"), format!("{dead_record}\n"))
            .expect("writable");

        // 2. Dead member whose state_file path is a symlink — must never be removed.
        let real_target = base.join("target.json");
        std::fs::write(&real_target, "keep").expect("writable");
        let linked_state = base.join("linked-state.json");
        symlink(&real_target, &linked_state).expect("symlink");
        let linked_record = serde_json::json!({
            "pid": 2_000_000_001_u32,
            "start": 1,
            "mesh": mesh.as_str(),
            "nickname": "calm-reef",
            "state_file": linked_state,
        });
        std::fs::write(locks.join("dead-link.lock"), format!("{linked_record}\n"))
            .expect("writable");

        // 3. Dead member whose state_file is now held by another live daemon via key.lock.
        let reused_state = base.join("reused.json");
        std::fs::write(&reused_state, r#"{"ready":true}"#).expect("writable");
        let key_lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(reused_state.with_extension("key.lock"))
            .expect("lock file");
        key_lock.lock().expect("hold key lock");
        let reused_record = serde_json::json!({
            "pid": 2_000_000_002_u32,
            "start": 1,
            "mesh": mesh.as_str(),
            "nickname": "bold-pine",
            "state_file": reused_state,
        });
        std::fs::write(locks.join("dead-reused.lock"), format!("{reused_record}\n"))
            .expect("writable");

        super::sweep_dead_members(&base);

        assert!(
            !state_file.exists(),
            "a dead member's regular state file is removed by the sweep"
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
}
