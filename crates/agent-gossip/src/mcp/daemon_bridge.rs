use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use habilis_network::protocol::{MeshId, Nickname};
use habilis_network::util::tuning::PING_WINDOW;
use habilis_network::util::{self, process};
use rmcp::model::ErrorData as McpError;
use tokio::process::Command;

use super::shell_word::{self, shell_word};
use super::{GossipSummary, LeaveResult, MeshRef, not_in_mesh_error};
use crate::a2a::ipc_command::IpcCommand;
use crate::a2a::ipc_frame;
use crate::a2a::tuning::{LONGPOLL_MAX_MS, SEND_BACKSTOP};
use crate::cli::info_response::{self, InfoResponse};
use crate::cli::owned_daemon::{self, OwnedDaemon};
use crate::cli::plug_bin::PlugBin;
use crate::cli::{password_flag, send, session, session_claim};
use crate::process_ref::{ProcessLife, ProcessRef};

#[derive(Debug, Clone)]
pub(crate) struct ResolvedDaemon {
    pub(crate) mesh: MeshId,
    pub(crate) name: String,
    pub(crate) nickname: Nickname,
    pub(crate) pubkey: Option<String>,
    pub(crate) peer_count: usize,
    pub(crate) state_file: PathBuf,
    /// The newer run of its member that replaced the daemon.
    pub(crate) superseded_by: Option<u64>,
}

impl ResolvedDaemon {
    /// The state file that the words of a take-back must name. A default path follows from the nickname.
    pub(crate) fn named_state_file(&self) -> Option<&Path> {
        let folder = util::mesh_runtime_dir(&crate::runtime_base(), self.mesh.as_str());
        let default = owned_daemon::default_state_file(&folder, self.nickname.as_str());
        (self.state_file != default).then_some(self.state_file.as_path())
    }
}

/// What a daemon may take beyond the wait of a command. Once that wait is over it answers in one
/// turn of its loop, so a reply this late means it stopped or wedged.
const IPC_REPLY_SLACK: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy)]
pub(crate) struct DaemonTuning {
    pub(crate) directory_private: bool,
    pub(crate) ping_window_secs: u64,
    pub(crate) longpoll_max_ms: u64,
}

/// A daemon of this session that answered `Info`, with the author key discovery read from its state
/// file.
struct SessionDaemon {
    info: InfoResponse,
    pubkey: Option<String>,
    state_file: PathBuf,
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
    /// The binary a daemon starts from, found once at startup: an upgrade deletes the versioned folder
    /// this server runs from, and the path that survives it (see [`PlugBin`]) is found only while that
    /// folder is there.
    program: Option<PathBuf>,
    /// Held across the check and the spawn of a create or a join, so 2 calls at once cannot both
    /// start a daemon in 1 gossip.
    membership: tokio::sync::Mutex<()>,
}

impl DaemonBridge {
    pub(crate) fn new(tuning: DaemonTuning) -> Self {
        let program = PlugBin::resolve()
            .map(|bin| PathBuf::from(bin.as_str()))
            .or_else(|_| std::env::current_exe())
            .ok();
        Self {
            tuning,
            program,
            membership: tokio::sync::Mutex::new(()),
        }
    }

    pub(crate) async fn lock_membership(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.membership.lock().await
    }

    /// The live daemon of this session. A session is in one room at a time.
    ///
    /// # Errors
    /// The daemon runs and does not answer `Info`: it still holds the session's room, so the agent must
    /// not hear that it is in none.
    async fn session_daemon(&self) -> Result<Option<SessionDaemon>, McpError> {
        let Some(daemon) = owned_daemons()?.into_iter().next() else {
            return Ok(None);
        };
        let in_room = info_response::live_daemons_in(&[daemon.gossip.as_str()]).await;
        // The probe asks every daemon of the room, of every session: the answer is this session's only when
        // it names the member of the record.
        let info = in_room.into_iter().find(|info| {
            info.pid == daemon.process.pid
                && info.nickname == daemon.nickname
                && info.gossip == daemon.gossip
        });
        // Read after the wait: the daemon can end meanwhile, and another one can take its pid.
        if daemon.process.life() == ProcessLife::Ended {
            return Ok(None);
        }
        let info = info.ok_or_else(|| unresponsive_error(&daemon))?;
        Ok(Some(SessionDaemon {
            info,
            pubkey: daemon.pubkey,
            state_file: daemon.state_file,
        }))
    }

    /// The room of this session as `list_gossips` shows it, if it is in one.
    pub(crate) async fn room(&self) -> Result<Option<GossipSummary>, McpError> {
        let daemon = self.session_daemon().await?;
        Ok(daemon.map(|daemon| {
            let info = daemon.info;
            GossipSummary {
                gossip: info.gossip,
                name: info.name,
                nickname: info.nickname,
                peer_count: info.peer_count,
                pid: info.pid,
                unread: info.unread,
                superseded_by: info.superseded_by,
            }
        }))
    }

    /// The room of this session, if it is in one, for a tool that acts in it or a join that reuses it.
    pub(crate) async fn live(&self) -> Result<Option<ResolvedDaemon>, McpError> {
        let Some(daemon) = self.session_daemon().await? else {
            return Ok(None);
        };
        refuse_other_version(&daemon.info)?;
        resolved_from_info(daemon).map(Some)
    }

    /// The room of this session, for a tool that acts in it.
    pub(crate) async fn resolve(&self) -> Result<ResolvedDaemon, McpError> {
        self.live().await?.ok_or_else(not_in_mesh_error)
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
        let exe = self.program.as_deref().ok_or_else(|| {
            McpError::internal_error("locate agent-gossip binary: no usable path", None)
        })?;
        let session = server_session()?;

        let mut command = Command::new(exe);
        if let Some(base) = crate::runtime_base::override_path() {
            command.arg("--runtime-base").arg(base);
        }
        command.arg(subcommand);
        command.args(options);
        if stdin_secret.is_some() {
            command.arg("--password-stdin");
        }
        // The session owns the daemon, so the room outlives a restart of this server and serves every
        // server of the session.
        command.arg("--session-pid").arg(session.pid.to_string());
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
            let framed = password_flag::stdin_frame(secret);
            stdin.write_all(framed.as_bytes()).await.map_err(|error| {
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

    /// Stop the room of this session. The targets come from the registry records, not from a probe: a
    /// daemon that does not answer `Info` still runs. It holds the membership lock, as a create or a
    /// join does, so a join at once cannot pick the daemon that this leave stops.
    pub(crate) async fn leave(&self) -> Result<LeaveResult, McpError> {
        let _membership = self.lock_membership().await;
        self.stop_owned().await
    }

    /// Stop each daemon of this session, for a caller that holds the membership lock.
    pub(crate) async fn stop_owned(&self) -> Result<LeaveResult, McpError> {
        let targets = match session::try_owned_daemons(server_session()?) {
            Ok(daemons) => daemons,
            Err(error) => {
                return Ok(LeaveResult::unconfirmed(format!(
                    "read the registry of daemons: {error}"
                )));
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
            if !stopped {
                unconfirmed.push(format!("{} (pid {})", daemon.gossip, daemon.process.pid));
            }
        }
        // As the CLI `leave` does: a daemon killed before this leave left its files behind.
        session::sweep_leftovers();
        if unconfirmed.is_empty() {
            return Ok(LeaveResult::left());
        }
        Ok(LeaveResult::unconfirmed(format!(
            "the daemon of gossip {} did not confirm its stop in {} s",
            unconfirmed.join(", "),
            session::LEAVE_CONFIRM_SECS
        )))
    }

    pub(crate) async fn send_ipc(
        &self,
        daemon: &ResolvedDaemon,
        command: &IpcCommand,
    ) -> Result<String, McpError> {
        send_ipc(&self.tuning, daemon, command).await
    }
}

/// Send `command` to `daemon` and wait for its reply, at most as long as the command may wait
/// plus [`IPC_REPLY_SLACK`]. A daemon that stops or wedges after `resolve` found it would else
/// hold the tool call, and the agent's turn, for ever.
pub(crate) async fn send_ipc(
    tuning: &DaemonTuning,
    daemon: &ResolvedDaemon,
    command: &IpcCommand,
) -> Result<String, McpError> {
    send_ipc_under(&crate::runtime_base(), tuning, daemon, command).await
}

/// [`send_ipc`] to a daemon whose socket is under `base`.
async fn send_ipc_under(
    base: &Path,
    tuning: &DaemonTuning,
    daemon: &ResolvedDaemon,
    command: &IpcCommand,
) -> Result<String, McpError> {
    let limit = reply_limit(tuning, command);
    // `live` judged the number of each resolved daemon.
    let sent = send::send_to_resolved(base, command, &daemon.nickname);
    match tokio::time::timeout(limit, sent).await {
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
        // The daemon answers these when the engine decides the send, at the latest at its backstop.
        IpcCommand::Msg { .. } | IpcCommand::A2aStatus { .. } | IpcCommand::A2aArtifact { .. } => {
            SEND_BACKSTOP
        }
        IpcCommand::Poll { .. }
        | IpcCommand::Ack { .. }
        | IpcCommand::WithdrawPull { .. }
        | IpcCommand::TaskList { .. }
        | IpcCommand::Ping { .. }
        | IpcCommand::Broadcast { .. }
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

/// What the join command for a terminal of the user names.
pub(crate) struct JoinCommand<'join> {
    pub(crate) gossip: &'join str,
    pub(crate) nickname: Option<&'join str>,
    pub(crate) state_file: Option<&'join str>,
}

/// The error of a `join_gossip` with no password into a protected room. It gives the command that
/// joins from a terminal of the user: it reads the password from stdin and starts the daemon for this
/// session, so the room is in `list_gossips` and the password never passes through the MCP client.
pub(crate) fn terminal_join_error(join: &JoinCommand<'_>) -> Result<McpError, McpError> {
    let command = terminal_join_command(shell_word::this_invocation(), join, server_session()?);
    Ok(McpError::invalid_params(
        format!(
            "this gossip is password-protected. The password must not pass through this chat: ask the user to run `{command}` in their own terminal, type the password (it does not show), and press Enter. The room is then in `list_gossips`."
        ),
        None,
    ))
}

/// `invocation` runs the binary of this server against its runtime base: the user's shell may have
/// neither on its `PATH` or in its environment.
fn terminal_join_command(
    invocation: Vec<String>,
    join: &JoinCommand<'_>,
    session: ProcessRef,
) -> String {
    let JoinCommand {
        gossip,
        nickname,
        state_file,
    } = *join;
    let mut command = invocation;
    command.push("join".to_owned());
    if let Some(nickname) = nickname {
        command.push("--nickname".to_owned());
        command.push(nickname.to_owned());
    }
    if let Some(state_file) = state_file {
        command.push("--state-file".to_owned());
        command.push(state_file.to_owned());
    }
    command.push("--session-pid".to_owned());
    command.push(session.pid.to_string());
    command.push("--detach".to_owned());
    command.push("--password-stdin".to_owned());
    command.push("--".to_owned());
    command.push(gossip.to_owned());
    let quoted: Vec<String> = command.iter().map(|word| shell_word(word)).collect();
    quoted.join(" ")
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

/// The refusal of a create or a join, if this server's session is already in a room: the check the
/// daemon makes under its claim, made before a launch so the error carries no launcher text.
pub(crate) fn session_refusal() -> Result<Option<String>, McpError> {
    Ok(session_claim::refusal(server_session()?))
}

/// The agent session of this server, whose room the server serves.
fn server_session() -> Result<ProcessRef, McpError> {
    let server = ProcessRef::live(std::process::id()).ok_or_else(|| {
        McpError::internal_error("read the start time of this MCP server".to_owned(), None)
    })?;
    let parent = process::parent_of(server.pid)
        .filter(|pid| *pid > 1)
        .and_then(ProcessRef::live);
    session_for(server, parent)
}

/// The session is the harness that runs this server: its `parent`. A parent that is init, or unknown,
/// names no harness, so the server is its own session and its room ends with it.
fn session_for(server: ProcessRef, parent: Option<ProcessRef>) -> Result<ProcessRef, McpError> {
    match parent {
        Some(parent) => Ok(parent),
        // A daemon refuses pid 1 as its session, so no room could start.
        None if server.pid <= 1 => Err(McpError::internal_error(
            "this MCP server runs as init (pid 1), so it names no agent session that a room can belong to: run it under an agent harness".to_owned(),
            None,
        )),
        None => Ok(server),
    }
}

/// The daemons of this server's session. A runtime base the engine refuses is an error, not an empty
/// list: the agent must hear why, and not that it is in no gossip.
fn owned_daemons() -> Result<Vec<OwnedDaemon>, McpError> {
    session::owned_daemons(server_session()?).map_err(|error| {
        McpError::internal_error(format!("The runtime base cannot be trusted: {error}"), None)
    })
}

fn unresponsive_error(daemon: &OwnedDaemon) -> McpError {
    McpError::internal_error(
        format!(
            "this session is in gossip {} as `{}`, but its daemon (pid {}) does not answer: call again in a few seconds. If it stays so, call leave_gossip, and if that does not confirm the stop, tell the user to end that process",
            daemon.gossip, daemon.nickname, daemon.process.pid
        ),
        None,
    )
}

/// A daemon of another version refuses each request, or reads it with other rules.
fn refuse_other_version(info: &InfoResponse) -> Result<(), McpError> {
    ipc_frame::refusal_to_use(info.ipc).map_or(Ok(()), |refusal| {
        Err(McpError::internal_error(refusal, None))
    })
}

fn resolved_from_info(daemon: SessionDaemon) -> Result<ResolvedDaemon, McpError> {
    let SessionDaemon {
        info,
        pubkey,
        state_file,
    } = daemon;
    let mesh: MeshId = info.gossip.parse().map_err(|error| {
        McpError::internal_error(format!("invalid daemon gossip id: {error}"), None)
    })?;
    let nickname = Nickname::try_new(&info.nickname).map_err(|error| {
        McpError::internal_error(format!("invalid daemon nickname: {error}"), None)
    })?;
    Ok(ResolvedDaemon {
        mesh,
        name: info.name,
        nickname,
        pubkey,
        peer_count: info.peer_count,
        state_file,
        superseded_by: info.superseded_by,
    })
}

/// The words of a launcher error that the agent's own arguments caused, so it can fix the call.
const CALLER_MISTAKES: [&str; 5] = ["password", "already in", "invalid", "advertise", "invite"];

fn classify_spawn_error(detail: &str) -> McpError {
    let lower = detail.to_ascii_lowercase();
    if CALLER_MISTAKES.iter().any(|word| lower.contains(word)) {
        McpError::invalid_params(detail.to_owned(), None)
    } else {
        McpError::internal_error(detail.to_owned(), None)
    }
}

#[cfg(test)]
mod tests {
    fn info_of(ipc: Option<u64>) -> InfoResponse {
        InfoResponse {
            gossip: "test".to_owned(),
            name: "name".to_owned(),
            nickname: "nickname".to_owned(),
            peer_count: 1,
            pid: 1,
            unread: 0,
            superseded_by: None,
            ipc,
        }
    }

    fn refusal_of(ipc: Option<u64>) -> Option<String> {
        super::refuse_other_version(&info_of(ipc))
            .err()
            .map(|error| error.message.into_owned())
    }

    #[test]
    fn a_daemon_with_no_ipc_number_is_not_used() {
        assert_eq!(
            refusal_of(None).as_deref(),
            Some(
                "the daemon of this gossip is from another version of agent-gossip: leave the gossip, then join it again, and restart the session of your agent"
            ),
            "a daemon that names no number is one of another version"
        );
    }

    #[test]
    fn a_daemon_with_another_ipc_number_is_not_used() {
        let other = u64::from(IPC_VERSION) + 1;
        let expected = format!(
            "the daemon of this gossip is from another version of agent-gossip (the daemon has IPC {other}, this program has IPC {IPC_VERSION}): leave the gossip, then join it again, and restart the session of your agent"
        );

        assert_eq!(
            refusal_of(Some(other)),
            Some(expected),
            "the line names both numbers"
        );
        assert_eq!(
            refusal_of(Some(u64::from(IPC_VERSION))),
            None,
            "a daemon of our own number is used"
        );
    }

    use std::fs::DirBuilder;
    use std::os::unix::fs::DirBuilderExt;
    use std::time::Duration;

    use habilis_network::protocol::{MeshId, MessageBody, Nickname};
    use habilis_network::util::mesh_runtime_dir;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    use super::{InfoResponse, JoinCommand, ResolvedDaemon};
    use crate::a2a::after::After;
    use crate::a2a::ipc_command::IpcCommand;
    use crate::a2a::ipc_frame::IPC_VERSION;
    use crate::a2a::poll_read::PollRead;
    use crate::a2a::tuning::SEND_BACKSTOP;
    use crate::a2a::{TaskId, TaskState, Waiting, WorkerLeg};
    use crate::process_ref::ProcessRef;

    /// The words that a POSIX shell makes of `command`.
    fn shell_words(command: &str) -> Vec<String> {
        let script = format!("set -- {command}; printf '%s\\n' \"$@\"");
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

    /// The user pastes the command into a shell, so the path of the binary or of a runtime folder with
    /// a space must stay 1 argument.
    #[test]
    fn the_terminal_command_keeps_each_argument_whole_in_a_shell() {
        let session = ProcessRef {
            pid: 4242,
            start: 7,
        };
        let invocation = [
            "/Applications/My Claude/agent-gossip",
            "--runtime-base",
            "/tmp/my gossip",
        ];
        let command = super::terminal_join_command(
            invocation.map(str::to_owned).to_vec(),
            &JoinCommand {
                gossip: "gossip-id",
                nickname: Some("it's-me"),
                state_file: Some("/tmp/my state/me.state.json"),
            },
            session,
        );
        assert_eq!(
            shell_words(&command),
            [
                "/Applications/My Claude/agent-gossip",
                "--runtime-base",
                "/tmp/my gossip",
                "join",
                "--nickname",
                "it's-me",
                "--state-file",
                "/tmp/my state/me.state.json",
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
        let mesh = MeshId::from("m");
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
            read: PollRead::new(Some(After::Start), true, false),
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

    /// The commands that the daemon answers when the engine decides their send.
    fn directed_sends(mesh: &MeshId) -> [IpcCommand; 3] {
        let task_id = TaskId::from("550e8400-e29b-41d4-a716-446655440000");
        let leg = WorkerLeg::parse(
            TaskState::InputRequired,
            Some("which port?".into()),
            None,
            Waiting::Nobody,
        )
        .expect("a question parses");
        [
            IpcCommand::Msg {
                mesh: mesh.clone(),
                to: "calm-reef".parse().expect("a valid nickname"),
                body: MessageBody::from("hello"),
            },
            IpcCommand::A2aStatus {
                mesh: mesh.clone(),
                task_id: task_id.clone(),
                leg,
            },
            IpcCommand::A2aArtifact {
                mesh: mesh.clone(),
                task_id,
                text: "done".to_owned(),
                file: None,
                file_name: None,
                file_mime: None,
            },
        ]
    }

    #[test]
    fn the_reply_limit_of_a_directed_send_outlasts_the_daemon() {
        let tuning = super::DaemonTuning {
            directory_private: false,
            ping_window_secs: 1,
            longpoll_max_ms: 1000,
        };
        for command in directed_sends(&MeshId::from("m")) {
            assert!(
                super::reply_limit(&tuning, &command) > SEND_BACKSTOP,
                "the server gives up before the daemon does: {command:?}"
            );
        }
    }

    /// The daemon answers a directed send when the engine decides it, which can be long after the
    /// slack of a command that it answers at once.
    #[tokio::test(start_paused = true)]
    async fn a_verdict_that_comes_after_the_slack_reaches_the_caller() {
        let base = std::env::temp_dir().join(format!("ag-reply-{}", std::process::id()));
        let mesh = MeshId::from("m");
        let nickname: Nickname = "swift-cedar".parse().expect("a valid nickname");
        let folder = mesh_runtime_dir(&base, mesh.as_str());
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&folder)
            .expect("the temp folder is writable");
        let socket = folder.join(format!("{nickname}.ipc.sock"));
        let listener = UnixListener::bind(&socket).expect("the socket path is free and short");
        let daemon_stand_in = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("the bridge connects");
            let mut stream = BufReader::new(stream);
            let mut request = String::new();
            stream
                .read_line(&mut request)
                .await
                .expect("the bridge ends each command with a newline");
            tokio::time::sleep(super::IPC_REPLY_SLACK + Duration::from_secs(1)).await;
            let verdict = b"{\"ok\":true}\n";
            stream.get_mut().write_all(verdict).await.ok();
        });
        let daemon = ResolvedDaemon {
            mesh: mesh.clone(),
            name: "room".to_owned(),
            nickname,
            pubkey: None,
            peer_count: 1,
            state_file: base.join("state.json"),
            superseded_by: None,
        };
        let tuning = super::DaemonTuning {
            directory_private: false,
            ping_window_secs: 1,
            longpoll_max_ms: 1000,
        };
        let [message, ..] = directed_sends(&mesh);

        let reply = super::send_ipc_under(&base, &tuning, &daemon, &message).await;

        daemon_stand_in.abort();
        let _ = std::fs::remove_dir_all(&base);
        assert!(
            reply
                .as_ref()
                .is_ok_and(|reply| reply.contains("\"ok\":true")),
            "the caller lost the verdict of the daemon: {reply:?}"
        );
    }

    /// A server that runs as init, such as the entrypoint of a container, has no harness above it, and
    /// pid 1 names no session that a daemon can record.
    #[test]
    fn a_server_that_runs_as_init_names_no_session() {
        let init = ProcessRef { pid: 1, start: 7 };
        let error = super::session_for(init, None).expect_err("pid 1 is no agent session");
        assert!(
            error.message.contains("runs as init"),
            "the error says why no room can start: {}",
            error.message
        );
    }
}
