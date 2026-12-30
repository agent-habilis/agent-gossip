use std::collections::HashMap;
use std::path::{Path, PathBuf};

use futures_util::{StreamExt as _, stream};
use habilis_network::runtime::{Departure, ipc};

use super::daemon_probe::{Asked, DaemonProbe, RunningDaemon, socket_served};
use super::session;
use crate::a2a::ipc_command::IpcCommand;

#[derive(serde::Deserialize, serde::Serialize)]
pub(crate) struct InfoResponse {
    pub(crate) gossip: String,
    pub(crate) name: String,
    pub(crate) nickname: String,
    pub(crate) peer_count: usize,
    pub(crate) pid: u32,
    /// Waking events no foreground read has served.
    pub(crate) unread: usize,
    /// The newer run of its member that replaced the daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) superseded_by: Option<u64>,
    /// The IPC number of the daemon. With none or with another one, no client uses the daemon.
    #[serde(default)]
    pub(crate) ipc: Option<u64>,
}

/// Probes that run at one time. In sequence, each mute daemon adds
/// [`PROBE_LIMIT`](super::daemon_probe::PROBE_LIMIT) to the scan that `doctor`
/// waits for. The cap keeps the open sockets below the default
/// file descriptor limit of 256, also on a host with thousands of stale socket files.
const PROBE_CONCURRENCY: usize = 32;

/// The daemons behind the sockets of this machine. A stale socket left by a `SIGKILL`ed daemon is in
/// no list.
#[derive(Default)]
pub(crate) struct Scan {
    pub(crate) live: Vec<InfoResponse>,
    pub(crate) mute: Vec<SilentSocket>,
    pub(crate) departing: Vec<(SilentSocket, Departure)>,
}

/// The socket of a daemon that is there and sent no reply.
pub(crate) struct SilentSocket {
    pub(crate) path: PathBuf,
    pub(crate) daemon: Option<RunningDaemon>,
}

/// Ask every daemon socket on this machine to identify itself.
pub(crate) async fn scan_daemons() -> Scan {
    let base = crate::runtime_base();
    probe_all(&base, ipc::active_socket_paths(&base)).await
}

/// The daemons that answer, asking only the sockets in the folders of these
/// rooms, so a mute daemon of an unrelated room never slows the caller.
pub(crate) async fn live_daemons_in(gossips: &[&str]) -> Vec<InfoResponse> {
    let folders: Vec<String> = gossips
        .iter()
        .map(|gossip| crate::mesh_prefix(gossip))
        .collect();
    let base = crate::runtime_base();
    let paths = ipc::active_socket_paths(&base).filter(|path| in_folders(path, &folders));
    probe_all(&base, paths).await.live
}

/// Whether the socket at `path` sits in one of these room folders.
fn in_folders(path: &Path, folders: &[String]) -> bool {
    let folder = path.parent().and_then(Path::file_name);
    folder.is_some_and(|folder| folders.iter().any(|wanted| folder == wanted.as_str()))
}

async fn probe_all(base: &Path, paths: impl Iterator<Item = PathBuf>) -> Scan {
    // The runs that hold a record before the first question.
    let before = &session::running_daemons(base);
    let questions = stream::iter(paths).map(|path| async move {
        // `Info` carries no mesh — the daemon answers with its own identity.
        let asked = Asked::of(ipc::send_to_path(&path, &IpcCommand::Info)).await;
        // Read after the question ended: a daemon writes why it departs before it stops to answer.
        let record = || {
            let after = recorded(&session::running_daemons(base), &path);
            RunningDaemon::of_the_run_asked(recorded(before, &path).as_ref(), after)
        };
        let probe = DaemonProbe::of(asked, record, socket_served(&path)).await;
        (probe, path)
    });
    let ended: Vec<(DaemonProbe, PathBuf)> = questions
        .buffer_unordered(PROBE_CONCURRENCY)
        .collect()
        .await;
    let mut scan = Scan::default();
    for (probe, path) in ended {
        match probe {
            DaemonProbe::Answers(reply) => scan.live.extend(serde_json::from_str(&reply).ok()),
            DaemonProbe::Mute(daemon) => scan.mute.push(SilentSocket { path, daemon }),
            DaemonProbe::Departs(daemon, departure) => {
                let daemon = Some(daemon);
                scan.departing
                    .push((SilentSocket { path, daemon }, departure));
            }
            DaemonProbe::Gone(_) => {}
        }
    }
    scan
}

/// The gossip folder and the nickname of the socket at `path`.
pub(crate) fn names_of(path: &Path) -> Option<(&str, &str)> {
    let folder = path.parent()?.file_name()?.to_str()?;
    let nickname = path.file_name()?.to_str()?.strip_suffix(".ipc.sock")?;
    Some((folder, nickname))
}

/// The record of the daemon that serves the socket at `path`.
fn recorded(
    running: &HashMap<(String, String), RunningDaemon>,
    path: &Path,
) -> Option<RunningDaemon> {
    let (folder, nickname) = names_of(path)?;
    running
        .get(&(folder.to_owned(), nickname.to_owned()))
        .cloned()
}

#[cfg(test)]
mod tests {
    use std::fs::{DirBuilder, OpenOptions};
    use std::io::Write as _;
    use std::os::unix;
    use std::os::unix::fs::DirBuilderExt as _;
    use std::os::unix::net::UnixListener;
    use std::time::Duration;

    use habilis_network::util::process_start::ProcessStart;
    use habilis_network::util::{awake_clock, process};
    use tokio::io::AsyncWriteExt as _;
    use tokio::net;

    use crate::cli::daemon_probe;

    /// A mesh id that the engine accepts, for the record that a test writes.
    const MESH: &str = "3HUwLw2tgo15FvgqRBckue6iTFfSwuAXidiQuA6vrpoYZpSug11nR6g5rzaEsLjyLnD2wctm";

    /// The socket of a daemon whose event loop spins: the kernel completes the connection from the listen
    /// queue, and no code ever reads the request.
    #[tokio::test(start_paused = true)]
    async fn a_daemon_that_accepts_and_never_answers_is_mute() {
        let folder = std::env::temp_dir().join(format!("ag-probe-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("the temp folder is writable");
        let path = folder.join("mute.ipc.sock");
        let _listener = UnixListener::bind(&path).expect("the socket path is free and short");

        let scan = super::probe_all(&folder, std::iter::once(path));
        let outcome = tokio::time::timeout(Duration::from_secs(3), scan).await;

        let _ = std::fs::remove_dir_all(&folder);
        assert!(
            outcome.is_ok_and(|found| found.live.is_empty() && found.mute.len() == 1),
            "the probe waited more than 3 s on a daemon that is mute, or did not say that it is mute"
        );
    }

    /// The file that a killed daemon leaves: nothing listens on it, and no record names a process.
    #[tokio::test]
    async fn a_socket_that_nothing_serves_is_in_neither_list() {
        let folder = std::env::temp_dir().join(format!("ag-gone-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("the temp folder is writable");
        let path = folder.join("gone.ipc.sock");
        daemon_probe::unserved_socket(&path);

        let scan = super::probe_all(&folder, std::iter::once(path)).await;

        let _ = std::fs::remove_dir_all(&folder);
        assert!(
            scan.live.is_empty() && scan.mute.is_empty(),
            "a killed daemon leaves its socket file, and no user must be told of it"
        );
    }

    /// The daemon takes the question, and it is gone before the registry is read: no socket file and no record are
    /// left, so there is no daemon to name.
    #[tokio::test(start_paused = true)]
    async fn a_daemon_that_ends_after_it_took_the_question_is_in_no_list() {
        let folder = std::env::temp_dir().join(format!("ag-end-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("the temp folder is writable");
        let path = folder.join("end.ipc.sock");
        let listener = net::UnixListener::bind(&path).expect("the socket path is free and short");
        let ends = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            // The open connection is held, so the question ends at its limit and not before.
            let held = listener.accept().await.expect("the question connected");
            std::fs::remove_file(&path).expect("the socket file is there");
            drop(listener);
            held
        };

        let (scan, held) = tokio::join!(
            super::probe_all(&folder, std::iter::once(path.clone())),
            daemon_probe::within_real_time("no question connected in 10 s", ends)
        );

        drop(held);
        let _ = std::fs::remove_dir_all(&folder);
        assert!(
            scan.live.is_empty() && scan.mute.is_empty(),
            "a daemon that is gone is reported as one that does not answer"
        );
    }

    /// A daemon writes why it departs before it stops to answer. The stale file fails at once, so a registry that is
    /// read at the first socket with no reply does not hold the departure that begins 1 s later.
    #[tokio::test(start_paused = true)]
    async fn a_departure_that_begins_during_the_scan_is_not_a_mute_daemon() {
        let base = std::env::temp_dir().join(format!("ag-late-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let room = base.join(crate::mesh_prefix(MESH));
        let mut private = DirBuilder::new();
        private.recursive(true).mode(0o700);
        private
            .create(base.join("locks"))
            .expect("the temp folder is writable");
        private.create(&room).expect("the temp folder is writable");
        let stale = room.join("old.ipc.sock");
        daemon_probe::unserved_socket(&stale);
        let mute = room.join("new.ipc.sock");
        let _listener = UnixListener::bind(&mute).expect("the socket path is free and short");
        let ProcessStart::Live(start) = process::start_of(std::process::id()) else {
            panic!("the test process runs, so its start can be read");
        };
        let lock = base.join("locks").join("late.lock");
        let record = serde_json::json!({
            "pid": std::process::id(),
            "start": start,
            "mesh": MESH,
            "nickname": "new",
            "state_file": base.join("new.json"),
        });
        std::fs::write(&lock, format!("{record}\n")).expect("the temp folder is writable");
        let departs = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let mut file = OpenOptions::new()
                .append(true)
                .open(&lock)
                .expect("the record is there");
            writeln!(file, "{{\"ends\":{}}}", awake_clock::millis())
                .expect("the temp folder is writable");
        };

        let (scan, ()) = tokio::join!(super::probe_all(&base, [stale, mute].into_iter()), departs);

        let _ = std::fs::remove_dir_all(&base);
        assert!(
            scan.mute.is_empty() && scan.departing.len() == 1,
            "a daemon that says it ends is reported as one that does not answer: {} mute, {} departing",
            scan.mute.len(),
            scan.departing.len()
        );
    }

    /// A record names a run, and a question goes to a path. Neither run that takes a record after the question
    /// was sent is the daemon that was asked: one had no record before, one had the record of an ended run.
    #[tokio::test(start_paused = true)]
    async fn a_run_that_was_not_asked_is_not_a_mute_daemon() {
        let base = std::env::temp_dir().join(format!("ag-next-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let room = base.join(crate::mesh_prefix(MESH));
        let mut private = DirBuilder::new();
        private.recursive(true).mode(0o700);
        private
            .create(base.join("locks"))
            .expect("the temp folder is writable");
        private.create(&room).expect("the temp folder is writable");
        let fresh = room.join("fresh.ipc.sock");
        let unrecorded =
            net::UnixListener::bind(&fresh).expect("the socket path is free and short");
        let taken = room.join("taken.ipc.sock");
        let asked = net::UnixListener::bind(&taken).expect("the socket path is free and short");
        let mute = room.join("mute.ipc.sock");
        let _listener = UnixListener::bind(&mute).expect("the socket path is free and short");
        let record = |nickname: &str, pid: u32| {
            let lock = base.join("locks").join(format!("{nickname}.lock"));
            daemon_probe::write_record(&lock, pid, MESH, nickname);
        };
        record("taken", std::process::id());
        // another live process than this one, so its record is one of another run
        let next = unix::process::parent_id();
        let takes_over = async {
            let (first, second) = tokio::join!(unrecorded.accept(), asked.accept());
            record("fresh", next);
            record("taken", next);
            // A shutdown ends the question also when a child of another test holds the socket.
            let mut first = first.expect("the question connected").0;
            let mut second = second.expect("the question connected").0;
            first.shutdown().await.expect("the client still waits");
            second.shutdown().await.expect("the client still waits");
            (first, second)
        };

        let paths = [fresh, taken, mute.clone()].into_iter();
        let (scan, _streams) = tokio::join!(
            super::probe_all(&base, paths),
            daemon_probe::within_real_time("2 questions did not connect in 10 s", takes_over)
        );

        let _ = std::fs::remove_dir_all(&base);
        let named: Vec<_> = scan.mute.iter().map(|socket| &socket.path).collect();
        assert_eq!(
            named,
            [&mute],
            "only the daemon that was asked and said nothing is mute"
        );
    }
}
