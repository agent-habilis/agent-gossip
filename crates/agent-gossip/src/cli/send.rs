use std::path::Path;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use habilis_network::protocol::{MeshId, Nickname};
use habilis_network::runtime::ipc::{Addressed, IpcError};
use habilis_network::runtime::{Departure, ipc};
use habilis_network::util::tuning::PING_WINDOW;
use serde::Serialize;

use super::daemon_probe::{Asked, DaemonProbe, PROBE_LIMIT, RunningDaemon};
use super::session;
use crate::a2a::ipc_command::IpcCommand;
use crate::a2a::ipc_frame::{self, Numbered};
use crate::a2a::tuning::{self, LONGPOLL_MAX_MS, SEND_BACKSTOP};

/// What a daemon may take beyond the wait of a command. Once that wait is over it answers in one
/// turn of its loop, so a reply this late means it stopped or wedged.
pub(crate) const IPC_REPLY_SLACK: Duration = Duration::from_secs(30);

/// Send `command` to the daemon of `nickname`, after a read of the number of that daemon. A refusal comes
/// in the form of a reply of the daemon, so a caller shows it as it shows each refusal.
pub(crate) async fn send(command: &IpcCommand, nickname: &Nickname) -> Result<String> {
    send_under(&crate::runtime_base(), command, nickname).await
}

/// [`send`] to a daemon whose socket is under `base`. The daemon answers `info` before it gets the
/// command, so a daemon that does not answer gets no command.
async fn send_under(base: &Path, command: &IpcCommand, nickname: &Nickname) -> Result<String> {
    if let Some(mesh) = command.mesh_id() {
        let info = InfoAt {
            command: IpcCommand::Info,
            mesh,
        };
        let key = (
            crate::mesh_prefix(mesh.as_ref()),
            nickname.as_str().to_owned(),
        );
        let before = session::running_daemons(base).remove(&key);
        // Read after the question ended: a daemon writes why it departs before it stops to answer.
        let record = || {
            let after = session::running_daemons(base).remove(&key);
            RunningDaemon::of_the_run_asked(before.as_ref(), after)
        };
        let asked = Asked::of(ipc::send(base, &info, nickname)).await;
        match DaemonProbe::of(asked, record, ipc::daemon_answers(base, mesh, nickname)).await {
            DaemonProbe::Answers(reply) => {
                if let Some(refusal) = refusal_of(&reply) {
                    return Ok(ipc::json_error(&refusal));
                }
            }
            DaemonProbe::Mute(daemon) => bail!(mute_text(mesh, nickname, daemon.as_ref())),
            DaemonProbe::Departs(_, departure) => bail!(departs_text(mesh, nickname, departure)),
            DaemonProbe::Gone(Some(error)) => return Err(cli_error(error, nickname)),
            DaemonProbe::Gone(None) => {}
        }
    }
    let limit = reply_limit(command, tuning::longpoll_max_ms(), 0);
    let sent = send_to_resolved(base, command, nickname);
    tokio::time::timeout(limit, sent)
        .await
        .map_err(|_elapsed| {
            anyhow!(
                "the daemon of `{nickname}` did not answer in {} s. It can still run the command.",
                limit.as_secs()
            )
        })?
}

fn mute_text(mesh: &MeshId, nickname: &Nickname, daemon: Option<&RunningDaemon>) -> String {
    let pid = daemon.map_or_else(String::new, |daemon| format!(" (pid {})", daemon.pid));
    format!(
        "the daemon of gossip {mesh} as `{nickname}`{pid} does not answer (no reply in {} s), so the \
         command was not sent. Try again in a few seconds. If it stays so, end that process.",
        PROBE_LIMIT.as_secs()
    )
}

fn departs_text(mesh: &MeshId, nickname: &Nickname, departure: Departure) -> String {
    let next = match departure {
        Departure::Ends => "leaves it, so the command was not sent. Join again.",
        Departure::Retires => {
            "leaves it for a newer session of this member, so the command was not sent. Try again in a \
             few seconds."
        }
    };
    format!("gossip {mesh}: the daemon of `{nickname}` {next}")
}

/// How long the reply to `command` may take: the wait the command asks the daemon for, plus the slack.
/// The daemon may have been started with the default waits, so the longer of the given wait and the
/// default counts.
pub(crate) fn reply_limit(
    command: &IpcCommand,
    longpoll_max_ms: u64,
    ping_window_secs: u64,
) -> Duration {
    let waits = match command {
        IpcCommand::Poll { read, .. } if read.is_long() => {
            Duration::from_millis(longpoll_max_ms.max(LONGPOLL_MAX_MS))
        }
        IpcCommand::Ping { wait: true, .. } => {
            Duration::from_secs(ping_window_secs).max(PING_WINDOW)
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

/// [`send`] to a daemon under `base` whose number the caller judged when it resolved the daemon.
pub(crate) async fn send_to_resolved(
    base: &Path,
    command: &IpcCommand,
    nickname: &Nickname,
) -> Result<String> {
    request(base, &Numbered::new(command), nickname).await
}

/// `info` at the socket of 1 room: [`IpcCommand::Info`] names no room, so it has no socket of its own.
#[derive(Serialize)]
struct InfoAt<'mesh> {
    #[serde(flatten)]
    command: IpcCommand,
    #[serde(skip)]
    mesh: &'mesh MeshId,
}

impl Addressed for InfoAt<'_> {
    fn mesh_id(&self) -> Option<&MeshId> {
        Some(self.mesh)
    }
}

/// What the answer to `info` says against the daemon. A reply that is no `info` answer is not judged: the
/// request of the command reads it again.
fn refusal_of(reply: &str) -> Option<String> {
    let info: serde_json::Value = serde_json::from_str(reply).ok()?;
    if info.get("ok")?.as_bool() != Some(true) {
        return None;
    }
    ipc_frame::refusal_to_use(info.get("ipc").and_then(serde_json::Value::as_u64))
}

/// [`habilis_network::runtime::ipc::send`] with this CLI's remedy appended.
///
/// The engine reports only the fact ([`IpcError::NoDaemon`]) — it has no commands to name
/// — so the "start one with …" half is composed here, beside the commands it
/// names. Rebuilt into a single message rather than an `anyhow` context layer:
/// context prepends, which would invert the fact-then-remedy order the operator
/// reads (and that `--output json`'s stderr contract pins).
async fn request<Command: Serialize + Addressed>(
    base: &Path,
    command: &Command,
    nickname: &Nickname,
) -> Result<String> {
    ipc::send(base, command, nickname)
        .await
        .map_err(|error| cli_error(error, nickname))
}

fn cli_error(error: IpcError, nickname: &Nickname) -> anyhow::Error {
    let IpcError::NoDaemon(no_daemon) = error else {
        return anyhow::Error::from(error);
    };
    anyhow!(
        "{no_daemon} Start one with `agent-gossip create` or \
         `agent-gossip join {{hash}} --nickname {nickname}`."
    )
}

#[cfg(test)]
mod tests {
    use std::fs::DirBuilder;
    use std::os::unix;
    use std::os::unix::fs::DirBuilderExt as _;

    use habilis_network::protocol::{MeshId, Nickname};
    use habilis_network::runtime::daemon_lock_path;
    use habilis_network::util::mesh_runtime_dir;
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    use tokio::net::UnixListener;

    use crate::a2a::ipc_command::IpcCommand;
    use crate::a2a::ipc_frame::IPC_VERSION;
    use crate::cli::daemon_probe;

    /// A daemon can stop between its answer to `info` and the command. The caller must not wait for ever.
    #[tokio::test(start_paused = true)]
    async fn a_command_that_gets_no_reply_ends_at_its_reply_limit() {
        let base = std::env::temp_dir().join(format!("ag-limit-{}", std::process::id()));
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
            let (stream, _) = listener.accept().await.expect("the client asks `info`");
            let mut stream = BufReader::new(stream);
            let mut request = String::new();
            stream
                .read_line(&mut request)
                .await
                .expect("the client ends each command with a newline");
            let info = format!("{{\"ok\":true,\"ipc\":{IPC_VERSION}}}\n");
            stream.get_mut().write_all(info.as_bytes()).await.ok();
            let (_unanswered, _) = listener
                .accept()
                .await
                .expect("the client sends the command");
            std::future::pending::<()>().await;
        });

        let command = IpcCommand::Peers { mesh };
        let sent = super::send_under(&base, &command, &nickname);
        let outcome = tokio::time::timeout(super::IPC_REPLY_SLACK * 2, sent).await;

        daemon_stand_in.abort();
        let _ = std::fs::remove_dir_all(&base);
        let error = outcome
            .expect("the reply limit passes on the paused clock before the limit of this test")
            .expect_err("the stand-in sends nothing for the command");
        assert!(
            error.to_string().contains("did not answer in 30 s"),
            "{error}"
        );
    }

    /// A daemon that stops answers `info` with a refusal of the engine, or closes with no line. Neither one
    /// names a version, so the command must not read "from another version".
    #[test]
    fn only_an_info_answer_is_judged() {
        for reply in [r#"{"ok":false,"error":"server channel closed"}"#, ""] {
            assert_eq!(super::refusal_of(reply), None, "{reply}");
        }
    }

    #[test]
    fn an_info_answer_with_no_pid_is_judged() {
        let reply = r#"{"ok":true,"gossip":"g","name":"n","nickname":"x","peer_count":1}"#;

        assert!(super::refusal_of(reply).is_some(), "{reply}");
    }

    /// A daemon can end while it has the question, and a new run of its nickname can take the record. The
    /// failed question was not one to the new run.
    #[tokio::test(start_paused = true)]
    async fn a_run_that_was_not_asked_gets_no_mute_line() {
        let base = std::env::temp_dir().join(format!("ag-over-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mesh = MeshId::from(
            "3HUwLw2tgo15FvgqRBckue6iTFfSwuAXidiQuA6vrpoYZpSug11nR6g5rzaEsLjyLnD2wctm",
        );
        let nickname: Nickname = "swift-cedar".parse().expect("a valid nickname");
        let folder = mesh_runtime_dir(&base, mesh.as_str());
        let mut private = DirBuilder::new();
        private.recursive(true).mode(0o700);
        private
            .create(&folder)
            .expect("the temp folder is writable");
        private
            .create(base.join("locks"))
            .expect("the temp folder is writable");
        let socket = folder.join(format!("{nickname}.ipc.sock"));
        let listener = UnixListener::bind(&socket).expect("the socket path is free and short");
        let lock = daemon_lock_path(&base, &mesh, &nickname);
        let record = |pid: u32| {
            daemon_probe::write_record(&lock, pid, mesh.as_str(), nickname.as_str());
        };
        record(std::process::id());
        // another live process than this one, so its record is one of another run
        let next_pid = unix::process::parent_id();
        let takes_over = async {
            let (stream, _) = listener.accept().await.expect("the client asks `info`");
            let mut stream = BufReader::new(stream);
            let mut request = String::new();
            stream
                .read_line(&mut request)
                .await
                .expect("the client ends each command with a newline");
            record(next_pid);
            // A shutdown ends the question also when a child of another test holds the socket.
            stream.shutdown().await.expect("the client still waits");
            drop(listener);
        };

        let command = IpcCommand::Peers { mesh: mesh.clone() };
        let sent = super::send_under(&base, &command, &nickname);
        let (outcome, ()) = tokio::join!(
            sent,
            daemon_probe::within_real_time("the client did not ask `info` in 10 s", takes_over)
        );

        let _ = std::fs::remove_dir_all(&base);
        let said = outcome.unwrap_or_else(|error| error.to_string());
        assert!(!said.contains("does not answer"), "{said}");
    }
}
