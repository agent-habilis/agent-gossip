use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use habilis_network::protocol::{MeshId, Nickname};
use habilis_network::runtime::state_file;
use habilis_network::util::process;
use habilis_network::util::tuning::PING_WINDOW;
use rmcp::model::ErrorData as McpError;
use tokio::process::Command;

use super::daemon_cursor::{self, CursorWrites, DaemonCursor};
use super::{GossipSummary, LeaveResult, MeshRef, not_in_mesh_error};
use crate::a2a::ipc_command::IpcCommand;
use crate::a2a::tuning::LONGPOLL_MAX_MS;
use crate::cli::info_response::{self, InfoResponse};
use crate::cli::owned_daemon::OwnedDaemon;
use crate::cli::viewer::Viewer;
use crate::cli::{send, session};
use crate::process_ref::ProcessRef;

#[derive(Debug, Clone)]
pub(crate) struct ResolvedDaemon {
    pub(crate) mesh: MeshId,
    pub(crate) name: String,
    pub(crate) nickname: Nickname,
    pub(crate) pubkey: Option<String>,
    pub(crate) peer_count: usize,
    /// The daemon as one process instance: its fetch cursor is named by the pid and the start, and
    /// a pid read again later could name a later process.
    pub(crate) process: ProcessRef,
}

/// What a daemon may take beyond the wait a command asks for. It answers a command in one turn of
/// its loop, so a reply this late means it stopped or wedged.
const IPC_REPLY_SLACK: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy)]
pub(crate) struct DaemonTuning {
    pub(crate) directory_private: bool,
    pub(crate) ping_window_secs: u64,
    pub(crate) longpoll_max_ms: u64,
}

/// A daemon of this session that answered `Info`, with the process and the state file its registry
/// record names.
struct SessionDaemon {
    info: InfoResponse,
    process: ProcessRef,
    state_file: PathBuf,
}

impl SessionDaemon {
    fn label(&self) -> String {
        let info = &self.info;
        format!("{} ({} as {})", info.gossip, info.name, info.nickname)
    }
}

/// What `spawn_daemon` starts and how the caller adds it to the command line of the launcher.
pub(crate) struct DaemonLaunch<'args> {
    pub(crate) subcommand: &'static str,
    /// Options, each before `--`.
    pub(crate) options: &'args [String],
    /// The positional value, after `--` and after every option, so a value that looks like a flag stays
    /// a value. `create` has none.
    pub(crate) target: Option<&'args str>,
    pub(crate) stdin_secret: Option<&'args str>,
}

pub(crate) struct DaemonBridge {
    tuning: DaemonTuning,
    cursor_writes: CursorWrites,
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
            membership: tokio::sync::Mutex::new(()),
        }
    }

    pub(crate) async fn lock_membership(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.membership.lock().await
    }

    /// The live daemons this session owns, asked only in the rooms whose id starts with `wanted`
    /// when it is given, so naming one room probes one socket, not every room's.
    async fn session_daemons(&self, wanted: Option<&str>) -> Vec<SessionDaemon> {
        let mut daemons = owned_daemons();
        if let Some(wanted) = wanted {
            daemons.retain(|daemon| daemon.gossip.starts_with(wanted));
        }
        if daemons.is_empty() {
            return Vec::new();
        }
        let gossips: Vec<&str> = daemons
            .iter()
            .map(|daemon| daemon.gossip.as_str())
            .collect();
        let in_rooms = info_response::live_daemons_in(&gossips).await;
        let mut owned: HashMap<u32, (ProcessRef, PathBuf)> = daemons
            .into_iter()
            .map(|daemon| (daemon.process.pid, (daemon.process, daemon.state_file)))
            .collect();
        in_rooms
            .into_iter()
            .filter_map(|info| {
                let (process, state_file) = owned.remove(&info.pid)?;
                Some(SessionDaemon {
                    info,
                    process,
                    state_file,
                })
            })
            .collect()
    }

    pub(crate) async fn list_live(&self) -> Vec<GossipSummary> {
        let live = self.session_daemons(None).await;
        live.into_iter()
            .map(|daemon| daemon.info)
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
        let found = daemons
            .into_iter()
            .find(|daemon| daemon.info.gossip == gossip);
        found.map(resolved_from_info).transpose()
    }

    pub(crate) async fn resolve(&self, gossip: Option<&str>) -> Result<ResolvedDaemon, McpError> {
        let daemons = self.session_daemons(gossip).await;
        let selected = match gossip {
            Some(wanted) => {
                let mut matches = matching(daemons, wanted, |daemon| &daemon.info.gossip);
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
                    _ => {
                        let ids: Vec<String> = matches.iter().map(SessionDaemon::label).collect();
                        return Err(ambiguous(wanted, &ids));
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
                        .map(|daemon| format!("{} ({})", daemon.info.gossip, daemon.info.name))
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

    /// Start a daemon for this session and answer its identity and its process.
    pub(crate) async fn spawn_daemon(
        &self,
        launch: DaemonLaunch<'_>,
    ) -> Result<(MeshRef, ProcessRef), McpError> {
        let DaemonLaunch {
            subcommand,
            options,
            target,
            stdin_secret,
        } = launch;
        let exe = std::env::current_exe().map_err(|error| {
            McpError::internal_error(format!("locate agent-gossip binary: {error}"), None)
        })?;
        let viewer = server_viewer()?;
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
        command.args(options);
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
        if let Some(target) = target {
            command.arg("--").arg(target);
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
        // The launcher waits until the daemon serves, so a daemon with no live process ended at once.
        let daemon = ProcessRef::live(identity.pid).ok_or_else(|| {
            McpError::internal_error(
                format!(
                    "the daemon (pid {}) ended right after it started",
                    identity.pid
                ),
                None,
            )
        })?;

        Ok((
            MeshRef {
                gossip,
                name: identity.name.unwrap_or_default(),
                nickname,
                pubkey: identity.pubkey.unwrap_or_default(),
            },
            daemon,
        ))
    }

    /// Stop the daemons that `gossip` names, or the only daemon of this session. The targets come from the
    /// registry records, not from a probe: a daemon that does not answer `Info` still runs. It holds the
    /// membership lock, as a create or a join does, so a join at once cannot pick the daemon that this
    /// leave stops.
    pub(crate) async fn leave(&self, gossip: Option<&str>) -> Result<LeaveResult, McpError> {
        let _membership = self.lock_membership().await;
        let daemons = match session::try_owned_daemons(server_viewer()?) {
            Ok(daemons) => daemons,
            Err(error) => {
                return Ok(LeaveResult::unconfirmed(format!(
                    "read the registry of daemons: {error}"
                )));
            }
        };
        let targets: Vec<OwnedDaemon> = match gossip {
            Some(wanted) => {
                let matches = matching(daemons, wanted, |daemon| &daemon.gossip);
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
                let one_gossip = matches.iter().all(|daemon| daemon.gossip == wanted);
                if matches.len() > 1 && !one_gossip {
                    let ids: Vec<String> = matches
                        .iter()
                        .map(|daemon| format!("{} (as {})", daemon.gossip, daemon.nickname))
                        .collect();
                    return Err(ambiguous(wanted, &ids));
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
        // Every target is signalled, at once: one that does not confirm must not leave the others
        // running.
        let stops = targets.iter().map(|daemon| async move {
            let stopped =
                session::stop_daemon(&daemon.gossip, &daemon.nickname, daemon.process).await;
            (daemon, stopped)
        });
        let mut unconfirmed = Vec::new();
        for (daemon, stopped) in futures_util::future::join_all(stops).await {
            // An unconfirmed stop keeps the cursor: the daemon can still run, and a second leave or a
            // fetch picks up from it.
            if !stopped {
                unconfirmed.push(format!("{} (pid {})", daemon.gossip, daemon.process.pid));
                continue;
            }
            let cursor = DaemonCursor::of_process(daemon.process);
            // The daemon has ended, so a cursor left behind is only a file that the next prune takes.
            let _ = self.cursor_writes.remove(&cursor).await;
        }
        // A server runs as long as its harness, so the cursors of daemons that ended any other way are
        // swept here too, not only when the server starts.
        daemon_cursor::prune_stale(&crate::runtime_base());
        if unconfirmed.is_empty() {
            return Ok(LeaveResult::left());
        }
        Ok(LeaveResult::unconfirmed(format!(
            "the daemon of gossip {} did not confirm its stop in {} s",
            unconfirmed.join(", "),
            session::LEAVE_CONFIRM_SECS
        )))
    }

    /// Send `command` to `daemon` and wait for its reply, at most as long as the command may wait
    /// plus [`IPC_REPLY_SLACK`]. A daemon that stops or wedges after `resolve` found it would else
    /// hold the tool call, and the agent's turn, for ever.
    pub(crate) async fn send_ipc(
        &self,
        daemon: &ResolvedDaemon,
        command: &IpcCommand,
    ) -> Result<String, McpError> {
        let limit = reply_limit(&self.tuning, command);
        let reply = tokio::time::timeout(limit, send::send(command, &daemon.nickname)).await;
        match reply {
            Ok(sent) => sent.map_err(|error| McpError::internal_error(error.to_string(), None)),
            Err(_) => Err(McpError::internal_error(
                format!(
                    "the daemon of gossip {} did not answer in {} s",
                    daemon.mesh,
                    limit.as_secs()
                ),
                None,
            )),
        }
    }

    pub(crate) async fn save_cursor(&self, cursor: &DaemonCursor, seq: u64) -> std::io::Result<()> {
        self.cursor_writes.advance(cursor, seq).await
    }
}

/// How long the reply to `command` may take: the wait the command asks the daemon for, plus
/// the slack. The daemon may have been started by the CLI with the default waits, so the longer
/// of this server's tuning and the default counts.
fn reply_limit(tuning: &DaemonTuning, command: &IpcCommand) -> Duration {
    let waits = match command {
        IpcCommand::Poll { read, .. } if read.is_long() => {
            Duration::from_millis(tuning.longpoll_max_ms.max(LONGPOLL_MAX_MS))
        }
        IpcCommand::Ping { wait: true, .. } => {
            Duration::from_secs(tuning.ping_window_secs).max(PING_WINDOW)
        }
        IpcCommand::A2aCall { timeout_secs, .. } => Duration::from_secs(*timeout_secs),
        IpcCommand::Poll { .. }
        | IpcCommand::Ping { .. }
        | IpcCommand::Broadcast { .. }
        | IpcCommand::Msg { .. }
        | IpcCommand::A2aStatus { .. }
        | IpcCommand::A2aArtifact { .. }
        | IpcCommand::Peers { .. }
        | IpcCommand::StateMerge { .. }
        | IpcCommand::StateGet { .. }
        | IpcCommand::MetaMerge { .. }
        | IpcCommand::MetaGet { .. }
        | IpcCommand::Topology { .. }
        | IpcCommand::Info
        | IpcCommand::Invite { .. } => Duration::ZERO,
    };
    waits.saturating_add(IPC_REPLY_SLACK)
}

/// The error of a `join_gossip` with no password into a protected room. It gives the command that
/// joins from a terminal of the user: it reads the password from stdin and starts the daemon for this
/// session, so the room is in `list_gossips` and the password never passes through the MCP client.
pub(crate) fn terminal_join_error(
    gossip: &str,
    nickname: Option<&str>,
) -> Result<McpError, McpError> {
    let Viewer::Server { session, .. } = server_viewer()? else {
        return Err(McpError::internal_error(
            "this MCP server has no server identity".to_owned(),
            None,
        ));
    };
    let command = terminal_join_command(
        crate::runtime_base::override_path().map(PathBuf::as_path),
        gossip,
        nickname,
        session,
    );
    Ok(McpError::invalid_params(
        format!(
            "this gossip is password-protected. The password must not pass through this chat: ask the user to run `{command}` in their own terminal, type the password, and press Ctrl-D. The room is then in `list_gossips`."
        ),
        None,
    ))
}

fn terminal_join_command(
    runtime_base: Option<&Path>,
    gossip: &str,
    nickname: Option<&str>,
    session: ProcessRef,
) -> String {
    let mut command = vec!["agent-gossip".to_owned()];
    if let Some(base) = runtime_base {
        command.push("--runtime-base".to_owned());
        command.push(base.display().to_string());
    }
    command.push("join".to_owned());
    if let Some(nickname) = nickname {
        command.push("--nickname".to_owned());
        command.push(nickname.to_owned());
    }
    command.push("--session-pid".to_owned());
    command.push(session.pid.to_string());
    command.push("--detach".to_owned());
    command.push("--password-stdin".to_owned());
    command.push("--".to_owned());
    command.push(gossip.to_owned());
    let quoted: Vec<String> = command.iter().map(|word| shell_quoted(word)).collect();
    quoted.join(" ")
}

/// `word` as 1 word of a POSIX shell. A word of only safe characters stays bare, so the common command
/// reads as typed.
fn shell_quoted(word: &str) -> String {
    let safe =
        |character: char| character.is_ascii_alphanumeric() || "-_./=:,@%+".contains(character);
    if !word.is_empty() && word.chars().all(safe) {
        return word.to_owned();
    }
    let pieces: Vec<&str> = word.split('\'').collect();
    format!("'{}'", pieces.join(r"'\''"))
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

/// This server as the viewer of its session's daemons.
fn server_viewer() -> Result<Viewer, McpError> {
    let server = ProcessRef::live(std::process::id()).ok_or_else(|| {
        McpError::internal_error("read the start time of this MCP server".to_owned(), None)
    })?;
    let parent = process::parent_of(server.pid)
        .filter(|pid| *pid > 1)
        .and_then(ProcessRef::live);
    viewer_for(server, parent)
}

/// The session is the harness that runs this server: its `parent`. A parent that is init, or unknown,
/// names no harness, so the server is its own session and its rooms end with it.
fn viewer_for(server: ProcessRef, parent: Option<ProcessRef>) -> Result<Viewer, McpError> {
    let session = match parent {
        Some(parent) => parent,
        // A daemon refuses pid 1 as its session, so no room could start.
        None if server.pid <= 1 => {
            return Err(McpError::internal_error(
                "this MCP server runs as init (pid 1), so it names no agent session that a room can belong to: run it under an agent harness".to_owned(),
                None,
            ));
        }
        None => server,
    };
    Ok(Viewer::Server { session, server })
}

fn owned_daemons() -> Vec<OwnedDaemon> {
    server_viewer().map_or_else(|_| Vec::new(), session::owned_daemons)
}

/// The daemons that `wanted` names: the ones whose gossip id is `wanted` if any is, else the ones whose
/// id starts with it. An exact id never also matches a longer id that it prefixes.
fn matching<T>(daemons: Vec<T>, wanted: &str, gossip_of: impl Fn(&T) -> &String) -> Vec<T> {
    let (exact, others): (Vec<T>, Vec<T>) = daemons
        .into_iter()
        .partition(|daemon| gossip_of(daemon) == wanted);
    if !exact.is_empty() {
        return exact;
    }
    others
        .into_iter()
        .filter(|daemon| gossip_of(daemon).starts_with(wanted))
        .collect()
}

fn ambiguous(wanted: &str, ids: &[String]) -> McpError {
    McpError::invalid_params(
        format!(
            "ambiguous gossip `{wanted}` matches {} active daemons: {}",
            ids.len(),
            ids.join(", ")
        ),
        None,
    )
}

fn resolved_from_info(daemon: SessionDaemon) -> Result<ResolvedDaemon, McpError> {
    let SessionDaemon {
        info,
        process,
        state_file,
    } = daemon;
    let mesh: MeshId = info.gossip.parse().map_err(|error| {
        McpError::internal_error(format!("invalid daemon gossip id: {error}"), None)
    })?;
    let nickname = Nickname::try_new(&info.nickname).map_err(|error| {
        McpError::internal_error(format!("invalid daemon nickname: {error}"), None)
    })?;
    let pubkey = state_file::read_identity(&state_file).pubkey;
    Ok(ResolvedDaemon {
        mesh,
        name: info.name,
        nickname,
        pubkey,
        peer_count: info.peer_count,
        process,
    })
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
    use std::path::Path;
    use std::time::Duration;

    use crate::a2a::ipc_command::IpcCommand;
    use crate::a2a::poll_read::PollRead;
    use crate::process_ref::ProcessRef;

    /// The words that a POSIX shell makes of `command`, after the program name.
    fn shell_words(command: &str) -> Vec<String> {
        let script = format!("set -- {command}; shift; printf '%s\\n' \"$@\"");
        let output = std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .output()
            .expect("sh is on every unix host");
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The user pastes the command into a shell, so a runtime folder with a space must stay 1 argument.
    #[test]
    fn the_terminal_command_keeps_each_argument_whole_in_a_shell() {
        let session = ProcessRef {
            pid: 4242,
            start: 7,
        };
        let command = super::terminal_join_command(
            Some(Path::new("/tmp/my gossip")),
            "gossip-id",
            Some("it's-me"),
            session,
        );
        assert_eq!(
            shell_words(&command),
            [
                "--runtime-base",
                "/tmp/my gossip",
                "join",
                "--nickname",
                "it's-me",
                "--session-pid",
                "4242",
                "--detach",
                "--password-stdin",
                "--",
                "gossip-id",
            ],
            "a split path joins another runtime folder: {command}"
        );
    }

    /// A command that asks the daemon to wait gets that wait on top of the slack, so a long fetch
    /// or a slow peer is not cut short, and every other command gets the slack alone.
    #[test]
    fn the_reply_limit_covers_the_wait_the_command_asks_for() {
        let tuning = super::DaemonTuning {
            directory_private: false,
            ping_window_secs: 1,
            longpoll_max_ms: 1000,
        };
        let mesh = habilis_network::protocol::MeshId::from("m");
        let slack = super::IPC_REPLY_SLACK;
        let call = IpcCommand::A2aCall {
            mesh: mesh.clone(),
            to: "worker".parse().expect("a valid nickname"),
            method: "GetTask".to_owned(),
            params: serde_json::Value::Null,
            timeout_secs: 300,
            file: None,
            file_name: None,
            file_mime: None,
        };
        assert_eq!(
            super::reply_limit(&tuning, &call),
            Duration::from_secs(300) + slack,
            "a peer call waits its own timeout"
        );
        let long = IpcCommand::Poll {
            mesh: mesh.clone(),
            read: PollRead::new(Some(0), true, false),
        };
        assert!(
            super::reply_limit(&tuning, &long) >= Duration::from_secs(60) + slack,
            "a long poll waits at least the default park of a daemon the CLI started"
        );
        assert_eq!(
            super::reply_limit(&tuning, &IpcCommand::Peers { mesh }),
            slack,
            "a command the daemon answers at once gets the slack"
        );
    }

    /// A server that runs as init, such as the entrypoint of a container, has no harness above it, and
    /// pid 1 names no session that a daemon can record.
    #[test]
    fn a_server_that_runs_as_init_names_no_session() {
        let init = ProcessRef { pid: 1, start: 7 };
        let error = super::viewer_for(init, None).expect_err("pid 1 is no agent session");
        assert!(
            error.message.contains("runs as init"),
            "the error says why no room can start: {}",
            error.message
        );
    }
}
