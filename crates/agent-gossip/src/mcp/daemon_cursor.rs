use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use crate::process_ref::ProcessRef;

/// The folder under the runtime base that holds the cursor of each daemon an MCP server reads.
const CURSORS_DIR: &str = "mcp-cursors";
const CURSOR_EXTENSION: &str = "seq";
const STAGED_EXTENSION: &str = "tmp";
const WRITES_LOCK: &str = "writes.lock";
/// A staged write is renamed in microseconds. One older than this was left by a server that died
/// between the write and the rename, and no live write still needs it.
const STAGED_ORPHAN_AGE: Duration = Duration::from_secs(60);

/// The `fetch_messages` cursor of 1 daemon, kept on disk. A daemon outlives a restart of the MCP
/// server, so a cursor kept in the memory of the server would start the next server at seq 0 and
/// replay the whole history. The file is named by the pid and the start time of the daemon: a new
/// daemon of the same gossip numbers its events from 1 again, and gets a new cursor that starts at 0.
pub(crate) struct DaemonCursor {
    path: PathBuf,
}

impl DaemonCursor {
    /// The cursor of the daemon `pid`, or `None` if it does not run.
    pub(crate) fn of(pid: u32) -> Option<Self> {
        ProcessRef::live(pid).map(Self::of_process)
    }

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
        // A rename is atomic, so a reader never sees a half-written number. Each write stages under
        // its own name, so 2 writes never share a staged file.
        let staged = self.path.with_extension(format!(
            "{}.{STAGED_EXTENSION}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::write(&staged, seq.to_string())?;
        std::fs::rename(&staged, &self.path).inspect_err(|_| {
            let _ = std::fs::remove_file(&staged);
        })
    }

    pub(crate) fn remove(&self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The cursor writes of every MCP server, 1 at a time. 2 `fetch_messages` calls at once would otherwise
/// both pass the compare and the older seq could land last, moving the cursor back. A daemon that the CLI
/// started serves every server of its session, so 2 server processes can write 1 cursor, and a file lock
/// keeps them apart. The mutex keeps apart the threads of 1 server: `File::lock` promises nothing about 2
/// handles of 1 process.
pub(crate) struct CursorWrites {
    lock: Mutex<()>,
}

impl CursorWrites {
    pub(crate) fn new() -> Self {
        Self {
            lock: Mutex::new(()),
        }
    }

    /// Move `cursor` to `seq`. It never moves back, so a late fetch cannot replay events.
    pub(crate) fn advance(&self, cursor: &DaemonCursor, seq: u64) -> std::io::Result<()> {
        let _held = self
            .lock
            .lock()
            .map_err(|_| std::io::Error::other("a cursor write panicked while it held the lock"))?;
        let folder = cursor.path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(folder)?;
        // 1 lock file for the folder, not 1 per cursor: a lock file of a cursor could not be removed
        // while another server can still open it, and a write holds the lock for microseconds.
        let mut options = std::fs::OpenOptions::new();
        options.create(true).truncate(false).write(true);
        let lock: std::fs::File = options.open(folder.join(WRITES_LOCK))?;
        lock.lock()?;
        cursor.advance_unlocked(seq)
    }
}

/// Remove the cursors of daemons that no longer run. A daemon that dies or that the CLI stops leaves
/// its file behind, and nothing else would remove it.
pub(crate) fn prune_stale(runtime_base: &Path) {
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
        let live = daemon.is_some_and(|(pid, start)| ProcessRef { pid, start }.runs());
        if !live {
            let _ = std::fs::remove_file(&path);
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
    use super::{CursorWrites, DaemonCursor, cursors_dir, file_name, prune_stale};

    /// A fresh runtime base per test, so tests that run at once do not share cursors.
    fn scratch(test: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("daemon-cursor-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn cursor_in(dir: &std::path::Path, name: &str) -> DaemonCursor {
        DaemonCursor {
            path: cursors_dir(dir).join(name),
        }
    }

    #[test]
    fn a_cursor_starts_at_zero_and_never_moves_back() {
        let dir = scratch("moves_back");
        let cursor = cursor_in(&dir, &file_name(1, 1));
        assert_eq!(cursor.read(), 0, "a new daemon has read nothing yet");
        let writes = CursorWrites::new();
        writes
            .advance(&cursor, 40)
            .expect("the temp dir is writable");
        writes
            .advance(&cursor, 12)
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
            .advance(&cursor_in(&dir, &name), 150)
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
        writes.advance(&live, 3).expect("the temp dir is writable");
        writes.advance(&ended, 3).expect("the temp dir is writable");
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
            .advance(cursor, seq)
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
