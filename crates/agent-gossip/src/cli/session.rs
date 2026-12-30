use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use habilis_network::protocol::Nickname;
use habilis_network::runtime::{
    DaemonRecord, DaemonState, read_record, registry, wait_daemon_lock,
};
use habilis_network::util::{process, tuning};
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::args::{BellCheckOpts, LeaveOpts, SessionOpts};
use super::daemon_ownership::DaemonOwnership;
use super::daemon_probe::RunningDaemon;
use super::owned_daemon::OwnedDaemon;
use super::target::Target;
use super::{bell, leftovers, read_member, state_document};
use crate::process_ref::ProcessRef;
use crate::runtime_base;

/// Seconds to wait for a signalled daemon to end before reporting it unconfirmed. Outlasts the engine's
/// own leave budget.
pub(crate) const LEAVE_CONFIRM_SECS: u64 = tuning::NODE_LEAVE.as_secs() + 2;

/// The daemons of the runtime base that run. The registry holds a lock file for each mesh and nickname
/// that was used, and a daemon that runs has a record in it whose pid and start name a live process.
/// No lock is taken and no daemon is asked: the record is the whole proof, so a stopped daemon is
/// listed, and a state file with no live record is not.
///
/// # Errors
///
/// The engine's error when it refuses the base (a link, a file, a folder of another user, or one that
/// group or others can write). The error names the base and says why, and no caller reads the base after
/// it. A base that is absent is not an error: no daemon runs there. A lock that cannot be read is skipped:
/// a stop, which must not miss a daemon, uses [`try_discover`].
fn discover(base: &Path) -> io::Result<Vec<Target>> {
    let locks: Vec<PathBuf> = registry(base)?.flatten().collect();
    let found = locks.iter().map(|lock| target_of(lock).ok().flatten());
    Ok(found.flatten().collect())
}

/// The daemons of the runtime base that run, or the error that kept the registry from being read. A list
/// that skipped a lock it could not read can miss a daemon that runs, so a stop must not trust it.
fn try_discover(base: &Path) -> io::Result<Vec<Target>> {
    let mut targets = Vec::new();
    for lock in registry(base)? {
        if let Some(target) = target_of(&lock?)? {
            targets.push(target);
        }
    }
    Ok(targets)
}

/// The target behind a lock file, or `None` when no daemon runs for it: the record is not written yet,
/// or its process is gone, or its lock was removed as the daemon ended. A record that says unknown is
/// listed, because that daemon can run.
fn target_of(lock: &Path) -> io::Result<Option<Target>> {
    let record = match read_record(lock) {
        Ok(record) => record,
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    Ok(record.and_then(|record| match record.state() {
        DaemonState::Live | DaemonState::Unknown => Some(target_from(lock, record)),
        DaemonState::Gone => None,
    }))
}

/// The target of a record, with the fields that its state file adds. A daemon that is not ready has no
/// state file yet, and its target keeps the fields of the record alone: nobody waits for the file. The
/// file is read once, as a state file (see [`state_document::read`]): every daemon of the machine is read.
fn target_from(lock: &Path, record: DaemonRecord) -> Target {
    let document = state_document::read(&record.state_file);
    let field = |key: &str| document.as_ref().and_then(|document| document.get(key));
    let text = |key: &str| {
        field(key)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let name = text("name");
    let topic = text("topic");
    let pubkey = text("pubkey");
    let peer_count = field("peer_count").and_then(serde_json::Value::as_u64);
    let superseded_by = field("superseded_by").and_then(serde_json::Value::as_u64);
    let ownership = DaemonOwnership::of(document.as_ref());
    let member = read_member::member_of(document.as_ref());
    let mesh = record.mesh.as_str().to_owned();
    let nickname = record.nickname.as_str().to_owned();
    Target {
        pubkey,
        member,
        name,
        topic,
        peer_count,
        superseded_by,
        ownership,
        lock: lock.to_path_buf(),
        mesh,
        nickname,
        pid: record.pid,
        start: record.start.into(),
        path: record.state_file,
    }
}

fn owned_by(target: &Target, session: ProcessRef) -> bool {
    target.ownership.owner == Some(session)
}

/// The state file of the live daemon whose process is `pid`, from its record in the registry. The
/// record is written as the daemon takes its member lock, before it serves. Only the records are read:
/// the state file of another daemon can be a FIFO, and a read of it never returns.
pub(crate) fn state_file_of_pid(pid: u32) -> Option<PathBuf> {
    state_file_of_pid_in(&runtime_base(), pid)
}

fn state_file_of_pid_in(base: &Path, pid: u32) -> Option<PathBuf> {
    registry(base).ok()?.flatten().find_map(|lock| {
        let record = read_record(&lock).ok().flatten()?;
        let runs = matches!(record.state(), DaemonState::Live | DaemonState::Unknown);
        (record.pid == pid && runs).then_some(record.state_file)
    })
}

/// The daemons that the registry of `base` records as running, by gossip folder and nickname. No daemon
/// is asked and no state file is read, so a stopped daemon is listed.
pub(crate) fn running_daemons(base: &Path) -> HashMap<(String, String), RunningDaemon> {
    let locks = registry(base).into_iter().flatten().flatten();
    let running = locks.filter_map(|lock| {
        let record = read_record(&lock).ok().flatten()?;
        if record.state() == DaemonState::Gone {
            return None;
        }
        let gossip = record.mesh.as_str().to_owned();
        let key = (
            crate::mesh_prefix(&gossip),
            record.nickname.as_str().to_owned(),
        );
        let daemon = RunningDaemon {
            gossip,
            pid: record.pid,
            start: record.start,
            departure: record.departure(),
        };
        Some((key, daemon))
    });
    running.collect()
}

/// The live daemons of `session`, found through the registry and the owner each state file records.
///
/// # Errors
///
/// The engine's error when it refuses the runtime base: that is not "no daemon".
pub(crate) fn owned_daemons(session: ProcessRef) -> io::Result<Vec<OwnedDaemon>> {
    owned_daemons_in(&runtime_base(), session)
}

/// The live daemons of `session`, or the error that kept a record from being read: a list that
/// skipped a record can miss a daemon that runs, so a stop must not trust it.
pub(crate) fn try_owned_daemons(session: ProcessRef) -> io::Result<Vec<OwnedDaemon>> {
    Ok(owned_among(try_discover(&runtime_base())?, session))
}

/// The live daemons of the runtime base `base` that `session` owns.
pub(super) fn owned_daemons_in(base: &Path, session: ProcessRef) -> io::Result<Vec<OwnedDaemon>> {
    Ok(owned_among(discover(base)?, session))
}

fn owned_among(live: Vec<Target>, session: ProcessRef) -> Vec<OwnedDaemon> {
    live.into_iter()
        .filter(|target| owned_by(target, session))
        .map(|target| OwnedDaemon {
            gossip: target.mesh,
            name: target.name,
            nickname: target.nickname,
            pubkey: target.pubkey,
            process: ProcessRef {
                pid: target.pid,
                start: target.start,
            },
            state_file: target.path,
        })
        .collect()
}

/// Resolve a live session's mesh id from its nickname — for commands that need
/// the session's runtime dir without retyping the mesh id (e.g. `a2a fetch`
/// landing a blob under `<nick>.recv`). `None` if no live session claims it.
///
/// # Errors
///
/// The engine's error when it refuses the runtime base: that is not "no live session".
pub(crate) fn mesh_for_nickname(nickname: &str) -> io::Result<Option<String>> {
    let live = discover(&runtime_base())?;
    let claimed = live.into_iter().find(|target| target.nickname == nickname);
    Ok(claimed.map(|target| target.mesh))
}

/// Split the live daemons into the calling session's own vs everyone
/// else's. `is_owned` is injected so the split is testable without real
/// processes; the real caller passes an ancestry check against
/// `session_pid`.
fn split_owned(live: Vec<Target>, is_owned: impl Fn(&Target) -> bool) -> (Vec<Target>, usize) {
    let (owned, others): (Vec<Target>, Vec<Target>) =
        live.into_iter().partition(|target| is_owned(target));
    let other_sessions = others.len();
    (owned, other_sessions)
}

/// Select by explicit mesh id (full or prefix) and optional nickname — no
/// ownership check: naming the mesh is the intent.
fn select_explicit(live: Vec<Target>, mesh: &str, nickname: Option<&str>) -> Vec<Target> {
    let in_mesh = live
        .into_iter()
        .filter(|target| target.mesh.starts_with(mesh));
    in_mesh
        .filter(|target| nickname.is_none_or(|wanted| target.nickname == wanted))
        .collect()
}

/// The pid that names the calling session: `--session-pid`, or when it is not given this command's
/// own parent. When an agent's Bash tool runs `agent-gossip leave` directly (not via a wrapping shell
/// script), that parent *is* the shell whose parent is the agent — so a script passes `$PPID` explicitly
/// instead of relying on this.
///
/// Pid 0 and pid 1 name no agent session, and neither does a parent that is unknown or is init (an
/// orphaned shell), so all are refused. The anchor carries the start time of the process, which a
/// daemon's recorded owner must match.
pub(super) fn session_anchor(session_pid: Option<u32>, parent: Option<u32>) -> Result<ProcessRef> {
    let Some(pid) = session_pid.or(parent) else {
        anyhow::bail!(
            "the parent process of this command is unknown, so no session is named: pass --session-pid"
        );
    };
    if pid <= 1 {
        anyhow::bail!(
            "session pid {pid} is init or invalid, and no agent process: pass the pid of the agent process"
        );
    }
    ProcessRef::live(pid)
        .ok_or_else(|| anyhow::anyhow!("no live process has pid {pid}, so it names no session"))
}

fn target_json(target: &Target) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("gossip".into(), target.mesh.clone().into());
    if let Some(name) = &target.name {
        obj.insert("name".into(), name.clone().into());
    }
    obj.insert("nickname".into(), target.nickname.clone().into());
    if let Some(pubkey) = &target.pubkey {
        obj.insert("pubkey".into(), pubkey.clone().into());
    }
    obj.insert("member".into(), target.member.clone());
    if let Some(topic) = &target.topic {
        obj.insert("topic".into(), topic.clone().into());
    }
    obj.insert("pid".into(), target.pid.into());
    if let Some(newer) = target.superseded_by {
        obj.insert("superseded_by".into(), newer.into());
    }
    serde_json::Value::Object(obj)
}

pub(crate) async fn leave(options: LeaveOpts) -> Result<()> {
    let LeaveOpts {
        gossip,
        gossip_flag,
        nickname,
        session_pid,
    } = options;
    let mesh = gossip.or(gossip_flag);
    let parent = process::parent_of(std::process::id());
    // A named pid that names no session is refused, whether or not GOSSIP leaves it unused.
    if let Some(pid) = session_pid {
        session_anchor(Some(pid), parent)?;
    }
    let base = runtime_base();
    let live = discover(&base)?;
    let (matched, other_sessions) = if let Some(mesh_id) = &mesh {
        (
            select_explicit(
                live,
                mesh_id.as_str(),
                nickname.as_ref().map(Nickname::as_str),
            ),
            0,
        )
    } else {
        let anchor = session_anchor(session_pid, parent)?;
        split_owned(live, |target| owned_by(target, anchor))
    };

    let stopped = stop(matched).await;
    let left_json: Vec<serde_json::Value> = stopped
        .iter()
        .map(|(target, confirmed)| {
            let mut obj = target_json(target);
            obj["confirmed"] = (*confirmed).into();
            obj
        })
        .collect();

    sweep_leftovers();

    let report = serde_json::json!({
        "ok": true,
        "left": left_json,
        "other_sessions": other_sessions,
    });
    println!("{report}");
    Ok(())
}

/// Stop the daemon of `mesh` and `nickname` whose process is `daemon`, through its record in the registry,
/// and answer whether the stop is confirmed. The process is the one the caller selected: a daemon that took
/// its pid since then has another start and is not signalled. A daemon with no record runs no more, so its
/// stop is confirmed, but a registry that cannot be read confirms nothing.
pub(crate) async fn stop_daemon(mesh: &str, nickname: &str, daemon: ProcessRef) -> bool {
    stop_daemon_in(&runtime_base(), mesh, nickname, daemon).await
}

async fn stop_daemon_in(base: &Path, mesh: &str, nickname: &str, daemon: ProcessRef) -> bool {
    let Ok(live) = try_discover(base) else {
        return false;
    };
    let named = live.into_iter().filter(|target| {
        target.mesh == mesh
            && target.nickname == nickname
            && ProcessRef {
                pid: target.pid,
                start: target.start,
            } == daemon
    });
    let targets: Vec<Target> = named.collect();
    if targets.is_empty() {
        return true;
    }
    stop(targets).await.iter().all(|(_, confirmed)| *confirmed)
}

/// Signal each target and wait, with 1 shared limit, until its daemon has ended. The `bool` says whether
/// the stop is confirmed.
async fn stop(targets: Vec<Target>) -> Vec<(Target, bool)> {
    // A failed SIGTERM (EPERM/vanished pid) is reported per entry, not a hard error: the other matches
    // must still be signalled.
    let signalled: Vec<(Target, bool)> = targets
        .into_iter()
        .map(|target| {
            // A daemon that ended on its own between the discovery and this check is gone, and
            // the report says `confirmed: false` for it: it is not signalled, and no wait confirms it.
            let sent = runs_now(&target) && process::terminate(target.pid).is_ok();
            (target, sent)
        })
        .collect();
    // The waits start together and share 1 limit. A thread waits for the lock of each signalled daemon,
    // and the lock is free when that daemon has ended and removed its files.
    let deadline = Instant::now() + Duration::from_secs(LEAVE_CONFIRM_SECS);
    let mut waits: Vec<Option<oneshot::Receiver<bool>>> = Vec::new();
    for (target, sent) in &signalled {
        waits.push(sent.then(|| wait_for_stop(target.lock.clone())));
    }
    let mut stopped = Vec::new();
    for ((target, _), wait) in signalled.into_iter().zip(waits) {
        let confirmed = match wait {
            Some(wait) => stopped_before(wait, deadline).await,
            None => false,
        };
        // A replaced daemon leaves the identity of its path: the member lives on in the newer run. The fact is read
        // before the signal, because another command can sweep the state file once the daemon is gone.
        if confirmed && target.superseded_by.is_none() {
            leftovers::remove_clean_leave_keys(
                &target.path,
                &target.lock,
                (target.pid, target.start),
            );
        }
        stopped.push((target, confirmed));
    }
    stopped
}

/// Whether the record of the target says, now, that its daemon runs. The pid is signalled on this word
/// alone, so the record is read again just before the signal, and the pids 0 and 1 are never signalled.
fn runs_now(target: &Target) -> bool {
    let record = read_record(&target.lock).ok().flatten();
    record.is_some_and(|record| {
        may_signal(
            (target.pid, target.start),
            (record.pid, record.start.into()),
            record.state(),
        )
    })
}

/// The 3 conditions of a signal. The record names the process of the target: the pid and the start that
/// discovery read, because a new daemon that takes the pid of an ended one has another start. The pid is
/// not 0 or 1 (a signal to 0 goes to a whole process group, and 1 is init). And the daemon of the record
/// runs. The 2 pairs are `(pid, start)`.
fn may_signal(target: (u32, u64), record: (u32, u64), state: DaemonState) -> bool {
    record == target && record.0 > 1 && state == DaemonState::Live
}

/// Wait on a plain thread for the lock of a daemon, which is free when the daemon has ended. The thread is
/// not a task of the runtime: the runtime waits for its blocking tasks when it drops, and a daemon that
/// never ends would keep the process from exiting, while a plain thread dies with the process.
fn wait_for_stop(lock: PathBuf) -> oneshot::Receiver<bool> {
    let (sender, receiver) = oneshot::channel();
    std::thread::spawn(move || {
        // The guard drops at the end of this statement, so a start that follows is never refused by it.
        let stopped = wait_daemon_lock(&lock).is_ok();
        let _ = sender.send(stopped);
    });
    receiver
}

async fn stopped_before(wait: oneshot::Receiver<bool>, deadline: Instant) -> bool {
    matches!(tokio::time::timeout_at(deadline, wait).await, Ok(Ok(true)))
}

pub(crate) fn session(options: &SessionOpts) -> Result<()> {
    let SessionOpts { session_pid } = options;
    let anchor = session_anchor(*session_pid, process::parent_of(std::process::id()))?;
    let base = runtime_base();
    // No sweep here: the plugins ask `session` every few seconds, and a sweep reads every member of the
    // base. A daemon start and `leave` sweep instead.
    let live = discover(&base)?;
    let (owned, other_sessions) = owned_sessions(live, anchor);

    let sessions: Vec<_> = owned
        .iter()
        .map(|target| {
            let mut json = target_json(target);
            json["bell"] = bell::is_armed(&target.mesh, &target.nickname).into();
            if let Some(peer_count) = target.peer_count {
                json["peer_count"] = peer_count.into();
            }
            let list = task_list_of(target);
            for key in ["role", "tasks"] {
                if let Some(value) = list.as_ref().and_then(|list| list.get(key)) {
                    json[key] = value.clone();
                }
            }
            json
        })
        .collect();
    let report = serde_json::json!({
        "ok": true,
        "sessions": sessions,
        "other_sessions": other_sessions,
    });
    println!("{report}");
    Ok(())
}

/// Remove what killed members left in the runtime base (socket, chunk folder, stale state file) and
/// their week-old logs. `session` runs often and never sweeps; a leave, a daemon start and a directory
/// browse do, so a host that only leaves or browses still gets cleaned. A base another user can change is
/// left alone.
pub(crate) fn sweep_leftovers() {
    let base = runtime_base();
    leftovers::sweep_dead_members(&base);
    leftovers::sweep_logs(&base);
}

fn owned_sessions(live: Vec<Target>, anchor: ProcessRef) -> (Vec<Target>, usize) {
    split_owned(live, |target| owned_by(target, anchor))
}

/// The sessions that are serving but have no bell armed. A session still
/// starting up is skipped: its first bell waits for `ready` before it can
/// take the lock.
fn unarmed(
    owned: &[Target],
    is_ready: impl Fn(&Target) -> bool,
    is_armed: impl Fn(&str, &str) -> bool,
) -> Vec<&str> {
    let deaf = owned
        .iter()
        .filter(|target| !is_armed(&target.mesh, &target.nickname) && is_ready(target));
    deaf.map(|target| target.nickname.as_str()).collect()
}

/// The daemon's task list file, which the state file names: its tasks, which a plugin draws, and the
/// role of its agent, which the daemon writes there when its own meta entry changes, so a
/// header needs no `meta get`.
fn task_list_of(target: &Target) -> Option<serde_json::Value> {
    let state = state_document::read(&target.path)?;
    let tasks_file = state.get("tasks_file")?.as_str()?;
    state_document::read(Path::new(tasks_file))
}

/// Whether the daemon of `target` serves. A replaced one gets no news, so no bell of it can ring.
fn is_ready(target: &Target) -> bool {
    let document = state_document::read(&target.path);
    let field = |key: &str| document.as_ref().and_then(|document| document.get(key));
    let ready = field("ready").and_then(serde_json::Value::as_bool) == Some(true);
    let last_updated = field("last_updated").and_then(serde_json::Value::as_u64);
    let replaced = field("superseded_by").is_some();
    ready && !replaced && last_updated.is_some_and(super::ready_state_file::ready_is_fresh)
}

/// The probe for a Claude Code Stop hook. It answers in the hook's JSON protocol
/// and returns whether it blocked, so the caller exits 3 and a shell
/// `bell-check && echo armed` tells the truth. The hook wraps it in `|| true`:
/// a missing binary, or one too old to know this command, never blocks a
/// turn, and Claude Code still reads the JSON.
pub(crate) async fn bell_check(options: &BellCheckOpts) -> Result<bool> {
    let &BellCheckOpts {
        session_pid,
        grace_ms,
    } = options;
    let anchor = session_anchor(session_pid, process::parent_of(std::process::id()))?;
    let (owned, _) = owned_sessions(discover(&runtime_base())?, anchor);
    // A bell re-armed in the same breath as the turn ends may not hold its
    // lock yet.
    let deadline = std::time::Instant::now() + Duration::from_millis(grace_ms);
    loop {
        let missing = unarmed(&owned, is_ready, bell::is_armed);
        if missing.is_empty() {
            return Ok(false);
        }
        if std::time::Instant::now() >= deadline {
            let reason = format!(
                "gossip bell not armed for {}: run the Receive loop (poll + re-arm) before ending the turn",
                missing.join(", ")
            );
            println!(
                "{}",
                serde_json::json!({ "decision": "block", "reason": reason })
            );
            return Ok(true);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(test)]
mod tests {
    use std::fs::DirBuilder;
    use std::os::unix::fs::DirBuilderExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::mpsc;

    use habilis_network::runtime::DaemonState;
    use habilis_network::util::process;
    use habilis_network::util::process_start::ProcessStart;

    use super::{
        Target, discover, may_signal, owned_by, runs_now, select_explicit, session_anchor,
        split_owned, state_file_of_pid_in, stop, stop_daemon_in, unarmed,
    };
    use crate::cli::daemon_ownership::DaemonOwnership;
    use crate::process_ref::ProcessRef;

    /// A mesh id that the engine accepts, for the records that these tests write.
    const MESH: &str = "3HUwLw2tgo15FvgqRBckue6iTFfSwuAXidiQuA6vrpoYZpSug11nR6g5rzaEsLjyLnD2wctm";

    fn target(mesh: &str, nickname: &str, pid: u32) -> Target {
        Target {
            path: PathBuf::from("/nonexistent"),
            lock: PathBuf::from("/nonexistent.lock"),
            mesh: mesh.to_owned(),
            name: Some("cool-team".to_owned()),
            nickname: nickname.to_owned(),
            pubkey: None,
            member: serde_json::Value::Null,
            topic: None,
            peer_count: None,
            superseded_by: None,
            pid,
            start: 0,
            ownership: DaemonOwnership::default(),
        }
    }

    /// The folder and its parents with mode 0700 at any umask.
    fn private_folders(path: &Path) {
        let mut builder = DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(path).expect("the temp dir is writable");
    }

    fn scratch(name: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("session-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        // Mode 0700 at any umask: create_dir_all gives 0775 at umask 002, which the registry refuses.
        private_folders(&base.join("locks"));
        base
    }

    /// The start that the system gives for this process, as the record of a daemon keeps it.
    fn own_start() -> u64 {
        match process::start_of(std::process::id()) {
            ProcessStart::Live(start) => start,
            ProcessStart::Gone | ProcessStart::Unknown(_) => {
                panic!("the test process runs, so its start can be read")
            }
        }
    }

    fn write_record(
        base: &Path,
        nickname: &str,
        process: (u32, u64),
        state_file: &Path,
    ) -> PathBuf {
        let (pid, start) = process;
        let lock = base
            .join("locks")
            .join(format!("3HUwLw2tgo15FvgqRBc-{nickname}.lock"));
        let line = serde_json::json!({
            "pid": pid,
            "start": start,
            "mesh": MESH,
            "nickname": nickname,
            "state_file": state_file,
        });
        std::fs::write(&lock, format!("{line}\n")).expect("the temp dir is writable");
        lock
    }

    /// Whether `child` ends within 1 s. A signal is delivered at once, but the process ends a moment later.
    fn ends_soon(child: &mut std::process::Child) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while std::time::Instant::now() < deadline {
            if child
                .try_wait()
                .expect("a spawned child can be polled")
                .is_some()
            {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        false
    }

    /// The selected daemon ended, and a new one took its pid. The stop names the selected process, so the
    /// new daemon is not signalled, and the stop of the selected one is confirmed: it runs no more.
    #[tokio::test]
    async fn a_stop_leaves_alone_a_daemon_that_took_the_pid_of_the_selected_one() {
        let base = scratch("stop-other-start");
        let state = base.join("x.json");
        let mut child = Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("sleep is on PATH on every unix host");
        let new_daemon =
            ProcessRef::live(child.id()).expect("the child runs, so its start is readable");
        write_record(&base, "one-two", (new_daemon.pid, new_daemon.start), &state);
        let selected = ProcessRef {
            start: new_daemon.start + 1,
            ..new_daemon
        };

        let confirmed = stop_daemon_in(&base, MESH, "one-two", selected).await;
        let ended = ends_soon(&mut child);

        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&base);
        assert!(
            !ended,
            "the new daemon with the pid of the selected one was signalled"
        );
        assert!(
            confirmed,
            "the selected daemon runs no more, so its stop is confirmed"
        );
    }

    /// The files beside `state` that hold the identity of its member.
    fn write_identity_files(state: &Path) {
        use std::os::unix::fs::PermissionsExt as _;

        // a seed and 8 bytes of zeros, the run 1, and the line of a holder
        let key = [[7_u8; 32].as_slice(), [0; 8].as_slice()].concat();
        let run = 1_u64.to_le_bytes();
        let files = [
            ("key", key.as_slice()),
            ("run", &run),
            ("key.lock", b"1 1\n"),
        ];
        for (extension, contents) in files {
            let path = state.with_extension(extension);
            std::fs::write(&path, contents).expect("the temp dir is writable");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                .expect("an own file");
        }
    }

    /// The member of a replaced daemon lives on in the newer run, so the stop keeps the identity of its path, and the
    /// next start there takes the member back. No state file is at the path here: another command can have swept it.
    #[tokio::test]
    async fn the_stop_of_a_replaced_daemon_keeps_the_identity_of_its_path() {
        for (superseded_by, kept) in [(Some(7), true), (None, false)] {
            let base = scratch("stop-replaced");
            let state = base.join("x.json");
            write_identity_files(&state);
            let mut child = Command::new("sleep")
                .arg("30")
                .spawn()
                .expect("sleep is on PATH on every unix host");
            let daemon =
                ProcessRef::live(child.id()).expect("the child runs, so its start is readable");
            let lock = write_record(&base, "one-two", (daemon.pid, daemon.start), &state);
            let selected = Target {
                path: state.clone(),
                lock,
                start: daemon.start,
                superseded_by,
                ..target(MESH, "one-two", daemon.pid)
            };

            let confirmed = stop(vec![selected]).await[0].1;
            let key = state.with_extension("key").exists();

            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_dir_all(&base);
            assert!(confirmed, "a daemon that did not end keeps each file");
            assert_eq!(key, kept, "replaced by {superseded_by:?}: the key file");
        }
    }

    /// A registry that cannot be read says nothing about the daemon: it can still run.
    #[tokio::test]
    async fn a_registry_that_cannot_be_read_does_not_confirm_a_stop() {
        use std::os::unix::fs::PermissionsExt as _;
        if rustix::process::geteuid().is_root() {
            return;
        }
        let base = scratch("stop-unreadable");
        let locks = base.join("locks");
        std::fs::set_permissions(&locks, std::fs::Permissions::from_mode(0o000))
            .expect("the temp dir is owned by this user");
        let own = ProcessRef::live(std::process::id()).expect("the test process runs");

        let confirmed = stop_daemon_in(&base, MESH, "one-two", own).await;

        std::fs::set_permissions(&locks, std::fs::Permissions::from_mode(0o700))
            .expect("the temp dir is owned by this user");
        let _ = std::fs::remove_dir_all(&base);
        assert!(
            !confirmed,
            "a stop is confirmed only by a registry that was read"
        );
    }

    #[test]
    fn a_replaced_session_needs_no_bell() {
        let base = scratch("replaced-bell");
        let path = base.join("node.json");
        let mut replaced = target("m1", "replaced", 1);
        replaced.path.clone_from(&path);
        let now = habilis_network::protocol::UnixSecs::now().as_secs();
        let document = |more: &str| {
            let text = format!(r#"{{"ready":true,"last_updated":{now}{more}}}"#);
            std::fs::write(&path, text).expect("the temp dir is writable");
        };
        document("");
        assert!(
            super::is_ready(&replaced),
            "a node that serves needs a bell"
        );
        document(r#","superseded_by":5"#);
        assert!(
            !super::is_ready(&replaced),
            "no news can ring a bell of a replaced node"
        );
    }

    #[test]
    fn unarmed_skips_unready_and_armed_sessions() {
        let owned = [
            target("m1", "armed", 1),
            target("m2", "starting", 2),
            target("m3", "deaf", 3),
        ];
        let missing = unarmed(
            &owned,
            |target| target.pid != 2,
            |_, nickname| nickname == "armed",
        );
        assert_eq!(missing, ["deaf"], "only the deaf session is missing a bell");
    }

    #[test]
    fn a_live_record_is_listed_with_the_fields_of_its_state_file() {
        let base = scratch("live");
        let state = base.join("one-two.state.json");
        std::fs::write(
            &state,
            r#"{"gossip":"x","pid":1,"name":"cool-team","nickname":"one-two","owner":{"pid":5,"start":6}}"#,
        )
        .expect("the temp dir is writable");
        write_record(&base, "one-two", (std::process::id(), own_start()), &state);

        let listed =
            discover(&base).expect("the scratch base is private, so the engine accepts it");

        assert_eq!(listed.len(), 1, "one daemon runs: {listed:?}");
        assert_eq!(listed[0].pid, std::process::id(), "the pid is the record's");
        assert_eq!(listed[0].mesh, MESH, "the mesh is the record's");
        assert_eq!(
            listed[0].name.as_deref(),
            Some("cool-team"),
            "the state file adds the name"
        );
        assert_eq!(
            listed[0].ownership.owner,
            Some(ProcessRef { pid: 5, start: 6 }),
            "and the session that owns it"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The MCP server resolves a tool call's daemon from what discovery read, so a state file that
    /// becomes a FIFO or grows after discovery is never opened by the call.
    #[test]
    fn an_owned_daemon_carries_the_state_file_fields_discovery_read() {
        let base = scratch("owned-fields");
        let state = base.join("one-two.state.json");
        std::fs::write(
            &state,
            r#"{"name":"cool-team","pubkey":"ab12","owner":{"pid":5,"start":6}}"#,
        )
        .expect("the temp dir is writable");
        write_record(&base, "one-two", (std::process::id(), own_start()), &state);

        let listed =
            discover(&base).expect("the scratch base is private, so the engine accepts it");
        std::fs::remove_file(&state).expect("the temp dir is writable");
        let owned = super::owned_among(listed, ProcessRef { pid: 5, start: 6 });
        let _ = std::fs::remove_dir_all(&base);

        assert_eq!(owned.len(), 1, "the session owns its daemon");
        assert_eq!(
            owned[0].pubkey.as_deref(),
            Some("ab12"),
            "the author key comes from discovery, not a second read of a file now gone"
        );
    }

    #[test]
    fn a_live_record_with_no_state_file_is_listed_with_the_fields_of_the_record() {
        let base = scratch("no-state");
        let state = base.join("not-there-yet.json");
        write_record(&base, "one-two", (std::process::id(), own_start()), &state);

        let listed =
            discover(&base).expect("the scratch base is private, so the engine accepts it");

        assert_eq!(
            listed.len(),
            1,
            "a daemon that is not ready yet is listed: {listed:?}"
        );
        assert_eq!(
            listed[0].nickname, "one-two",
            "the record names the nickname"
        );
        assert!(listed[0].name.is_none(), "nobody waits for the state file");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_gone_process_a_reused_pid_and_a_cut_record_list_nothing() {
        let base = scratch("gone");
        let state = base.join("x.json");
        let mut finished = Command::new("sleep")
            .arg("0")
            .spawn()
            .expect("sleep is on PATH on every unix host");
        let dead_pid = finished.id();
        finished.wait().expect("a finished child can be waited on");
        write_record(&base, "dead-one", (dead_pid, 1), &state);
        // The pid of a live process with another start: a later process that got the pid of the daemon.
        write_record(
            &base,
            "reused-pid",
            (std::process::id(), own_start() + 1),
            &state,
        );
        let locks = base.join("locks");
        std::fs::write(
            locks.join("3HUwLw2tgo15FvgqRBc-cut-one.lock"),
            r#"{"pid":1"#,
        )
        .expect("the temp dir is writable");
        std::fs::write(locks.join("3HUwLw2tgo15FvgqRBc-empty-one.lock"), "")
            .expect("the temp dir is writable");

        let listed =
            discover(&base).expect("the scratch base is private, so the engine accepts it");

        assert!(
            listed.is_empty(),
            "no daemon runs behind these files: {listed:?}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The launcher looks up the state file of its own child while other daemons run. The state file of
    /// another daemon can be a FIFO with no writer, and a read of it never returns, so the lookup must not
    /// read the state files of the others.
    #[test]
    fn the_state_file_of_a_pid_comes_from_the_records_alone() {
        let base = scratch("state-of-pid");
        let fifo = base.join("other.state.json");
        let made = Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo is on PATH on every unix host");
        assert!(made.success(), "the temp dir takes a FIFO");
        let mut other = Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("sleep is on PATH on every unix host");
        let other_daemon =
            ProcessRef::live(other.id()).expect("the child runs, so its start is readable");
        write_record(
            &base,
            "other-one",
            (other_daemon.pid, other_daemon.start),
            &fifo,
        );
        let own_state = base.join("own.state.json");
        write_record(
            &base,
            "own-one",
            (std::process::id(), own_start()),
            &own_state,
        );

        let (sender, found) = mpsc::channel();
        let lookup_base = base.clone();
        std::thread::spawn(move || {
            let _ = sender.send(state_file_of_pid_in(&lookup_base, std::process::id()));
        });
        let result = found.recv_timeout(std::time::Duration::from_secs(5));

        // A writer ends a read that still waits on the FIFO, so the thread of a failed run ends too. With
        // no reader, the open fails at once instead of a wait.
        let _ = rustix::fs::open(
            &fifo,
            rustix::fs::OFlags::WRONLY | rustix::fs::OFlags::NONBLOCK,
            rustix::fs::Mode::empty(),
        );
        let _ = other.kill();
        let _ = other.wait();
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(
            result.ok(),
            Some(Some(own_state)),
            "the lookup returns the state file of its record, whatever the state file of another daemon is"
        );
    }

    #[test]
    fn a_folder_with_no_locks_lists_nothing() {
        let base = std::env::temp_dir().join(format!("session-nolocks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        private_folders(&base);

        assert!(
            discover(&base)
                .expect("the folder is private, so the engine accepts it")
                .is_empty(),
            "a base that has no locks folder has no daemon"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_signal_goes_only_to_the_daemon_that_the_record_names_now() {
        let base = scratch("runs");
        let state = base.join("x.json");
        let own = std::process::id();
        let lock = write_record(&base, "one-two", (own, own_start()), &state);
        let mut live = target("m", "one-two", own);
        live.lock = lock;
        live.start = own_start();
        assert!(
            runs_now(&live),
            "the record names a live process with its start"
        );

        let mut other_pid = live.clone();
        other_pid.pid = own + 1;
        assert!(
            !runs_now(&other_pid),
            "a target whose pid is not the record's is not signalled"
        );

        write_record(&base, "one-two", (own, own_start() + 1), &state);
        assert!(
            !runs_now(&live),
            "a record read again that names another start says gone"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A daemon that ended and a new one that took its pid are 2 daemons. The record of the new one
    /// names a live process, so its own check passes: only the start that discovery read tells them apart.
    #[test]
    fn a_new_daemon_with_the_pid_of_the_discovered_one_is_not_signalled() {
        let base = scratch("reused-pid");
        let state = base.join("x.json");
        let own = std::process::id();
        let lock = write_record(&base, "one-two", (own, own_start()), &state);
        let mut discovered = target("m", "one-two", own);
        discovered.lock = lock;
        discovered.start = own_start() + 1;

        assert!(
            !runs_now(&discovered),
            "the record names a live process with the pid of the target and another start"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_signal_needs_the_same_process_a_pid_above_1_and_a_live_daemon() {
        assert!(
            may_signal((10, 5), (10, 5), DaemonState::Live),
            "the daemon that runs"
        );
        assert!(
            !may_signal((10, 5), (11, 5), DaemonState::Live),
            "a record of another pid"
        );
        assert!(
            !may_signal((10, 5), (10, 6), DaemonState::Live),
            "a record of a new process that took the pid"
        );
        assert!(
            !may_signal((10, 5), (10, 5), DaemonState::Gone),
            "a daemon that is gone"
        );
        assert!(
            !may_signal((10, 5), (10, 5), DaemonState::Unknown),
            "a daemon that may run is not signalled"
        );
        assert!(
            !may_signal((1, 5), (1, 5), DaemonState::Live),
            "init is never signalled"
        );
        assert!(
            !may_signal((0, 5), (0, 5), DaemonState::Live),
            "pid 0 would signal a process group"
        );
    }

    #[test]
    fn owned_by_follows_the_recorded_owner() {
        let own = ProcessRef::live(std::process::id())
            .expect("the test process runs, so its start time is readable");
        let mut daemon = target("aaaa", "one-two", u32::MAX);
        assert!(
            !owned_by(&daemon, own),
            "a daemon that records no owner belongs to no session"
        );
        daemon.ownership.owner = Some(own);
        assert!(
            owned_by(&daemon, own),
            "the session the daemon recorded owns it"
        );
    }

    #[test]
    fn split_owned_partitions_by_pid() {
        let live = vec![
            target("aaaa", "one-two", 10),
            target("bbbb", "three-four", 20),
        ];
        let (owned, other_sessions) = split_owned(live, |target| target.pid == 10);
        assert_eq!(owned.len(), 1, "one live target is owned by this session");
        assert_eq!(owned[0].pid, 10, "the owned target is the one with pid 10");
        assert_eq!(other_sessions, 1, "the other session is counted separately");
    }

    #[test]
    fn select_explicit_matches_full_id_and_prefix() {
        let live = vec![
            target("aaaabbbbccccdddd1111", "one-two", 10),
            target("zzzzyyyyxxxxwwww2222", "three-four", 20),
        ];
        let full = select_explicit(live.clone(), "aaaabbbbccccdddd1111", None);
        assert_eq!(full.len(), 1, "the full nickname selects one target");
        assert_eq!(full[0].pid, 10, "the full selection is the pid 10 target");
        let prefix = select_explicit(live, "aaaabbbbccccddd", None);
        assert_eq!(prefix.len(), 1, "a nickname prefix selects one target");
        assert_eq!(
            prefix[0].pid, 10,
            "the prefix selection is the pid 10 target"
        );
    }

    #[test]
    fn select_explicit_narrows_by_nickname() {
        let live = vec![
            target("aaaa", "one-two", 10),
            target("aaaa", "three-four", 20),
        ];
        let matched = select_explicit(live, "aaaa", Some("three-four"));
        assert_eq!(matched.len(), 1, "a nickname matches its own target");
        assert_eq!(matched[0].pid, 20, "the matched target is pid 20");
    }

    #[test]
    fn select_explicit_no_match_is_empty() {
        let live = vec![target("aaaa", "one-two", 10)];
        assert!(
            select_explicit(live, "none", None).is_empty(),
            "an unknown mesh selects nothing"
        );
    }

    #[test]
    fn a_session_pid_of_init_or_below_names_no_session() {
        for pid in [0, 1] {
            let error = session_anchor(Some(pid), Some(500))
                .expect_err("pid 0 and pid 1 are ancestors of every process")
                .to_string();
            assert!(
                error.contains("init or invalid") && error.contains(&pid.to_string()),
                "the error says which pid and why: {error}"
            );
        }
    }

    #[test]
    fn a_default_anchor_that_is_init_or_unknown_names_no_session() {
        for parent in [None, Some(0), Some(1)] {
            assert!(
                session_anchor(None, parent).is_err(),
                "a parent of {parent:?} would select the daemons of every session"
            );
        }
    }

    #[test]
    fn a_real_session_pid_is_the_anchor_and_the_flag_wins_over_the_parent() {
        let own = std::process::id();
        let parent = process::parent_of(own).expect("the test process has a parent");
        assert_eq!(
            session_anchor(None, Some(parent))
                .expect("a live parent names the session")
                .pid,
            parent,
            "without the flag the parent names the session"
        );
        assert_eq!(
            session_anchor(Some(own), Some(parent))
                .expect("a live pid names the session")
                .pid,
            own,
            "the flag names the session before the parent does"
        );
        assert!(
            session_anchor(Some(u32::MAX), None).is_err(),
            "a pid with no live process names no session"
        );
    }
}
