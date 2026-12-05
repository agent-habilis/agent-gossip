use std::path::Path;

use habilis_network::util::process;
use habilis_network::util::process_start::ProcessStart;

/// The directory under the runtime base that holds the state files of the daemons an MCP server spawns.
pub(crate) const MCP_SESSIONS_DIR: &str = "mcp-sessions";

/// The name of the state file of a daemon that an MCP server spawned:
/// `p<anchor>_<start>-m<server>_<start>-<uuid>.json`. The anchor is the harness that runs the server,
/// and it owns the daemon, so the room outlives a server restart. The server is recorded too, so 2 live
/// servers under 1 harness keep their rooms apart. Each process is a pid with its kernel start time,
/// so a reused pid never names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct McpSessionFile {
    pub(crate) anchor: (u32, u64),
    pub(crate) server: (u32, u64),
}

impl McpSessionFile {
    /// The file for a daemon that the server `server_pid` spawns now. The anchor is the parent of the
    /// server. A parent that is init, or unknown, names no harness, so the server is its own anchor and
    /// the room ends with it. `None` if the start time of the server cannot be read.
    pub(crate) fn for_server(server_pid: u32) -> Option<Self> {
        let server = live(server_pid)?;
        let parent = process::parent_of(server_pid).filter(|pid| *pid > 1);
        let anchor = parent.and_then(live).unwrap_or(server);
        Some(Self { anchor, server })
    }

    pub(crate) fn file_name(self, unique: &str) -> String {
        let (anchor_pid, anchor_start) = self.anchor;
        let (server_pid, server_start) = self.server;
        format!("p{anchor_pid}_{anchor_start}-m{server_pid}_{server_start}-{unique}.json")
    }

    /// The file that `path` names, if it is an MCP state file in this format.
    pub(crate) fn parse(path: &Path) -> Option<Self> {
        if path.parent()?.file_name()?.to_str()? != MCP_SESSIONS_DIR {
            return None;
        }
        let stem = path.file_stem()?.to_str()?;
        let mut fields = stem.splitn(3, '-');
        let anchor = pid_and_start(fields.next()?.strip_prefix('p')?)?;
        let server = pid_and_start(fields.next()?.strip_prefix('m')?)?;
        fields.next()?;
        Some(Self { anchor, server })
    }

    /// The pid of the anchor, if that process still runs: not init, and with the recorded start time.
    pub(crate) fn live_anchor(self) -> Option<u32> {
        let (pid, _) = self.anchor;
        (pid > 1 && live(pid) == Some(self.anchor)).then_some(pid)
    }

    pub(crate) fn server_runs(self) -> bool {
        let (pid, _) = self.server;
        live(pid) == Some(self.server)
    }
}

/// `pid` with its kernel start time, if the process runs.
pub(crate) fn live(pid: u32) -> Option<(u32, u64)> {
    match process::start_of(pid) {
        ProcessStart::Live(start) => Some((pid, start)),
        ProcessStart::Gone | ProcessStart::Unknown(_) => None,
    }
}

fn pid_and_start(field: &str) -> Option<(u32, u64)> {
    let (pid, start) = field.split_once('_')?;
    Some((pid.parse().ok()?, start.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use habilis_network::util::process;

    use super::{McpSessionFile, live};

    fn in_sessions_dir(name: &str) -> PathBuf {
        PathBuf::from("/tmp/base/mcp-sessions").join(name)
    }

    #[test]
    fn the_file_name_parses_back() {
        let file = McpSessionFile {
            anchor: (10, 20),
            server: (30, 40),
        };
        let path = in_sessions_dir(&file.file_name("0f-1a"));
        assert_eq!(
            McpSessionFile::parse(&path),
            Some(file),
            "the name carries both processes, and a uuid with dashes stays out of the fields"
        );
    }

    #[test]
    fn a_file_outside_the_sessions_dir_or_in_the_old_format_is_not_parsed() {
        let outside = PathBuf::from("/tmp/base/sessions/p10_20-m30_40-u.json");
        assert_eq!(
            McpSessionFile::parse(&outside),
            None,
            "only `mcp-sessions/` holds MCP files"
        );
        let old = in_sessions_dir("p10-0f2a.json");
        assert_eq!(
            McpSessionFile::parse(&old),
            None,
            "the old name has no start time, so a reused pid could alias its anchor"
        );
    }

    #[test]
    fn init_names_no_anchor() {
        for pid in [0, 1] {
            let file = McpSessionFile {
                anchor: (pid, 0),
                server: (30, 40),
            };
            assert_eq!(
                file.live_anchor(),
                None,
                "pid {pid} is an ancestor of every process, so it would claim the rooms of every session"
            );
        }
    }

    #[test]
    fn a_reused_pid_is_not_the_anchor() {
        let (pid, start) = live(std::process::id()).expect("the test process runs");
        let same = McpSessionFile {
            anchor: (pid, start),
            server: (pid, start),
        };
        assert_eq!(same.live_anchor(), Some(pid), "the recorded process runs");
        let reused = McpSessionFile {
            anchor: (pid, start + 1),
            server: (pid, start + 1),
        };
        assert_eq!(
            reused.live_anchor(),
            None,
            "the same pid with another start time is another process"
        );
        assert!(!reused.server_runs(), "the same rule holds for the server");
    }

    #[test]
    fn a_server_is_anchored_to_its_parent() {
        let file = McpSessionFile::for_server(std::process::id()).expect("the test process runs");
        let parent = process::parent_of(std::process::id());
        assert_eq!(
            Some(file.anchor.0),
            parent,
            "the harness that runs the server owns its rooms"
        );
    }
}
