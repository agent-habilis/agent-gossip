use std::path::Path;
use std::time::Duration;

use futures_util::{StreamExt as _, future, stream};
use habilis_network::runtime::ipc;

use crate::a2a::ipc_command::IpcCommand;

#[derive(serde::Deserialize)]
pub(crate) struct InfoResponse {
    pub(crate) gossip: String,
    pub(crate) name: String,
    pub(crate) nickname: String,
    pub(crate) peer_count: usize,
    pub(crate) pid: u32,
    /// Waking events no foreground read has served.
    pub(crate) unread: usize,
    /// Whether the daemon knows the `take` read. A session keeps its daemon across an update of the
    /// binary, so the reader can be newer than the daemon, and an older daemon sends no such field.
    #[serde(default)]
    pub(crate) take: bool,
    /// The newer run of its member that replaced the daemon.
    #[serde(default)]
    pub(crate) superseded_by: Option<u64>,
}

/// A live daemon answers `Info` in milliseconds. A daemon whose event loop spins still completes the connection
/// and never answers, and with no limit that one daemon hangs `doctor` on the host.
const PROBE_LIMIT: Duration = Duration::from_secs(2);

/// Probes that run at one time. In sequence, each mute daemon adds [`PROBE_LIMIT`] to the scan that `doctor`
/// waits for. The cap keeps the open sockets below the default
/// file descriptor limit of 256, also on a host with thousands of stale socket files.
const PROBE_CONCURRENCY: usize = 32;

/// Ask every daemon socket on this machine to identify itself.
///
/// Best-effort by design: a stale socket left by a `SIGKILL`ed daemon simply
/// fails to answer and is skipped, which is exactly the case this is here to
/// tell apart from a live one.
pub(crate) async fn live_daemons() -> Vec<InfoResponse> {
    probe_all(ipc::active_socket_paths(&crate::runtime_base())).await
}

/// Like [`live_daemons`], asking only the sockets in the folders of these
/// rooms, so a mute daemon of an unrelated room never slows the caller.
pub(crate) async fn live_daemons_in(gossips: &[&str]) -> Vec<InfoResponse> {
    let folders: Vec<String> = gossips
        .iter()
        .map(|gossip| crate::mesh_prefix(gossip))
        .collect();
    let base = crate::runtime_base();
    let paths = ipc::active_socket_paths(&base).filter(|path| in_folders(path, &folders));
    probe_all(paths).await
}

/// Whether the socket at `path` sits in one of these room folders.
fn in_folders(path: &Path, folders: &[String]) -> bool {
    let folder = path.parent().and_then(Path::file_name);
    folder.is_some_and(|folder| folders.iter().any(|wanted| folder == wanted.as_str()))
}

async fn probe_all(paths: impl Iterator<Item = std::path::PathBuf>) -> Vec<InfoResponse> {
    let probes = stream::iter(paths).map(|path| async move { probe(&path).await });
    let answers = probes.buffer_unordered(PROBE_CONCURRENCY);
    answers.filter_map(future::ready).collect().await
}

async fn probe(path: &Path) -> Option<InfoResponse> {
    // `Info` carries no mesh — the daemon answers with its own identity.
    let answer = tokio::time::timeout(PROBE_LIMIT, ipc::send_to_path(path, &IpcCommand::Info));
    let response = answer.await.ok()?.ok()?;
    serde_json::from_str(&response).ok()
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;
    use std::time::Duration;

    use super::InfoResponse;

    /// The answer that a daemon of 0.20.6 writes: it has no `take` field.
    #[test]
    fn an_answer_with_no_take_field_is_a_daemon_that_does_not_know_it() {
        let answer = r#"{"ok":true,"gossip":"g","name":"n","nickname":"me","peer_count":1,"pid":7,"unread":0}"#;
        let info: InfoResponse = serde_json::from_str(answer).expect("the answer of 0.20.6 parses");
        assert!(!info.take, "no field means that the daemon refuses a take");
    }

    /// The socket of a daemon whose event loop spins: the kernel completes the connection from the listen
    /// queue, and no code ever reads the request.
    #[tokio::test(start_paused = true)]
    async fn a_daemon_that_accepts_and_never_answers_is_skipped() {
        let folder = std::env::temp_dir().join(format!("ag-probe-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("the temp folder is writable");
        let path = folder.join("mute.ipc.sock");
        let _listener = UnixListener::bind(&path).expect("the socket path is free and short");

        let outcome = tokio::time::timeout(Duration::from_secs(3), super::probe(&path)).await;

        let _ = std::fs::remove_dir_all(&folder);
        assert!(
            outcome.is_ok_and(|info| info.is_none()),
            "the probe waited more than 3 s on a daemon that is mute, so `doctor` is slow or hangs on this host"
        );
    }
}
