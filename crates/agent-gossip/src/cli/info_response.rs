use std::path::Path;
use std::time::Duration;

use futures_util::{StreamExt as _, stream};
use habilis_network::runtime::ipc;
use habilis_network::runtime::ipc::IpcError;

use crate::a2a::ipc_command::IpcCommand;

#[derive(serde::Deserialize)]
pub(super) struct InfoResponse {
    pub(super) gossip: String,
    pub(super) name: String,
    pub(super) nickname: String,
    pub(super) peer_count: usize,
    pub(super) pid: u32,
}

/// A live daemon answers `Info` in milliseconds. A daemon whose event loop spins still completes the connection
/// and never answers, and with no limit that one daemon hangs `leave`, `doctor` and a start with `--state-file` of every session
/// on the host.
pub(super) const PROBE_LIMIT: Duration = Duration::from_secs(2);

/// Probes that run at one time. In sequence, each mute daemon adds [`PROBE_LIMIT`] to the scan, and 4 of them
/// use up the whole time that `leave` waits for its own daemon. The cap keeps the open sockets below the default
/// file descriptor limit of 256, also on a host with thousands of stale socket files.
const PROBE_CONCURRENCY: usize = 32;

/// The daemon sockets of this machine, sorted by what a probe found. A denied
/// socket is a third answer: a live daemon can sit behind it, so it is not dead.
pub(super) struct Daemons {
    pub(super) live: Vec<InfoResponse>,
    pub(super) denied: Vec<DeniedSocket>,
}

/// A socket that the operating system refused to connect to.
#[derive(Clone)]
pub(super) struct DeniedSocket {
    pub(super) socket: String,
    pub(super) os_error: Option<i32>,
}

/// What one probe of a socket found. A socket that accepts and never answers is
/// not gone: its daemon can spin, and only the caller knows if that is fatal.
pub(super) enum Probe {
    Live(InfoResponse),
    Denied(DeniedSocket),
    Silent,
    Gone,
}

/// Ask every daemon socket on this machine to identify itself.
///
/// Best-effort by design: a stale socket left by a `SIGKILL`ed daemon simply
/// fails to answer and is skipped, which is exactly the case this is here to
/// tell apart from a live one.
pub(super) async fn live_daemons() -> Daemons {
    let base = crate::runtime_base();
    let paths = ipc::active_socket_paths(&base);
    let probes = stream::iter(paths).map(|path| async move { probe(&path).await });
    let answers: Vec<Probe> = probes.buffer_unordered(PROBE_CONCURRENCY).collect().await;
    let mut daemons = Daemons {
        live: Vec::new(),
        denied: Vec::new(),
    };
    for answer in answers {
        match answer {
            Probe::Live(info) => daemons.live.push(info),
            Probe::Denied(socket) => daemons.denied.push(socket),
            Probe::Silent | Probe::Gone => {}
        }
    }
    daemons
}

pub(super) async fn probe(path: &Path) -> Probe {
    // `Info` carries no mesh — the daemon answers with its own identity.
    let answer = tokio::time::timeout(PROBE_LIMIT, ipc::send_to_path(path, &IpcCommand::Info));
    match answer.await {
        Ok(Ok(response)) => serde_json::from_str(&response).map_or(Probe::Gone, Probe::Live),
        Ok(Err(IpcError::Denied(denied))) => Probe::Denied(DeniedSocket {
            socket: denied.socket,
            os_error: denied.os_error,
        }),
        Ok(Err(_)) => Probe::Gone,
        Err(_) => Probe::Silent,
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;
    use std::time::Duration;

    /// The socket of a daemon whose event loop spins: the kernel completes the connection from the listen
    /// queue, and no code ever reads the request.
    #[tokio::test(start_paused = true)]
    async fn a_daemon_that_accepts_and_never_answers_is_skipped() {
        let folder = std::path::PathBuf::from(format!("/tmp/ag-probe-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("the temp folder is writable");
        let path = folder.join("mute.ipc.sock");
        let _listener = UnixListener::bind(&path).expect("the socket path is free and short");

        let outcome = tokio::time::timeout(Duration::from_secs(3), super::probe(&path)).await;

        let _ = std::fs::remove_dir_all(&folder);
        assert!(
            outcome.is_ok_and(|probed| matches!(probed, super::Probe::Silent)),
            "the probe waited more than 3 s on a daemon that is mute, so `leave` is slow or hangs for every session on the host"
        );
    }

    /// A socket in a folder of mode 000 is refused by the operating system, and a
    /// daemon can be alive behind it. A root user reads such a folder, so the
    /// test ends there without a check.
    #[tokio::test]
    async fn a_socket_that_the_operating_system_denies_is_not_a_dead_daemon() {
        use std::os::unix::fs::PermissionsExt as _;
        let folder =
            std::path::PathBuf::from(format!("/tmp/ag-probe-denied-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("the temp folder is writable");
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o000))
            .expect("the temp folder can be closed");
        let blocked = std::fs::read_dir(&folder).is_err();
        let probed = super::probe(&folder.join("nick.ipc.sock")).await;
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700))
            .expect("the temp folder can be opened");
        std::fs::remove_dir(&folder).expect("the temp folder is empty");
        if !blocked {
            eprintln!("skipped: this user reads a folder of mode 000 (root), so nothing is denied");
            return;
        }
        assert!(
            matches!(&probed, super::Probe::Denied(denied) if denied.os_error == Some(13)),
            "a denied connect is read as a dead daemon, so `leave` deletes the state file of a live one"
        );
    }
}
