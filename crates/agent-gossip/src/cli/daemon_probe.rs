use std::future::Future;
use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

use habilis_network::runtime::Departure;
use habilis_network::runtime::ipc::IpcError;
use habilis_network::util::js_number::JsUint;
use tokio::net::UnixStream;

/// A live daemon answers `Info` in milliseconds. A daemon whose event loop spins still completes the
/// connection and never answers.
pub(crate) const PROBE_LIMIT: Duration = Duration::from_secs(2);

/// How the `Info` question to a daemon ended.
pub(crate) enum Asked {
    /// The daemon sent this reply.
    Reply(String),
    /// Something took the question and sent no reply in [`PROBE_LIMIT`].
    Silent,
    /// The question failed. `None` says that the connection closed with no reply.
    Failed(Option<IpcError>),
}

impl Asked {
    /// Waits [`PROBE_LIMIT`] for the reply to `question`, the connect included.
    pub(crate) async fn of(question: impl Future<Output = Result<String, IpcError>>) -> Self {
        match tokio::time::timeout(PROBE_LIMIT, question).await {
            Ok(Ok(reply)) if !reply.is_empty() => Self::Reply(reply),
            Ok(reply) => Self::Failed(reply.err()),
            Err(_elapsed) => Self::Silent,
        }
    }
}

/// What one `Info` question and the record learned of a daemon.
#[derive(Debug)]
pub(crate) enum DaemonProbe {
    /// The daemon sent this reply.
    Answers(String),
    /// A daemon is there and sent no reply. `None` is a daemon with no record in the registry.
    Mute(Option<RunningDaemon>),
    /// The daemon sent no reply, and its record says why: it ends, or it leaves the gossip for a newer session.
    Departs(RunningDaemon, Departure),
    /// No daemon is there. The error is the one of the question, and `None` says that the connection
    /// closed with no reply.
    Gone(Option<IpcError>),
}

/// A daemon that the registry records as running.
#[derive(Debug, Clone)]
pub(crate) struct RunningDaemon {
    pub(crate) gossip: String,
    pub(crate) pid: u32,
    /// The start of its process. With the pid it names the run.
    pub(crate) start: JsUint,
    pub(crate) departure: Option<Departure>,
}

impl RunningDaemon {
    /// `after`, the record that was read after a question, if its run held the record before the question too. A
    /// question goes to a path, and a later run of the nickname takes the path and the record.
    pub(crate) fn of_the_run_asked(before: Option<&Self>, after: Option<Self>) -> Option<Self> {
        after.filter(|after| {
            before.is_some_and(|before| (before.pid, before.start) == (after.pid, after.start))
        })
    }
}

impl DaemonProbe {
    /// What a daemon is, by how its question ended and by its record. `record` reads after the question ended: a
    /// daemon writes why it departs before it stops to answer, so an earlier read can miss it. It gives the record of
    /// the run that was asked only ([`RunningDaemon::of_the_run_asked`]).
    ///
    /// | the question                 | the record names a live process | result  |
    /// |------------------------------|---------------------------------|---------|
    /// | gets a reply                 | not read                        | Answers |
    /// | gets none, or fails          | yes, and says a departure       | Departs |
    /// | gets none, or fails          | yes, and says none              | Mute    |
    /// | gets none in [`PROBE_LIMIT`] | no, and the socket is served    | Mute    |
    /// | gets none in [`PROBE_LIMIT`] | no, and the socket is not       | Gone    |
    /// | fails                        | no                              | Gone    |
    ///
    /// A failed connect is no proof that the daemon ended. The kernel also refuses a connect to a stopped
    /// daemon whose listen queue is full (`ECONNREFUSED` on macOS, `EAGAIN` on Linux). A record whose pid
    /// is dead, or lives with another start time, names no live process. A daemon that took the question can have
    /// ended since, so with no record `served` says whether something still serves the socket. Only that case polls it.
    pub(crate) async fn of(
        asked: Asked,
        record: impl FnOnce() -> Option<RunningDaemon>,
        served: impl Future<Output = bool>,
    ) -> Self {
        match asked {
            Asked::Reply(reply) => Self::Answers(reply),
            Asked::Silent => match record() {
                Some(daemon) => Self::silent(daemon),
                None if served.await => Self::Mute(None),
                None => Self::Gone(None),
            },
            Asked::Failed(error) => record().map_or(Self::Gone(error), Self::silent),
        }
    }

    /// What a daemon that the registry records as running is when it sent no reply.
    fn silent(daemon: RunningDaemon) -> Self {
        match daemon.departure {
            Some(departure) => Self::Departs(daemon, departure),
            None => Self::Mute(Some(daemon)),
        }
    }
}

/// Whether something still takes a connection at the socket `path`. An error that does not say "no" counts as
/// served: a socket that cannot be judged stays a failure line.
pub(crate) async fn socket_served(path: &Path) -> bool {
    match UnixStream::connect(path).await {
        Ok(_) => true,
        Err(error) => !matches!(
            error.kind(),
            ErrorKind::NotFound | ErrorKind::ConnectionRefused
        ),
    }
}

/// Writes at `lock` the record of a run of the live process `pid`.
#[cfg(test)]
pub(crate) fn write_record(lock: &Path, pid: u32, mesh: &str, nickname: &str) {
    use habilis_network::util::process;
    use habilis_network::util::process_start::ProcessStart;

    let ProcessStart::Live(start) = process::start_of(pid) else {
        panic!("the process runs, so its start can be read");
    };
    let line = serde_json::json!({
        "pid": pid,
        "start": start,
        "mesh": mesh,
        "nickname": nickname,
        "state_file": lock.with_extension("json"),
    });
    std::fs::write(lock, format!("{line}\n")).expect("the temp folder is writable");
}

/// Leaves at `path` a socket file that nothing listens on. A child that another test starts can take a new socket
/// with it (macOS sets close-on-exec in a second step), so the file counts only when it refuses a connect.
#[cfg(test)]
pub(crate) fn unserved_socket(path: &Path) {
    use std::os::unix::net;

    loop {
        drop(net::UnixListener::bind(path).expect("the socket path is free and short"));
        match net::UnixStream::connect(path) {
            Err(error) if error.kind() == ErrorKind::ConnectionRefused => return,
            _ => std::fs::remove_file(path).expect("the socket file is there"),
        }
    }
}

/// The output of `wait`, or a panic with `what` after 10 s of real time. The peer of the wait is a real socket, and
/// a paused clock moves by itself while a test waits for a socket, so a limit of paused time can fire too early.
#[cfg(test)]
pub(crate) async fn within_real_time<T>(what: &str, wait: impl Future<Output = T>) -> T {
    use std::thread;

    use tokio::sync::oneshot;

    let (alarm, expired) = oneshot::channel::<()>();
    thread::spawn(move || {
        thread::sleep(Duration::from_secs(10));
        alarm.send(()).ok();
    });
    tokio::select! {
        output = wait => output,
        _ = expired => panic!("{what}"),
    }
}

#[cfg(test)]
mod tests {
    use std::future;
    use std::path::Path;

    use habilis_network::runtime::Departure;
    use habilis_network::runtime::ipc::{self, IpcError};

    use super::{Asked, DaemonProbe, JsUint, RunningDaemon};
    use crate::a2a::ipc_command::IpcCommand;

    fn running() -> RunningDaemon {
        RunningDaemon {
            gossip: "gossip".to_owned(),
            pid: 7,
            start: JsUint::default(),
            departure: None,
        }
    }

    fn ending() -> RunningDaemon {
        RunningDaemon {
            departure: Some(Departure::Ends),
            ..running()
        }
    }

    fn reply(text: &str) -> future::Ready<Result<String, IpcError>> {
        future::ready(Ok(text.to_owned()))
    }

    async fn failure() -> Result<String, IpcError> {
        ipc::send_to_path(Path::new("/nonexistent/a.ipc.sock"), &IpcCommand::Info).await
    }

    async fn probe(
        question: impl Future<Output = Result<String, IpcError>>,
        record: impl FnOnce() -> Option<RunningDaemon>,
    ) -> DaemonProbe {
        DaemonProbe::of(Asked::of(question).await, record, future::ready(true)).await
    }

    /// 1 assert for each row of the table of [`DaemonProbe::of`].
    #[tokio::test(start_paused = true)]
    async fn each_outcome_of_the_question_gives_one_result() {
        let answered = probe(reply("{}"), || None).await;
        assert!(
            matches!(answered, DaemonProbe::Answers(_)),
            "a reply: {answered:?}"
        );

        let silent = probe(future::pending(), || Some(running())).await;
        assert!(
            matches!(silent, DaemonProbe::Mute(Some(_))),
            "no reply, a record: {silent:?}"
        );

        let unrecorded = probe(future::pending(), || None).await;
        assert!(
            matches!(unrecorded, DaemonProbe::Mute(None)),
            "no reply, no record: {unrecorded:?}"
        );

        let ended_since = DaemonProbe::of(Asked::Silent, || None, future::ready(false)).await;
        assert!(
            matches!(ended_since, DaemonProbe::Gone(None)),
            "no reply, no record, and nothing serves the socket now: {ended_since:?}"
        );

        let refused = probe(failure(), || Some(running())).await;
        assert!(
            matches!(refused, DaemonProbe::Mute(Some(_))),
            "a failure, a record: {refused:?}"
        );

        let dead = probe(failure(), || None).await;
        assert!(
            matches!(dead, DaemonProbe::Gone(Some(_))),
            "a failure, no record: {dead:?}"
        );

        let closed = probe(reply(""), || Some(running())).await;
        assert!(
            matches!(closed, DaemonProbe::Mute(Some(_))),
            "an end, a record: {closed:?}"
        );

        let slow = probe(future::pending(), || Some(ending())).await;
        assert!(
            matches!(slow, DaemonProbe::Departs(_, Departure::Ends)),
            "no reply, and the record says why: {slow:?}"
        );

        let departed = probe(failure(), || Some(ending())).await;
        assert!(
            matches!(departed, DaemonProbe::Departs(_, Departure::Ends)),
            "a failure, and the record says why: {departed:?}"
        );

        let answering = probe(reply("{}"), || Some(ending())).await;
        assert!(
            matches!(answering, DaemonProbe::Answers(_)),
            "what the daemon sends wins over what its record says: {answering:?}"
        );

        let ended = probe(reply(""), || None).await;
        assert!(
            matches!(ended, DaemonProbe::Gone(None)),
            "an end, no record: {ended:?}"
        );
    }
}
