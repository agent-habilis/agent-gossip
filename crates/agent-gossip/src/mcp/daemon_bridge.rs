use std::collections::{HashSet, VecDeque};
use std::process::Stdio;
use std::sync::Mutex as StdMutex;

use habilis_network::protocol::{MeshId, Nickname};
use habilis_network::runtime::state_file;
use habilis_network::util::process;
use rmcp::model::ErrorData as McpError;
use tokio::process::Command;

use super::daemon_cursor::{self, CursorWrites, DaemonCursor};
use super::{GossipSummary, LeaveResult, MeshRef, not_in_mesh_error};
use crate::a2a::ipc_command::IpcCommand;
use crate::cli::info_response::{self, InfoResponse};
use crate::cli::owned_daemon::OwnedDaemon;
use crate::cli::viewer::Viewer;
use crate::cli::{send, session};
use crate::process_ref::ProcessRef;

/// Maximum number of MCP-spawned daemon records tracked for test teardown.
/// When full, the oldest record is evicted.
const MAX_SPAWNED: usize = 64;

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
        let first: Option<state_file::SessionIdentity> = owned_daemons()
            .into_iter()
            .find(|daemon| daemon.pid != new_pid && daemon.gossip == gossip)
            .map(|daemon| state_file::read_identity(&daemon.state_file));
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

    /// The live daemons this session owns, asked only in the rooms whose id starts with `wanted`
    /// when it is given, so naming one room probes one socket, not every room's.
    async fn session_daemons(&self, wanted: Option<&str>) -> Vec<InfoResponse> {
        let mut daemons = owned_daemons();
        if let Some(wanted) = wanted {
            daemons.retain(|daemon| daemon.gossip.starts_with(wanted));
        }
        if daemons.is_empty() {
            return Vec::new();
        }
        let owned: HashSet<u32> = daemons.iter().map(|daemon| daemon.pid).collect();
        let gossips: Vec<&str> = daemons
            .iter()
            .map(|daemon| daemon.gossip.as_str())
            .collect();
        let in_rooms = info_response::live_daemons_in(&gossips).await;
        in_rooms
            .into_iter()
            .filter(|info| owned.contains(&info.pid))
            .collect()
    }

    pub(crate) async fn list_live(&self) -> Vec<GossipSummary> {
        let live = self.session_daemons(None).await;
        live.into_iter()
            .map(|info| GossipSummary {
                gossip: info.gossip,
                name: info.name,
                nickname: info.nickname,
                peer_count: info.peer_count,
                pid: info.pid,
                unread: info.unread,
            })
            .collect()
    }

    /// This session's live daemon in the room `gossip`, a full id, if it runs one.
    pub(crate) async fn live_in(&self, gossip: &str) -> Result<Option<ResolvedDaemon>, McpError> {
        let daemons = self.session_daemons(Some(gossip)).await;
        let found = daemons.into_iter().find(|info| info.gossip == gossip);
        found.map(resolved_from_info).transpose()
    }

    pub(crate) async fn resolve(&self, gossip: Option<&str>) -> Result<ResolvedDaemon, McpError> {
        let daemons = self.session_daemons(gossip).await;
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
        let viewer = server_viewer().ok_or_else(|| {
            McpError::internal_error("read the start time of this MCP server".to_owned(), None)
        })?;
        let Viewer::Server { session, server } = viewer else {
            return Err(McpError::internal_error(
                "this MCP server has no server identity".to_owned(),
                None,
            ));
        };

        let mut command = Command::new(exe);
        if let Some(base) = crate::runtime_base::override_path() {
            command.arg("--runtime-base").arg(base);
        }
        command.arg(subcommand);
        command.args(extra_args);
        if stdin_secret.is_some() {
            command.arg("--password-stdin");
        }
        // The session owns the daemon, so the room outlives a restart of this server, and the server
        // holds it, so a live sibling server under the same session leaves it alone.
        command.arg("--session-pid").arg(session.pid.to_string());
        command.arg("--holder-pid").arg(server.pid.to_string());
        command.arg("--detach");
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
        command.stdout(Stdio::piped());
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
        // The launcher waits until the daemon serves, so its exit is the end of the start.
        let output = child.wait_with_output().await.map_err(|error| {
            McpError::internal_error(
                format!("wait for agent-gossip {subcommand} launcher: {error}"),
                None,
            )
        })?;
        if !output.status.success() {
            let stderr_text = String::from_utf8_lossy(&output.stderr);
            let detail = if stderr_text.trim().is_empty() {
                format!("daemon launcher failed ({})", output.status)
            } else {
                stderr_text.trim().to_owned()
            };
            return Err(classify_spawn_error(&detail));
        }
        let identity: LaunchedIdentity =
            serde_json::from_slice(&output.stdout).map_err(|error| {
                McpError::internal_error(format!("parse the daemon identity: {error}"), None)
            })?;
        let gossip: MeshId = identity.gossip.parse().map_err(|error| {
            McpError::internal_error(
                format!("invalid gossip id from the launcher: {error}"),
                None,
            )
        })?;
        let nickname = Nickname::try_new(&identity.nickname).map_err(|error| {
            McpError::internal_error(format!("invalid nickname from the launcher: {error}"), None)
        })?;
        self.record_spawned(identity.pid);

        Ok((
            MeshRef {
                gossip,
                name: identity.name.unwrap_or_default(),
                nickname,
                pubkey: identity.pubkey.unwrap_or_default(),
            },
            identity.pid,
        ))
    }

    pub(crate) async fn leave(&self, gossip: Option<&str>) -> Result<LeaveResult, McpError> {
        let daemons = self.session_daemons(gossip).await;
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

    fn record_spawned(&self, pid: u32) {
        let start_time = live_start(pid);
        if let Ok(mut guard) = self.spawned.lock() {
            push_evicting_oldest(&mut guard, SpawnedDaemon { pid, start_time }, MAX_SPAWNED);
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
    ProcessRef::live(pid).map(|process| process.start)
}

/// What the `--detach` launcher prints once the daemon serves.
#[derive(serde::Deserialize)]
struct LaunchedIdentity {
    gossip: String,
    name: Option<String>,
    nickname: String,
    pubkey: Option<String>,
    pid: u32,
}

/// This server as the viewer of its session's daemons. The session is the harness that runs this
/// server: its parent. A parent that is init, or unknown, names no harness, so the server is its own
/// session and its rooms end with it. `None` if the start time of the server cannot be read.
fn server_viewer() -> Option<Viewer> {
    let server = ProcessRef::live(std::process::id())?;
    let session = process::parent_of(server.pid)
        .filter(|pid| *pid > 1)
        .and_then(ProcessRef::live)
        .unwrap_or(server);
    Some(Viewer::Server { session, server })
}

fn owned_daemons() -> Vec<OwnedDaemon> {
    server_viewer().map_or_else(Vec::new, session::owned_daemons)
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
