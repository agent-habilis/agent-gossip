use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex as StdMutex;

use habilis_network::protocol::{MeshId, Nickname};
use habilis_network::runtime::state_file;
use habilis_network::util::process;
use rmcp::model::ErrorData as McpError;
use tokio::process::Command;

use super::daemon_cursor::{self, CursorWrites, DaemonCursor};
use super::mcp_session_file::{self, MCP_SESSIONS_DIR, McpSessionFile};
use super::{GossipSummary, LeaveResult, MeshRef, not_in_mesh_error};
use crate::a2a::ipc_command::IpcCommand;
use crate::cli::info_response::{self, InfoResponse};
use crate::cli::{ready_state_file, send, session};

/// Maximum number of MCP-spawned daemon records tracked for test teardown.
/// When full, the oldest record is evicted.
const MAX_SPAWNED: usize = 64;

const READY_TIMEOUT_SECS: u64 = 30;

#[derive(Debug, Clone)]
pub(crate) struct ResolvedDaemon {
    pub(crate) mesh: MeshId,
    pub(crate) name: String,
    pub(crate) nickname: Nickname,
    pub(crate) pubkey: Option<String>,
    pub(crate) peer_count: usize,
    pub(crate) pid: u32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct DaemonTuning {
    pub(crate) directory_private: bool,
    pub(crate) ping_window_secs: u64,
    pub(crate) longpoll_max_ms: u64,
}

struct SpawnedDaemon {
    pid: u32,
    start_time: Option<u64>,
    state_file: PathBuf,
}

pub(crate) struct DaemonBridge {
    tuning: DaemonTuning,
    cursor_writes: CursorWrites,
    spawned: StdMutex<VecDeque<SpawnedDaemon>>,
    /// Held across the check and the spawn of a create or a join, so 2 calls at once cannot both
    /// start a daemon in 1 gossip.
    membership: tokio::sync::Mutex<()>,
}

impl DaemonBridge {
    pub(crate) fn new(tuning: DaemonTuning) -> Self {
        daemon_cursor::prune_stale(&crate::runtime_base());
        Self {
            tuning,
            cursor_writes: CursorWrites::new(),
            spawned: StdMutex::new(VecDeque::new()),
            membership: tokio::sync::Mutex::new(()),
        }
    }

    pub(crate) async fn lock_membership(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.membership.lock().await
    }

    /// Keep 1 daemon per gossip after a join whose gossip id was not known before it ran (an
    /// invite). If the session was already in that gossip, stop the new daemon, then answer the old
    /// membership, or refuse a different nickname the way a join by id does. Both daemons are found
    /// through their state files, not a live probe: a probe that misses either would leave 2 daemons
    /// in 1 gossip.
    pub(crate) async fn keep_first_membership(
        &self,
        joined: MeshRef,
        new_pid: u32,
        wanted_nickname: Option<&str>,
    ) -> Result<MeshRef, McpError> {
        let gossip = joined.gossip.to_string();
        let mut first: Option<state_file::SessionIdentity> = None;
        for (pid, path) in owned_session_files() {
            if pid == new_pid || live_start(pid).is_none() {
                continue;
            }
            let identity = state_file::read_identity(&path);
            if identity.mesh.as_deref() == Some(gossip.as_str()) {
                first = Some(identity);
                break;
            }
        }
        let Some(first) = first else {
            return Ok(joined);
        };
        let first_nickname = first.nickname.clone().unwrap_or_default();
        if !session::stop_daemon(&gossip, joined.nickname.as_str(), new_pid).await {
            return Err(McpError::internal_error(
                format!(
                    "already in gossip {gossip} as `{first_nickname}`, and the second daemon (pid {new_pid}) did not confirm its stop in {} s",
                    session::LEAVE_CONFIRM_SECS
                ),
                None,
            ));
        }
        if let Ok(mut spawned) = self.spawned.lock() {
            spawned.retain(|entry| entry.pid != new_pid);
        }
        if wanted_nickname.is_some_and(|wanted| wanted != first_nickname) {
            return Err(McpError::invalid_params(
                format!(
                    "already in gossip {gossip} as `{first_nickname}` — leave first to rejoin under a different nickname"
                ),
                None,
            ));
        }
        let nickname = Nickname::try_new(&first_nickname).map_err(|error| {
            McpError::internal_error(format!("invalid daemon nickname: {error}"), None)
        })?;
        Ok(MeshRef {
            gossip: joined.gossip,
            name: first.name.unwrap_or_default(),
            nickname,
            pubkey: first.pubkey.unwrap_or_default(),
        })
    }

    async fn session_daemons(&self) -> Vec<InfoResponse> {
        let owned = owned_session_pids();
        let all = info_response::live_daemons().await;
        all.into_iter()
            .filter(|info| owned.contains(&info.pid))
            .collect()
    }

    pub(crate) async fn list_live(&self) -> Vec<GossipSummary> {
        let live = self.session_daemons().await;
        live.into_iter()
            .map(|info| GossipSummary {
                gossip: info.gossip,
                name: info.name,
                nickname: info.nickname,
                peer_count: info.peer_count,
                pid: info.pid,
            })
            .collect()
    }

    pub(crate) async fn resolve(&self, gossip: Option<&str>) -> Result<ResolvedDaemon, McpError> {
        let daemons = self.session_daemons().await;
        let selected = match gossip {
            Some(wanted) => {
                let mut matches = matching_daemons(daemons, wanted);
                match matches.len() {
                    0 => {
                        return Err(McpError::invalid_params(
                            format!("no active gossip matching `{wanted}`"),
                            None,
                        ));
                    }
                    1 => matches
                        .pop()
                        .expect("matches has length 1 so pop returns Some"),
                    _ => return Err(ambiguous(wanted, &matches)),
                }
            }
            None => match daemons.len() {
                0 => return Err(not_in_mesh_error()),
                1 => daemons
                    .into_iter()
                    .next()
                    .expect("daemons has length 1 so next returns Some"),
                count => {
                    let ids: Vec<String> = daemons
                        .iter()
                        .map(|info| format!("{} ({})", info.gossip, info.name))
                        .collect();
                    return Err(McpError::invalid_params(
                        format!(
                            "{count} active gossips running — pass `gossip` to pick one: {}",
                            ids.join(", ")
                        ),
                        None,
                    ));
                }
            },
        };
        resolved_from_info(selected)
    }

    pub(crate) async fn spawn_daemon(
        &self,
        subcommand: &str,
        extra_args: &[String],
        stdin_secret: Option<&str>,
    ) -> Result<(MeshRef, u32), McpError> {
        let exe = std::env::current_exe().map_err(|error| {
            McpError::internal_error(format!("locate agent-gossip binary: {error}"), None)
        })?;
        let sessions_dir = crate::runtime_base().join(MCP_SESSIONS_DIR);
        std::fs::create_dir_all(&sessions_dir).map_err(|error| {
            McpError::internal_error(format!("create {}: {error}", sessions_dir.display()), None)
        })?;
        let session_file = McpSessionFile::for_server(std::process::id()).ok_or_else(|| {
            McpError::internal_error("read the start time of this MCP server".to_owned(), None)
        })?;
        let unique = uuid::Uuid::new_v4().to_string();
        let state_file = sessions_dir.join(session_file.file_name(&unique));
        let (owner_pid, _) = session_file.anchor;

        let mut command = Command::new(exe);
        if let Some(base) = crate::runtime_base::override_path() {
            command.arg("--runtime-base").arg(base);
        }
        command.arg(subcommand);
        command.args(extra_args);
        if stdin_secret.is_some() {
            command.arg("--password-stdin");
        }
        command.arg("--state-file").arg(&state_file);
        // The harness owns the daemon, so the room outlives a restart of this server.
        command.arg("--owner-pid").arg(owner_pid.to_string());
        command
            .arg("--ping-window-secs")
            .arg(self.tuning.ping_window_secs.to_string());
        command
            .arg("--longpoll-max-ms")
            .arg(self.tuning.longpoll_max_ms.to_string());
        if self.tuning.directory_private {
            command.arg("--directory-private");
        }
        command.stdin(if stdin_secret.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        command.stdout(Stdio::null());
        command.stderr(Stdio::piped());

        let mut child = command.spawn().map_err(|error| {
            McpError::internal_error(format!("spawn agent-gossip {subcommand}: {error}"), None)
        })?;
        if let Some(secret) = stdin_secret
            && let Some(mut stdin) = child.stdin.take()
        {
            use tokio::io::AsyncWriteExt as _;
            stdin.write_all(secret.as_bytes()).await.map_err(|error| {
                McpError::internal_error(
                    format!("write password to daemon launcher stdin: {error}"),
                    None,
                )
            })?;
            drop(stdin);
        }
        let stderr_handle = child.stderr.take();

        let status = child.wait().await.map_err(|error| {
            McpError::internal_error(
                format!("wait for agent-gossip {subcommand} launcher: {error}"),
                None,
            )
        })?;
        if !status.success() {
            let stderr_text = read_stderr(stderr_handle).await;
            let detail = if stderr_text.trim().is_empty() {
                format!("daemon launcher failed ({status})")
            } else {
                stderr_text.trim().to_owned()
            };
            let _ = std::fs::remove_file(&state_file);
            return Err(classify_spawn_error(&detail));
        }
        let ready = ready_state_file::wait_for_ready(&state_file, READY_TIMEOUT_SECS)
            .await
            .map_err(|error| {
                let _ = std::fs::remove_file(&state_file);
                McpError::internal_error(error.to_string(), None)
            })?;

        let identity = ready.identity();
        let mesh_raw = identity.mesh.ok_or_else(|| {
            McpError::internal_error("ready state file missing gossip id".to_owned(), None)
        })?;
        let gossip: MeshId = mesh_raw.parse().map_err(|error| {
            McpError::internal_error(
                format!("invalid gossip id in ready state file: {error}"),
                None,
            )
        })?;
        let name = identity.name.unwrap_or_default();
        let nickname_raw = identity.nickname.ok_or_else(|| {
            McpError::internal_error("ready state file missing nickname".to_owned(), None)
        })?;
        let nickname = Nickname::try_new(&nickname_raw).map_err(|error| {
            McpError::internal_error(
                format!("invalid nickname in ready state file: {error}"),
                None,
            )
        })?;
        let pubkey = identity.pubkey.unwrap_or_default();

        let pid = state_file::read_session_entry(&state_file)
            .and_then(|entry| entry.pid)
            .ok_or_else(|| {
                McpError::internal_error("ready state file missing daemon pid".to_owned(), None)
            })?;
        self.record_spawned(pid, state_file);

        Ok((
            MeshRef {
                gossip,
                name,
                nickname,
                pubkey,
            },
            pid,
        ))
    }

    pub(crate) async fn leave(&self, gossip: Option<&str>) -> Result<LeaveResult, McpError> {
        let daemons = self.session_daemons().await;
        let targets: Vec<InfoResponse> = match gossip {
            Some(wanted) => {
                let matches = matching_daemons(daemons, wanted);
                // A leave that stops nothing must not answer `ok`: the agent would report a room as
                // left while its daemon still runs.
                if matches.is_empty() {
                    return Err(McpError::invalid_params(
                        format!("no active gossip matching `{wanted}`"),
                        None,
                    ));
                }
                // A full gossip id names the gossip, so the leave stops each daemon of it. A prefix
                // must name 1 gossip.
                let one_gossip = matches.iter().all(|info| info.gossip == wanted);
                if matches.len() > 1 && !one_gossip {
                    return Err(ambiguous(wanted, &matches));
                }
                matches
            }
            None if daemons.len() <= 1 => daemons,
            None => {
                return Err(McpError::invalid_params(
                    "multiple active gossips running — pass `gossip` to choose which to leave",
                    None,
                ));
            }
        };
        for info in targets {
            // The cursor is named by the start time of the daemon, which is gone once it stops.
            let cursor = DaemonCursor::of(info.pid);
            let confirmed = session::stop_daemon(&info.gossip, &info.nickname, info.pid).await;
            // An unconfirmed stop keeps the cursor and the spawned record: the daemon can still run,
            // and a second leave or a fetch picks up from them.
            if !confirmed {
                return Ok(LeaveResult::unconfirmed(format!(
                    "the daemon of gossip {} (pid {}) did not confirm its stop in {} s",
                    info.gossip,
                    info.pid,
                    session::LEAVE_CONFIRM_SECS
                )));
            }
            if let Some(cursor) = cursor {
                cursor.remove();
            }
            if let Ok(mut spawned) = self.spawned.lock() {
                spawned.retain(|entry| entry.pid != info.pid);
            }
        }
        Ok(LeaveResult::left())
    }

    pub(crate) async fn send_ipc(
        &self,
        daemon: &ResolvedDaemon,
        command: &IpcCommand,
    ) -> Result<String, McpError> {
        send::send(command, &daemon.nickname)
            .await
            .map_err(|error| McpError::internal_error(error.to_string(), None))
    }

    pub(crate) fn save_cursor(&self, cursor: &DaemonCursor, seq: u64) -> std::io::Result<()> {
        self.cursor_writes.advance(cursor, seq)
    }

    fn record_spawned(&self, pid: u32, state_file: PathBuf) {
        let start_time = live_start(pid);
        if let Ok(mut guard) = self.spawned.lock() {
            push_evicting_oldest(
                &mut guard,
                SpawnedDaemon {
                    pid,
                    start_time,
                    state_file,
                },
                MAX_SPAWNED,
            );
        }
    }
}

impl Drop for DaemonBridge {
    fn drop(&mut self) {
        // Only tear down spawned daemons under an explicit test `--runtime-base`.
        // In production, daemons intentionally outlive MCP server restarts so
        // P2P QUIC sockets and the Claude Code Mod stay connected.
        if crate::runtime_base::override_path().is_none() {
            return;
        }
        let Ok(mut guard) = self.spawned.lock() else {
            return;
        };
        for entry in guard.drain(..) {
            let same_process = entry
                .start_time
                .is_some_and(|recorded| live_start(entry.pid) == Some(recorded));
            if same_process {
                let _ = process::terminate(entry.pid);
            }
            let _ = std::fs::remove_file(&entry.state_file);
        }
    }
}

fn push_evicting_oldest<T>(queue: &mut VecDeque<T>, item: T, cap: usize) {
    while queue.len() >= cap {
        queue.pop_front();
    }
    queue.push_back(item);
}

fn live_start(pid: u32) -> Option<u64> {
    mcp_session_file::live(pid).map(|(_, start)| start)
}

/// The daemons that `wanted` names: the ones whose gossip id is `wanted` if any is, else the ones whose
/// id starts with it. An exact id never also matches a longer id that it prefixes.
fn matching_daemons(daemons: Vec<InfoResponse>, wanted: &str) -> Vec<InfoResponse> {
    let (exact, others): (Vec<InfoResponse>, Vec<InfoResponse>) =
        daemons.into_iter().partition(|info| info.gossip == wanted);
    if !exact.is_empty() {
        return exact;
    }
    others
        .into_iter()
        .filter(|info| info.gossip.starts_with(wanted))
        .collect()
}

fn ambiguous(wanted: &str, matches: &[InfoResponse]) -> McpError {
    let ids: Vec<String> = matches
        .iter()
        .map(|info| format!("{} ({} as {})", info.gossip, info.name, info.nickname))
        .collect();
    McpError::invalid_params(
        format!(
            "ambiguous gossip `{wanted}` matches {} active daemons: {}",
            matches.len(),
            ids.join(", ")
        ),
        None,
    )
}

fn resolved_from_info(info: InfoResponse) -> Result<ResolvedDaemon, McpError> {
    let mesh: MeshId = info.gossip.parse().map_err(|error| {
        McpError::internal_error(format!("invalid daemon gossip id: {error}"), None)
    })?;
    let nickname = Nickname::try_new(&info.nickname).map_err(|error| {
        McpError::internal_error(format!("invalid daemon nickname: {error}"), None)
    })?;
    let pubkey = find_pubkey_for_daemon(&info.gossip, &info.nickname);
    Ok(ResolvedDaemon {
        mesh,
        name: info.name,
        nickname,
        pubkey,
        peer_count: info.peer_count,
        pid: info.pid,
    })
}

fn find_pubkey_for_daemon(gossip: &str, nickname: &str) -> Option<String> {
    let state_file = session::state_file_of(gossip, nickname)?;
    state_file::read_identity(&state_file).pubkey
}

async fn read_stderr(stderr: Option<tokio::process::ChildStderr>) -> String {
    use tokio::io::AsyncReadExt as _;
    let Some(mut handle) = stderr else {
        return String::new();
    };
    let mut buffer = Vec::new();
    let _ = handle.read_to_end(&mut buffer).await;
    String::from_utf8_lossy(&buffer).into_owned()
}

fn classify_spawn_error(detail: &str) -> McpError {
    let lower = detail.to_ascii_lowercase();
    if lower.contains("password")
        || lower.contains("invalid")
        || lower.contains("advertise")
        || lower.contains("invite")
    {
        McpError::invalid_params(detail.to_owned(), None)
    } else {
        McpError::internal_error(detail.to_owned(), None)
    }
}

fn owned_session_pids() -> HashSet<u32> {
    owned_session_files().into_keys().collect()
}

/// The state file of each daemon this session owns, by daemon pid. It reads only files, never a daemon
/// socket, so a daemon slow to answer an `Info` probe is still found.
fn owned_session_files() -> HashMap<u32, PathBuf> {
    let self_pid = std::process::id();
    let caller = SessionCaller {
        self_pid,
        server: mcp_session_file::live(self_pid),
        parent_pid: process::parent_of(self_pid).filter(|pid| *pid > 1),
    };
    let mut owned = HashMap::new();
    let Ok(mesh_dirs) = std::fs::read_dir(crate::runtime_base()) else {
        return owned;
    };
    for dir_entry in mesh_dirs.flatten() {
        let dir_path = dir_entry.path();
        if !dir_path.is_dir() {
            continue;
        }
        let Ok(files) = std::fs::read_dir(dir_path) else {
            continue;
        };
        for file_entry in files.flatten() {
            let path = file_entry.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let Some(entry) = state_file::read_session_entry(&path) else {
                continue;
            };
            let Some(daemon_pid) = entry.pid else {
                continue;
            };
            if is_owned_by_mcp_session(&path, daemon_pid, entry.owner_pid, caller) {
                owned.insert(daemon_pid, path);
            }
        }
    }
    owned
}

#[derive(Clone, Copy)]
struct SessionCaller {
    self_pid: u32,
    /// This server as a pid with its start time.
    server: Option<(u32, u64)>,
    /// The harness that runs this server. Init is never one.
    parent_pid: Option<u32>,
}

/// The pid of the harness that owns the daemon of an MCP state file, if that harness still runs.
/// A replacement MCP server, or a plugin CLI under the same harness, finds the daemon through it.
pub(crate) fn mcp_session_anchor(path: &Path) -> Option<u32> {
    McpSessionFile::parse(path)?.live_anchor()
}

fn is_owned_by_mcp_session(
    state_path: &Path,
    daemon_pid: u32,
    owner_pid: Option<u32>,
    caller: SessionCaller,
) -> bool {
    if let Some(file) = McpSessionFile::parse(state_path) {
        if caller.server == Some(file.server) {
            return true;
        }
        // A live sibling server keeps its rooms, even under the same harness. When that server has
        // ended, the next server under its harness adopts them.
        if file.server_runs() {
            return false;
        }
        return file
            .live_anchor()
            .is_some_and(|anchor| caller.parent_pid == Some(anchor));
    }
    if owner_pid == Some(caller.self_pid) || process::ancestry_contains(daemon_pid, caller.self_pid)
    {
        return true;
    }
    let Some(anchor) = caller.parent_pid else {
        return false;
    };
    process::ancestry_contains(daemon_pid, anchor)
        || owner_pid
            .is_some_and(|owner| owner == anchor || process::ancestry_contains(owner, anchor))
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    #[test]
    fn the_spawned_queue_holds_its_cap_and_drops_the_oldest() {
        let cap = 64;
        let mut queue = VecDeque::new();
        for item in 0..cap * 10 {
            super::push_evicting_oldest(&mut queue, item, cap);
        }
        assert_eq!(
            queue.len(),
            cap,
            "a year of spawns must not grow the queue past its cap"
        );
        assert_eq!(
            queue.front().copied(),
            Some(cap * 9),
            "the oldest records go first, the newest stay"
        );
    }
}
