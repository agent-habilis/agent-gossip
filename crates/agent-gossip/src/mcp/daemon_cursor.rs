use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::time::Duration;

use habilis_network::util::{RuntimeBaseCheck, check_runtime_base};

use crate::process_ref::{ProcessLife, ProcessRef};

/// The folder under the runtime base that holds the cursor of each daemon an MCP server reads.
const CURSORS_DIR: &str = "mcp-cursors";
const CURSOR_EXTENSION: &str = "seq";
const STAGED_EXTENSION: &str = "tmp";
const WRITES_LOCK: &str = "writes.lock";
/// A staged write is renamed in microseconds. One older than this was left by a server that died
/// between the write and the rename, and no live write still needs it.
const STAGED_ORPHAN_AGE: Duration = Duration::from_secs(60);
/// How long a write waits for the lock of another server between tries. A write holds it for
/// microseconds, so the wait is short and the runtime keeps serving other calls meanwhile.
const LOCK_RETRY: Duration = Duration::from_millis(2);
/// A lock held this long belongs to a server that hangs: the write gives up rather than wait for
/// ever.
const LOCK_GIVE_UP: Duration = Duration::from_secs(5);

/// The `fetch_messages` cursor of 1 daemon, kept on disk. A daemon outlives a restart of the MCP
/// server, so a cursor kept in the memory of the server would start the next server at seq 0 and
/// replay the whole history. The file is named by the pid and the start time of the daemon: a new
/// daemon of the same gossip numbers its events from 1 again, and gets a new cursor that starts at 0.
///
/// Every MCP server of the session shares it. The servers serve one agent, so a message read through
/// either has reached it; a cursor per server would replay the whole history to each new server,
/// whether a second one or the next after a restart.
pub(crate) struct DaemonCursor {
    path: PathBuf,
}

impl DaemonCursor {
    /// The cursor of the daemon process `daemon`, whether or not it still runs.
    pub(crate) fn of_process(daemon: ProcessRef) -> Self {
        Self {
            path: cursors_dir(&crate::runtime_base()).join(file_name(daemon.pid, daemon.start)),
        }
    }

    /// The last seq read, or 0 before the first read.
    pub(crate) fn read(&self) -> u64 {
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return 0;
        };
        text.trim().parse().unwrap_or(0)
    }

    /// Move the cursor to `seq` unless it is already past it. [`CursorWrites`] holds the lock that
    /// makes the compare and the write 1 step.
    fn advance_unlocked(&self, seq: u64) -> std::io::Result<()> {
        if seq <= self.read() {
            return Ok(());
        }
        // A reader never sees a half-written number; the staged file ends in `STAGED_EXTENSION`.
        crate::private_file::write(&self.path, &seq.to_string())
    }

    fn folder(&self) -> &Path {
        self.path.parent().unwrap_or_else(|| Path::new("."))
    }
}

/// The cursor writes of every MCP server, 1 at a time. 2 `fetch_messages` calls at once would otherwise
/// both pass the compare and the older seq could land last, moving the cursor back. A daemon serves every
/// server of its session, so 2 server processes can write 1 cursor, and a file lock
/// keeps them apart. The mutex keeps apart the threads of 1 server: `File::lock` promises nothing about 2
/// handles of 1 process. Both locks are taken without blocking the thread: the server runs on 1 thread,
/// and a blocked lock would stall every other tool call.
pub(crate) struct CursorWrites {
    lock: tokio::sync::Mutex<()>,
}

impl CursorWrites {
    pub(crate) fn new() -> Self {
        Self {
            lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Move `cursor` to `seq`. It never moves back, so a late fetch cannot replay events.
    pub(crate) async fn advance(&self, cursor: &DaemonCursor, seq: u64) -> std::io::Result<()> {
        let _held = self.lock.lock().await;
        let _folder = lock_folder(cursor.folder()).await?;
        cursor.advance_unlocked(seq)
    }

    /// Delete `cursor`, under the same locks as a write: a fetch that read the cursor before the
    /// delete would else write it back after it, and the file would outlive its daemon.
    pub(crate) async fn remove(&self, cursor: &DaemonCursor) -> std::io::Result<()> {
        let _held = self.lock.lock().await;
        let _folder = lock_folder(cursor.folder()).await?;
        match std::fs::remove_file(&cursor.path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            Ok(()) | Err(_) => Ok(()),
        }
    }
}

/// The lock of the cursor folder, held until the returned file is dropped. 1 lock file for the folder,
/// not 1 per cursor: a lock file of a cursor could not be removed while another server can still open
/// it, and a write holds the lock for microseconds.
async fn lock_folder(folder: &Path) -> std::io::Result<File> {
    std::fs::create_dir_all(folder)?;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(false).write(true);
    let lock: File = options.open(folder.join(WRITES_LOCK))?;
    let give_up = tokio::time::Instant::now() + LOCK_GIVE_UP;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(TryLockError::WouldBlock) if tokio::time::Instant::now() < give_up => {
                tokio::time::sleep(LOCK_RETRY).await;
            }
            Err(TryLockError::WouldBlock) => {
                return Err(std::io::Error::other(format!(
                    "another MCP server held the cursor lock for {} s",
                    LOCK_GIVE_UP.as_secs()
                )));
            }
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
}

/// Remove the cursors of daemons that ended. A daemon that dies or that the CLI stops leaves its file
/// behind, and nothing else would remove it. A daemon whose start cannot be read may still run, so its
/// cursor stays: removing it would replay the whole history to the next fetch.
pub(crate) fn prune_stale(runtime_base: &Path) {
    // Removes nothing from a base that another user can change: the files behind a link are not ours.
    if !matches!(
        check_runtime_base(runtime_base),
        Ok(RuntimeBaseCheck::Private)
    ) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(cursors_dir(runtime_base)) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let extension = path.extension().and_then(|ext| ext.to_str());
        if extension == Some(STAGED_EXTENSION) {
            // A staged write of a live server is renamed at once, so only an old one is removed.
            let modified = entry.metadata().and_then(|meta| meta.modified());
            let age: Option<Duration> = modified.ok().and_then(|time| time.elapsed().ok());
            let orphaned = age.is_some_and(|age| age > STAGED_ORPHAN_AGE);
            if orphaned {
                let _ = std::fs::remove_file(&path);
            }
            continue;
        }
        if extension != Some(CURSOR_EXTENSION) {
            continue;
        }
        let daemon: Option<(u32, u64)> = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(parse_file_stem);
        let life = daemon.map(|(pid, start)| ProcessRef { pid, start }.life());
        match life {
            Some(ProcessLife::Runs | ProcessLife::Unknown) => {}
            Some(ProcessLife::Ended) | None => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

fn cursors_dir(runtime_base: &Path) -> PathBuf {
    runtime_base.join(CURSORS_DIR)
}

fn file_name(pid: u32, start: u64) -> String {
    format!("{pid}_{start}.{CURSOR_EXTENSION}")
}

fn parse_file_stem(stem: &str) -> Option<(u32, u64)> {
    let (pid, start) = stem.split_once('_')?;
    Some((pid.parse().ok()?, start.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use std::fs::{DirBuilder, File};
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use super::{CursorWrites, DaemonCursor, cursors_dir, file_name, prune_stale};

    trait AdvanceNow {
        fn advance_now(&self, cursor: &DaemonCursor, seq: u64) -> std::io::Result<()>;
    }

    /// The tests write from plain threads, as 2 servers would, each with a runtime of its own.
    impl AdvanceNow for CursorWrites {
        fn advance_now(&self, cursor: &DaemonCursor, seq: u64) -> std::io::Result<()> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("a test thread can build a runtime");
            runtime.block_on(self.advance(cursor, seq))
        }
    }

    /// A fresh runtime base per test, so tests that run at once do not share cursors.
    /// A private runtime base, mode 0700 at any umask: a prune leaves a base others can write alone.
    fn scratch(test: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("daemon-cursor-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .expect("the temp dir is writable");
        dir
    }

    #[test]
    fn pruning_leaves_a_base_that_others_can_write_alone() {
        let dir = scratch("prune-open");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777))
            .expect("the test owns the folder");
        std::fs::create_dir(cursors_dir(&dir)).expect("the folder is writable");
        let stranger = cursors_dir(&dir).join("not-a-daemon.seq");
        std::fs::write(&stranger, "3").expect("the folder is writable");

        prune_stale(&dir);

        assert!(
            stranger.exists(),
            "a prune removes nothing from a base that another user can change"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn cursor_in(dir: &std::path::Path, name: &str) -> DaemonCursor {
        DaemonCursor {
            path: cursors_dir(dir).join(name),
        }
    }

    /// Hold `lock` as another server would, and let go of it after a while.
    fn release_later(lock: File, released: Arc<AtomicBool>) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            released.store(true, Ordering::SeqCst);
            drop(lock);
        })
    }

    /// The server runs every tool call on 1 thread. A write that waits for another server's lock
    /// must leave that thread free, so other calls go on meanwhile.
    #[tokio::test(flavor = "current_thread")]
    async fn a_write_waits_for_another_servers_lock_without_blocking_the_thread() {
        let dir = scratch("waits");
        let cursor = cursor_in(&dir, &file_name(3, 3));
        let other_server = super::lock_folder(cursor.folder())
            .await
            .expect("the temp dir is writable");
        let released = Arc::new(AtomicBool::new(false));
        let release = release_later(other_server, Arc::clone(&released));
        let writes = CursorWrites::new();
        let write = async {
            let written = writes.advance(&cursor, 9).await;
            (written, released.load(Ordering::SeqCst))
        };
        let other_call = async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            !released.load(Ordering::SeqCst)
        };
        let ((written, after_release), ran_while_held) = tokio::join!(write, other_call);
        release.join().expect("the release thread only sleeps");
        written.expect("the write goes through once the other server lets go");
        assert!(
            after_release,
            "the write waited for the other server's lock"
        );
        assert!(ran_while_held, "another call ran while the lock was held");
        assert_eq!(cursor.read(), 9, "the write landed");
    }

    #[test]
    fn a_cursor_starts_at_zero_and_never_moves_back() {
        let dir = scratch("moves_back");
        let cursor = cursor_in(&dir, &file_name(1, 1));
        assert_eq!(cursor.read(), 0, "a new daemon has read nothing yet");
        let writes = CursorWrites::new();
        writes
            .advance_now(&cursor, 40)
            .expect("the temp dir is writable");
        writes
            .advance_now(&cursor, 12)
            .expect("the temp dir is writable");
        assert_eq!(
            cursor.read(),
            40,
            "a late fetch with an older seq must not replay events"
        );
    }

    #[test]
    fn a_new_reader_of_the_same_daemon_resumes_at_its_cursor() {
        let dir = scratch("resumes");
        let name = file_name(7, 9);
        CursorWrites::new()
            .advance_now(&cursor_in(&dir, &name), 150)
            .expect("the temp dir is writable");
        assert_eq!(
            cursor_in(&dir, &name).read(),
            150,
            "a restarted MCP server must not replay what the old one read"
        );
    }

    #[test]
    fn pruning_removes_the_cursor_of_a_daemon_that_ended() {
        let dir = scratch("prune");
        let own_pid = std::process::id();
        let own_start = crate::process_ref::ProcessRef::live(own_pid)
            .map(|process| process.start)
            .expect("the test process runs, so its start time is readable");
        let live = cursor_in(&dir, &file_name(own_pid, own_start));
        let ended = cursor_in(&dir, &file_name(own_pid, own_start + 1));
        let writes = CursorWrites::new();
        writes
            .advance_now(&live, 3)
            .expect("the temp dir is writable");
        writes
            .advance_now(&ended, 3)
            .expect("the temp dir is writable");
        let staged = cursors_dir(&dir).join("in-flight.tmp");
        std::fs::write(&staged, "4").expect("the temp dir is writable");
        prune_stale(&dir);
        assert!(
            staged.exists(),
            "a fresh staged write belongs to a live server about to rename it"
        );
        assert_eq!(live.read(), 3, "a running daemon keeps its cursor");
        assert_eq!(
            ended.read(),
            0,
            "a reused pid with another start time is a dead daemon"
        );
    }

    fn write_or_panic(writes: &CursorWrites, cursor: &DaemonCursor, seq: u64) {
        writes
            .advance_now(cursor, seq)
            .expect("each write stages under its own name, so none hits another's rename");
    }

    #[test]
    fn concurrent_writes_never_move_the_cursor_back() {
        let dir = scratch("concurrent");
        let cursor = cursor_in(&dir, &file_name(5, 5));
        let writes = CursorWrites::new();
        std::thread::scope(|scope| {
            for seq in 1..=64 {
                let (writes, cursor) = (&writes, &cursor);
                scope.spawn(move || write_or_panic(writes, cursor, seq));
            }
        });
        assert_eq!(
            cursor.read(),
            64,
            "the highest seq wins, whatever order the writes ran in"
        );
    }

    /// Write seqs 1 to `last` at once, the odd ones through 1 server and the even ones through the other.
    fn write_from_2_servers(servers: &[CursorWrites; 2], cursor: &DaemonCursor, last: u64) {
        std::thread::scope(|scope| {
            for seq in 1..=last {
                let server = &servers[usize::from(seq % 2 == 0)];
                scope.spawn(move || write_or_panic(server, cursor, seq));
            }
        });
    }

    /// 2 MCP servers of 1 session both read a daemon that the CLI started, so each has its own
    /// [`CursorWrites`] and both write the same cursor file.
    #[test]
    fn the_writes_of_2_servers_never_move_the_cursor_back() {
        let dir = scratch("two_servers");
        let servers = [CursorWrites::new(), CursorWrites::new()];
        for round in 0..50_u32 {
            let cursor = cursor_in(&dir, &file_name(round, u64::from(round)));
            write_from_2_servers(&servers, &cursor, 32);
            assert_eq!(
                cursor.read(),
                32,
                "an older seq of 1 server must not land after a newer seq of the other"
            );
        }
    }
}
