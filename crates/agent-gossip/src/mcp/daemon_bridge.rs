use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;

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

    /// Keep 1 daemon per gossip after a join whose gossip id was not known before it ran (an
    /// invite). If the session was already in that gossip, stop the new daemon, then answer the old
    /// membership, or refuse a different nickname the way a join by id does. Both daemons are found
    /// through their state files, not a live probe: a probe that misses either would leave 2 daemons
    /// in 1 gossip.
    pub(crate) async fn keep_first_membership(
        &self,
        joined: MeshRef,
        new_daemon: ProcessRef,
        wanted_nickname: Option<&str>,
    ) -> Result<MeshRef, McpError> {
        let gossip = joined.gossip.to_string();
        let first: Option<state_file::SessionIdentity> = owned_daemons()
            .into_iter()
            .find(|daemon| daemon.process != new_daemon && daemon.gossip == gossip)
            .map(|daemon| state_file::read_identity(&daemon.state_file));
        let Some(first) = first else {
            return Ok(joined);
        };
        let first_nickname = first.nickname.clone().unwrap_or_default();
        if !session::stop_daemon(&gossip, joined.nickname.as_str(), new_daemon).await {
            return Err(McpError::internal_error(
                format!(
                    "already in gossip {gossip} as `{first_nickname}`, and the second daemon (pid {}) did not confirm its stop in {} s",
                    new_daemon.pid,
                    session::LEAVE_CONFIRM_SECS
                ),
                None,
            ));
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
    /// registry records, not from a probe: a daemon that does not answer `Info` still runs.
    pub(crate) async fn leave(&self, gossip: Option<&str>) -> Result<LeaveResult, McpError> {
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
        for daemon in targets {
            let confirmed =
                session::stop_daemon(&daemon.gossip, &daemon.nickname, daemon.process).await;
            // An unconfirmed stop keeps the cursor: the daemon can still run, and a second leave or a
            // fetch picks up from it.
            if !confirmed {
                return Ok(LeaveResult::unconfirmed(format!(
                    "the daemon of gossip {} (pid {}) did not confirm its stop in {} s",
                    daemon.gossip,
                    daemon.process.pid,
                    session::LEAVE_CONFIRM_SECS
                )));
            }
            DaemonCursor::of_process(daemon.process).remove();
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
