use std::path::{Path, PathBuf};

use super::mcp_session_file::{self, MCP_SESSIONS_DIR};

const CURSORS_DIR: &str = "cursors";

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
        let (_, start) = mcp_session_file::live(pid)?;
        Some(Self {
            path: cursors_dir(&crate::runtime_base()).join(file_name(pid, start)),
        })
    }

    /// The last seq read, or 0 before the first read.
    pub(crate) fn read(&self) -> u64 {
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return 0;
        };
        text.trim().parse().unwrap_or(0)
    }

    /// Move the cursor to `seq`. It never moves back, so 2 fetches at once cannot replay events.
    pub(crate) fn advance(&self, seq: u64) -> std::io::Result<()> {
        if seq <= self.read() {
            return Ok(());
        }
        let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;
        // A rename is atomic, so a reader never sees a half-written number.
        let staged = self
            .path
            .with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&staged, seq.to_string())?;
        std::fs::rename(&staged, &self.path)
    }

    pub(crate) fn remove(&self) {
        let _ = std::fs::remove_file(&self.path);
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
        let daemon: Option<(u32, u64)> = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(parse_file_stem);
        let live =
            daemon.is_some_and(|(pid, start)| mcp_session_file::live(pid) == Some((pid, start)));
        if !live {
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn cursors_dir(runtime_base: &Path) -> PathBuf {
    runtime_base.join(MCP_SESSIONS_DIR).join(CURSORS_DIR)
}

fn file_name(pid: u32, start: u64) -> String {
    format!("{pid}_{start}.seq")
}

fn parse_file_stem(stem: &str) -> Option<(u32, u64)> {
    let (pid, start) = stem.split_once('_')?;
    Some((pid.parse().ok()?, start.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::{DaemonCursor, cursors_dir, file_name, prune_stale};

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
        cursor.advance(40).expect("the temp dir is writable");
        cursor.advance(12).expect("the temp dir is writable");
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
        cursor_in(&dir, &name)
            .advance(150)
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
        let (_, own_start) = super::mcp_session_file::live(own_pid)
            .expect("the test process runs, so its start time is readable");
        let live = cursor_in(&dir, &file_name(own_pid, own_start));
        let ended = cursor_in(&dir, &file_name(own_pid, own_start + 1));
        live.advance(3).expect("the temp dir is writable");
        ended.advance(3).expect("the temp dir is writable");
        prune_stale(&dir);
        assert_eq!(live.read(), 3, "a running daemon keeps its cursor");
        assert_eq!(
            ended.read(),
            0,
            "a reused pid with another start time is a dead daemon"
        );
    }
}
