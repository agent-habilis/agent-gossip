use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use habilis_network::protocol::{MeshId, Nickname};
use habilis_network::runtime::state_file;
use habilis_network::util::process;
use rmcp::model::ErrorData as McpError;
use tokio::process::Command;

use super::{GossipSummary, MeshRef, not_in_mesh_error};
use crate::a2a::ipc_command::IpcCommand;
use crate::cli::info_response::{self, InfoResponse};
use crate::cli::{ready_state_file, send};

/// Maximum number of per-gossip fetch cursors held in memory. When full, the
/// oldest entry is evicted so memory stays bounded over year-long runs.
const MAX_CURSORS: usize = 64;

/// Maximum number of MCP-spawned daemon records tracked for test teardown.
/// When full, the oldest record is evicted.
const MAX_SPAWNED: usize = 64;

const READY_TIMEOUT_SECS: u64 = 30;
const LEAVE_TIMEOUT_SECS: u64 = 8;

#[derive(Debug, Clone)]
pub(crate) struct ResolvedDaemon {
    pub(crate) mesh: MeshId,
    pub(crate) name: String,
    pub(crate) nickname: Nickname,
    pub(crate) pubkey: Option<String>,
    pub(crate) peer_count: usize,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct DaemonTuning {
    pub(crate) directory_private: bool,
    pub(crate) ping_window_secs: u64,
    pub(crate) longpoll_max_ms: u64,
}

struct BoundedCursors {
    map: HashMap<String, u64>,
    order: VecDeque<String>,
}

impl BoundedCursors {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(&self, mesh: &str) -> u64 {
        self.map.get(mesh).copied().unwrap_or(0)
    }

    fn set(&mut self, mesh: String, seq: u64) {
        if !self.map.contains_key(&mesh) {
            if self.map.len() >= MAX_CURSORS
                && let Some(oldest) = self.order.pop_front()
            {
                self.map.remove(&oldest);
            }
            self.order.push_back(mesh.clone());
        }
        self.map.insert(mesh, seq);
    }

    fn remove(&mut self, mesh: &str) {
        self.map.remove(mesh);
        self.order.retain(|entry| entry != mesh);
    }
}

struct SpawnedDaemon {
    pid: u32,
    start_time: Option<u64>,
    state_file: PathBuf,
}

pub(crate) struct DaemonBridge {
    tuning: DaemonTuning,
    cursors: StdMutex<BoundedCursors>,
    spawned: StdMutex<VecDeque<SpawnedDaemon>>,
}

impl DaemonBridge {
    pub(crate) fn new(tuning: DaemonTuning) -> Self {
        Self {
            tuning,
            cursors: StdMutex::new(BoundedCursors::new()),
            spawned: StdMutex::new(VecDeque::new()),
        }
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
                let mut matches: Vec<InfoResponse> = daemons
                    .into_iter()
                    .filter(|info| info.gossip == wanted || info.gossip.starts_with(wanted))
                    .collect();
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
                    count => {
                        let ids: Vec<String> = matches
                            .iter()
                            .map(|info| format!("{} ({})", info.gossip, info.name))
                            .collect();
                        return Err(McpError::invalid_params(
                            format!(
                                "ambiguous gossip prefix `{wanted}` matches {count} active gossips: {}",
                                ids.join(", ")
                            ),
                            None,
                        ));
                    }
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
    ) -> Result<MeshRef, McpError> {
        let exe = std::env::current_exe().map_err(|error| {
            McpError::internal_error(format!("locate agent-gossip binary: {error}"), None)
        })?;
        let sessions_dir = crate::runtime_base().join("mcp-sessions");
        std::fs::create_dir_all(&sessions_dir).map_err(|error| {
            McpError::internal_error(format!("create {}: {error}", sessions_dir.display()), None)
        })?;
        let state_file = sessions_dir.join(format!("{}.json", uuid::Uuid::new_v4()));

        let mut command = Command::new(exe);
        if let Some(base) = crate::runtime_base::override_path() {
            command.arg("--runtime-base").arg(base);
        }
        command.arg(subcommand);
        command.args(extra_args);
        command.arg("--state-file").arg(&state_file);
        command
            .arg("--owner-pid")
            .arg(std::process::id().to_string());
        command
            .arg("--ping-window-secs")
            .arg(self.tuning.ping_window_secs.to_string());
        command
            .arg("--longpoll-max-ms")
            .arg(self.tuning.longpoll_max_ms.to_string());
        if self.tuning.directory_private {
            command.arg("--directory-private");
        }
        command.stdin(Stdio::null());
        command.stdout(Stdio::null());
        command.stderr(Stdio::piped());

        let mut child = command.spawn().map_err(|error| {
            McpError::internal_error(format!("spawn agent-gossip {subcommand}: {error}"), None)
        })?;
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

        if let Some(directory) = state_file::read_session_entry(&state_file)
            && let Some(pid) = directory.pid
        {
            self.record_spawned(pid, state_file);
        }

        Ok(MeshRef {
            gossip,
            name,
            nickname,
            pubkey,
        })
    }

    pub(crate) async fn leave(&self, gossip: Option<&str>) -> Result<(), McpError> {
        let daemons = self.session_daemons().await;
        if daemons.is_empty() {
            return Ok(());
        }
        let target: Option<InfoResponse> = match gossip {
            Some(wanted) => select_matching_daemon(daemons, wanted)?,
            None if daemons.len() == 1 => daemons.into_iter().next(),
            None => {
                return Err(McpError::invalid_params(
                    "multiple active gossips running — pass `gossip` to choose which to leave",
                    None,
                ));
            }
        };
        let Some(info) = target else {
            return Ok(());
        };
        let _ = process::terminate(info.pid);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(LEAVE_TIMEOUT_SECS);
        while tokio::time::Instant::now() < deadline {
            let live = info_response::live_daemons().await;
            let still_live = live.into_iter().any(|item| item.pid == info.pid);
            if !still_live {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if let Ok(mut spawned) = self.spawned.lock() {
            spawned.retain(|entry| entry.pid != info.pid);
        }
        if let Ok(mut cursors) = self.cursors.lock() {
            cursors.remove(&info.gossip);
        }
        Ok(())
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

    pub(crate) fn cursor_for(&self, mesh: &str) -> u64 {
        self.cursors.lock().map_or(0, |guard| guard.get(mesh))
    }

    pub(crate) fn advance_cursor(&self, mesh: &str, seq: u64) {
        if let Ok(mut guard) = self.cursors.lock() {
            guard.set(mesh.to_owned(), seq);
        }
    }

    fn record_spawned(&self, pid: u32, state_file: PathBuf) {
        let start_time = process::live_start_time(pid);
        if let Ok(mut guard) = self.spawned.lock() {
            if guard.len() >= MAX_SPAWNED {
                guard.pop_front();
            }
            guard.push_back(SpawnedDaemon {
                pid,
                start_time,
                state_file,
            });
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
                .is_some_and(|recorded| process::live_start_time(entry.pid) == Some(recorded));
            if same_process {
                let _ = process::terminate(entry.pid);
            }
            let _ = std::fs::remove_file(&entry.state_file);
        }
    }
}

fn select_matching_daemon(
    daemons: Vec<InfoResponse>,
    wanted: &str,
) -> Result<Option<InfoResponse>, McpError> {
    let mut matches: Vec<InfoResponse> = daemons
        .into_iter()
        .filter(|info| info.gossip == wanted || info.gossip.starts_with(wanted))
        .collect();
    match matches.len() {
        0 => Ok(None),
        1 => Ok(matches.pop()),
        count => {
            let ids: Vec<String> = matches
                .iter()
                .map(|info| format!("{} ({})", info.gossip, info.name))
                .collect();
            Err(McpError::invalid_params(
                format!(
                    "ambiguous gossip prefix `{wanted}` matches {count} active gossips: {}",
                    ids.join(", ")
                ),
                None,
            ))
        }
    }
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
    })
}

fn find_pubkey_for_daemon(gossip: &str, nickname: &str) -> Option<String> {
    let base = crate::runtime_base();
    let prefix_chars = gossip.chars().take(12);
    let prefix: String = prefix_chars.collect();
    let file_name = format!("{nickname}.state.json");
    let candidate: PathBuf = base.join(&prefix).join(file_name);
    if candidate.is_file()
        && let Some(pubkey) = state_file::read_identity(&candidate).pubkey
    {
        return Some(pubkey);
    }
    let sessions = base.join("mcp-sessions");
    let entries = std::fs::read_dir(&sessions).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if is_matching_state_file(&path, gossip, nickname)
            && let Some(pubkey) = state_file::read_identity(&path).pubkey
        {
            return Some(pubkey);
        }
    }
    None
}

fn is_matching_state_file(path: &Path, gossip: &str, nickname: &str) -> bool {
    state_file::read_session_entry(path).is_some_and(|entry| {
        entry.mesh.as_deref() == Some(gossip) && entry.nickname.as_deref() == Some(nickname)
    })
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
    let self_pid = std::process::id();
    let parent_pid = process::parent_of(self_pid);
    let mut owned = HashSet::new();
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
            if is_owned_by_mcp_session(daemon_pid, entry.owner_pid, self_pid, parent_pid) {
                owned.insert(daemon_pid);
            }
        }
    }
    owned
}

fn is_owned_by_mcp_session(
    daemon_pid: u32,
    owner_pid: Option<u32>,
    self_pid: u32,
    parent_pid: Option<u32>,
) -> bool {
    if owner_pid == Some(self_pid) || process::ancestry_contains(daemon_pid, self_pid) {
        return true;
    }
    // A daemon explicitly owned by a sibling `agent-gossip` MCP server belongs
    // to that server, even when both servers share a parent process.
    if let Some(owner) = owner_pid
        && owner != self_pid
        && process::comm_of(owner).as_deref() == Some("agent-gossip")
    {
        return false;
    }
    let Some(anchor) = parent_pid else {
        return false;
    };
    process::ancestry_contains(daemon_pid, anchor)
        || owner_pid
            .is_some_and(|owner| owner == anchor || process::ancestry_contains(owner, anchor))
}
