use std::path::PathBuf;

use anyhow::Result;
use habilis_network::protocol::Nickname;
use habilis_network::runtime::state_file;
use habilis_network::runtime::state_file::{read_identity, read_session_entry};
use habilis_network::util::{process, tuning};

use super::agent_pid::{AgentPid, AgentPidError};
use super::args::{BellCheckOpts, LeaveOpts, SessionOpts, StopProtocol};
use super::discovery::Discovery;
use super::session_key::SessionKey;
use super::target::Target;
use super::{bell, info_response};
use crate::runtime_base;

/// Seconds to wait for a signalled daemon to drop its state file and stop
/// answering its socket before reporting it unconfirmed. Outlasts the engine's
/// own leave budget.
pub(super) const LEAVE_CONFIRM_SECS: u64 = tuning::NODE_LEAVE.as_secs() + 2;

/// Walk every state file under [`runtime_base`](fn@runtime_base) and resolve it to a live
/// daemon or clean it up. Covers both per-mesh files
/// (`<prefix>/<nick>.state.json`) and the CLI-fallback location the skills
/// use (`sessions/<ppid>.json`) — any first-level `*.json`.
fn discover() -> Discovery {
    let Scan { live, stale } = scan();
    for path in &stale {
        let _ = std::fs::remove_file(path);
    }
    Discovery {
        live,
        cleaned: stale.len(),
    }
}

/// The state files that name a live daemon, and the state files of a dead one.
/// It removes nothing, so a read-only command can use it.
struct Scan {
    live: Vec<Target>,
    stale: Vec<PathBuf>,
}

fn scan() -> Scan {
    let mut live = Vec::new();
    let mut stale = Vec::new();
    for path in state_file_paths() {
        let Some(entry) = read_session_entry(&path) else {
            continue;
        };
        let (Some(mesh), Some(pid)) = (entry.mesh, entry.pid) else {
            // A pre-`pid` (old-binary) file: no way to verify or signal its
            // daemon, so it is neither actionable nor safely removable.
            continue;
        };
        if pid_is_a_daemon(pid) {
            live.push(Target {
                owner_pid: entry.owner_pid,
                pubkey: read_identity(&path).pubkey,
                session: read_session_key(&path),
                path,
                mesh,
                name: entry.name,
                nickname: entry.nickname,
                topic: entry.topic,
                pid,
            });
        } else {
            stale.push(path);
        }
    }
    Scan { live, stale }
}

/// Whether the session anchored at `anchor` owns this daemon: the daemon is
/// its descendant, or the daemon named the anchor, or one of its descendants,
/// as its owner.
fn owned_by(target: &Target, anchor: u32) -> bool {
    process::ancestry_contains(target.pid, anchor)
        || target
            .owner_pid
            .is_some_and(|owner| owner == anchor || process::ancestry_contains(owner, anchor))
}

/// Resolve a live session's mesh id from its nickname — for commands that need
/// the session's runtime dir without retyping the mesh id (e.g. `a2a fetch`
/// landing a blob under `<nick>.recv`). `None` if no live session claims it.
pub(crate) fn mesh_for_nickname(nickname: &str) -> Option<String> {
    discover()
        .live
        .into_iter()
        .find(|target| target.nickname.as_deref() == Some(nickname))
        .map(|target| target.mesh)
}

fn state_file_paths() -> Vec<PathBuf> {
    let Ok(mesh_dirs) = std::fs::read_dir(runtime_base()) else {
        return Vec::new();
    };
    let entries = mesh_dirs.flatten().map(|dir_entry| dir_entry.path());
    let dirs = entries.filter(|path| path.is_dir());
    let files = dirs.flat_map(|dir| std::fs::read_dir(dir).into_iter().flatten().flatten());
    let paths = files.map(|file_entry| file_entry.path());
    paths
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect()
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
        .filter(|target| nickname.is_none_or(|wanted| target.nickname.as_deref() == Some(wanted)))
        .collect()
}

/// The `session` key that a managed daemon wrote into its state file.
fn read_session_key(path: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let state: serde_json::Value = serde_json::from_str(&text).ok()?;
    state.get("session")?.as_str().map(str::to_owned)
}

/// Which daemons a command acts on when it names no gossip: those that hold a
/// key, or those that an agent process owns.
enum Selector {
    Key(SessionKey),
    Anchor(u32),
}

impl Selector {
    /// A key wins, then an explicit pid, then the agent that runs this command:
    /// the first ancestor that is not a shell.
    fn resolve(
        session: Option<SessionKey>,
        session_pid: Option<u32>,
    ) -> Result<Self, AgentPidError> {
        match (session, session_pid) {
            (Some(key), _) => Ok(Self::Key(key)),
            (None, Some(pid)) => Ok(Self::Anchor(pid)),
            (None, None) => AgentPid::of_this_process().map(|agent| Self::Anchor(agent.pid())),
        }
    }

    /// An anchor also matches the daemon whose key is that pid, the key that
    /// `--managed` gives, so a daemon is found whether or not its owner is
    /// known.
    fn selects(&self, target: &Target) -> bool {
        match self {
            Self::Key(key) => target.session.as_deref() == Some(key.as_str()),
            Self::Anchor(anchor) => {
                owned_by(target, *anchor)
                    || target.session.as_deref() == Some(anchor.to_string().as_str())
            }
        }
    }

    /// [`Self::selects`], but an anchor skips a daemon that holds the key of
    /// another conversation: the agent owns it, and it is not this stop's
    /// business.
    fn selects_without_foreign_key(&self, target: &Target) -> bool {
        match self {
            Self::Key(_) => self.selects(target),
            Self::Anchor(anchor) => {
                self.selects(target)
                    && target
                        .session
                        .as_deref()
                        .is_none_or(|held| held == anchor.to_string())
            }
        }
    }
}

fn target_json(target: &Target) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("gossip".into(), target.mesh.clone().into());
    if let Some(name) = &target.name {
        obj.insert("name".into(), name.clone().into());
    }
    if let Some(nickname) = &target.nickname {
        obj.insert("nickname".into(), nickname.clone().into());
    }
    if let Some(pubkey) = &target.pubkey {
        obj.insert("pubkey".into(), pubkey.clone().into());
    }
    if let Some(topic) = &target.topic {
        obj.insert("topic".into(), topic.clone().into());
    }
    if let Some(key) = &target.session {
        obj.insert("session".into(), key.clone().into());
    }
    obj.insert("pid".into(), target.pid.into());
    serde_json::Value::Object(obj)
}

/// What a live daemon answered when asked who it is: its mesh, its nickname,
/// and — the part no state file can be trusted for — its own pid.
struct Owner {
    gossip: String,
    nickname: String,
    pid: u32,
}

/// What the probe of every daemon socket found: the daemons that answered, and
/// the sockets that the operating system refused.
struct Owners {
    live: Vec<Owner>,
    denied: Vec<info_response::DeniedSocket>,
}

/// What a probe says about the daemon of one state file.
#[derive(Debug, PartialEq, Eq)]
enum Judgement {
    Confirmed,
    /// The operating system denied the socket, so the daemon can be alive.
    /// Holds the remedy text for the operator.
    Unknown(String),
    Dead,
}

async fn live_owners() -> Owners {
    owners_of(&info_response::live_daemons().await)
}

fn owners_of(daemons: &info_response::Daemons) -> Owners {
    Owners {
        live: daemons
            .live
            .iter()
            .map(|info| Owner {
                gossip: info.gossip.clone(),
                nickname: info.nickname.clone(),
                pid: info.pid,
            })
            .collect(),
        denied: daemons.denied.clone(),
    }
}

/// The reasons why a daemon that a state file names can be alive although the
/// list of sockets neither shows nor denies it: a closed gossip folder hides
/// its sockets from the list, and a stopped daemon never answers. It removes
/// nothing, because `doctor` only reads.
pub(super) async fn hidden_daemons(daemons: &info_response::Daemons) -> Vec<String> {
    let owners = owners_of(daemons);
    let base = runtime_base();
    let mut reasons = Vec::new();
    for target in &scan().live {
        if judge(&owners, &base, target) != Judgement::Dead {
            continue;
        }
        if let Judgement::Unknown(why) = own_socket_verdict(&base, target).await {
            reasons.push(why);
        }
    }
    reasons
}

/// A denied socket is no proof of death, so only a daemon that nothing answers
/// for and no denied socket can hold is dead. The socket of a daemon is named
/// after its nickname.
fn judge(owners: &Owners, base: &std::path::Path, target: &Target) -> Judgement {
    if confirm_owner(&owners.live, target) {
        return Judgement::Confirmed;
    }
    let denied: Option<&info_response::DeniedSocket> = owners
        .denied
        .iter()
        .find(|denied| denies(denied, base, target));
    denied.map_or(Judgement::Dead, |denied| {
        Judgement::Unknown(super::send::denied_message(denied.os_error, &denied.socket))
    })
}

/// The socket of a daemon is `<gossip folder>/<nickname>.ipc.sock`. A denied
/// socket of the same nickname in another gossip folder is someone else's.
fn denies(denied: &info_response::DeniedSocket, base: &std::path::Path, target: &Target) -> bool {
    let folder = habilis_network::util::mesh_runtime_dir(base, &target.mesh);
    match &target.nickname {
        Some(nick) => denied.socket == format!("{}/{nick}.ipc.sock", folder.display()),
        None => std::path::Path::new(&denied.socket).starts_with(&folder),
    }
}

/// What a connect to the one socket of this daemon says, when the list of
/// sockets did not confirm it. The list cannot see a socket in a gossip folder
/// that the operating system closes, so only this connect tells denied from dead.
async fn own_socket_verdict(base: &std::path::Path, target: &Target) -> Judgement {
    let Some(nickname) = &target.nickname else {
        return Judgement::Dead;
    };
    let folder = habilis_network::util::mesh_runtime_dir(base, &target.mesh);
    let socket = folder.join(format!("{nickname}.ipc.sock"));
    match info_response::probe(&socket).await {
        info_response::Probe::Live(info)
            if info.pid == target.pid && info.gossip == target.mesh =>
        {
            Judgement::Confirmed
        }
        info_response::Probe::Live(_) | info_response::Probe::Gone => Judgement::Dead,
        info_response::Probe::Denied(denied) => {
            Judgement::Unknown(super::send::denied_message(denied.os_error, &denied.socket))
        }
        info_response::Probe::Silent => {
            let pid = target.pid;
            Judgement::Unknown(format!(
                "The daemon of <{nickname}> (pid {pid}) did not answer within {} s. If the machine is busy, run leave again. If the daemon is stopped or hangs, run `kill -9 {pid}`, then run leave again.",
                info_response::PROBE_LIMIT.as_secs()
            ))
        }
    }
}

/// A state file names a daemon only while its pid is alive and still runs
/// `agent-gossip`: a dead or reissued pid is not an unknown daemon.
fn pid_is_a_daemon(pid: u32) -> bool {
    process::is_alive(pid) && process::comm_of(pid).as_deref() == Some("agent-gossip")
}

/// Does a live daemon actually answer for this target's mesh *at this pid*?
///
/// Both halves matter. Matching only the mesh would still signal the wrong
/// process when a stale file's pid has been reissued; matching only the pid
/// would signal a live daemon that has nothing to do with the mesh named.
fn confirm_owner(owners: &[Owner], target: &Target) -> bool {
    owners.iter().any(|owner| {
        owner.pid == target.pid
            && owner.gossip == target.mesh
            && target
                .nickname
                .as_ref()
                .is_none_or(|wanted| owner.nickname == *wanted)
    })
}

/// The live daemon already writing `path`, described for an error message, or
/// `None` if the path is free.
///
/// A state file has exactly one writer: the daemon replaces it wholesale on
/// every heartbeat. Two daemons pointed at one path therefore take turns
/// owning it, and everything that resolves identity from that file — the bell,
/// `ready`, `session`, `leave` — follows whichever wrote last, so which agent
/// is deaf flips per heartbeat with nothing to indicate it. The skills derive
/// the path from the agent's parent pid, so two sessions under one parent
/// collide by construction rather than by accident.
///
/// A leftover file from a `SIGKILL`ed daemon is not a collision: nothing
/// answers for it, so the path is free and the new daemon overwrites it.
pub(crate) async fn live_owner_of(path: &std::path::Path) -> Option<String> {
    let entry = read_session_entry(path)?;
    let (mesh, pid) = (entry.mesh?, entry.pid?);
    let nickname = entry.nickname.clone();
    let target = Target {
        path: path.to_path_buf(),
        mesh: mesh.clone(),
        name: entry.name,
        nickname: nickname.clone(),
        pubkey: None,
        topic: entry.topic,
        pid,
        owner_pid: entry.owner_pid,
        session: None,
    };
    if !pid_is_a_daemon(pid) {
        return None;
    }
    let base = runtime_base();
    let mut verdict = judge(&live_owners().await, &base, &target);
    if verdict == Judgement::Dead {
        verdict = own_socket_verdict(&base, &target).await;
    }
    if verdict == Judgement::Dead {
        return None;
    }
    let who = nickname.map_or_else(
        || format!("pid {pid}"),
        |nick| format!("<{nick}> (pid {pid})"),
    );
    Some(describe_owner(&who, &mesh, verdict))
}

/// A daemon that can be alive and that nothing confirms would get a second
/// daemon over its state file, so the start stops on it too. The reason says
/// whether the socket is denied or the daemon is silent.
fn describe_owner(who: &str, mesh: &str, verdict: Judgement) -> String {
    match verdict {
        Judgement::Unknown(why) => format!("{who} on gossip {mesh}. It can be alive. {why}"),
        Judgement::Confirmed | Judgement::Dead => format!("{who} on gossip {mesh}"),
    }
}

pub(crate) async fn leave(options: LeaveOpts) -> Result<()> {
    let LeaveOpts {
        gossip: mesh,
        nickname,
        session_pid,
        session,
    } = options;
    let Discovery { live, cleaned } = discover();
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
        owned_sessions(live, &Selector::resolve(session, session_pid)?)
    };

    let owners = live_owners().await;
    let base = runtime_base();
    let mut left = Vec::new();
    let mut unknown: Vec<(Target, String)> = Vec::new();
    for target in &matched {
        // Confirm the pid still belongs to *this* session before signalling.
        // `discover` accepts any live `agent-gossip` process, which is enough
        // to list a session but not to kill one: a SIGKILLed daemon leaves its
        // state file behind, and once the OS reissues that pid to another
        // daemon, the file points at a stranger. Signalling on the file's word
        // alone terminates that stranger's gossip.
        let mut verdict = judge(&owners, &base, target);
        if verdict == Judgement::Dead {
            verdict = own_socket_verdict(&base, target).await;
        }
        match verdict {
            Judgement::Confirmed => {}
            Judgement::Dead => {
                let _ = std::fs::remove_file(&target.path);
                left.push((target.clone(), false));
                continue;
            }
            // The operating system denied the socket, so the daemon can be
            // alive: keep its state file and do not signal it.
            Judgement::Unknown(why) => {
                unknown.push((target.clone(), why));
                continue;
            }
        }
        // A failed SIGTERM (EPERM/vanished pid) is reported per-entry, not a
        // hard error: the other matches must still be signalled.
        let signalled = process::terminate(target.pid).is_ok();
        left.push((target.clone(), signalled));
    }
    // `confirmed` has to mean the daemon is gone, not that its file is. It
    // removes that file early in shutdown and then keeps serving — still in the
    // mesh, still answering its socket — for another half-second, so waiting on
    // the file alone reported a departure that had not happened. A caller that
    // took it at its word and started a replacement got two daemons on one
    // identity, the new one announcing `joined` before the old one broadcast
    // `left`. Requiring silence on the socket too makes the report agree with
    // the predicate `run_session` refuses to start against.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(LEAVE_CONFIRM_SECS);
    let mut outcomes: Vec<(Target, bool, bool)> = left
        .into_iter()
        .map(|(target, signalled)| (target, signalled, false))
        .collect();
    // A scan of every socket on the host is not free, so it runs only while a signalled daemon can still serve.
    while outcomes
        .iter()
        .any(|(_, signalled, gone)| *signalled && !*gone)
    {
        let still_serving = live_owners().await.live;
        let mut waiting = false;
        for (target, signalled, gone) in &mut outcomes {
            if !*signalled || *gone {
                continue;
            }
            if target.path.exists() || confirm_owner(&still_serving, target) {
                waiting = true;
            } else {
                *gone = true;
            }
        }
        if !waiting || tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let left_json: Vec<serde_json::Value> = outcomes
        .iter()
        .map(|(target, _, gone)| {
            let mut obj = target_json(target);
            obj["confirmed"] = (*gone).into();
            obj
        })
        .collect();
    let unknown_json: Vec<serde_json::Value> = unknown
        .iter()
        .map(|(target, why)| {
            let mut obj = target_json(target);
            obj["reason"] = why.clone().into();
            obj
        })
        .collect();
    let report = serde_json::json!({
        "ok": unknown.is_empty(),
        "left": left_json,
        "unknown": unknown_json,
        "other_sessions": other_sessions,
        "cleaned": cleaned,
    });
    println!("{report}");
    match unknown.first() {
        Some((_, why)) => anyhow::bail!(
            "Leave stopped: the state file of a daemon stays, because the daemon can be alive. {why}"
        ),
        None => Ok(()),
    }
}

pub(crate) fn session(options: &SessionOpts) -> Result<()> {
    let SessionOpts {
        session_pid,
        session,
    } = options;
    let selector = Selector::resolve(session.clone(), *session_pid)?;
    let Discovery { live, cleaned } = discover();
    let (owned, other_sessions) = owned_sessions(live, &selector);

    let sessions: Vec<_> = owned
        .iter()
        .map(|target| {
            let mut json = target_json(target);
            json["bell"] = target
                .nickname
                .as_deref()
                .is_some_and(|nickname| bell::is_armed(&target.mesh, nickname))
                .into();
            json
        })
        .collect();
    let report = serde_json::json!({
        "ok": true,
        "sessions": sessions,
        "other_sessions": other_sessions,
        "cleaned": cleaned,
    });
    println!("{report}");
    Ok(())
}

fn owned_sessions(live: Vec<Target>, selector: &Selector) -> (Vec<Target>, usize) {
    split_owned(live, |target| selector.selects(target))
}

/// The sessions that are serving but have no bell armed. A session still
/// starting up is skipped: its first bell waits for `ready` before it can
/// take the lock.
fn unarmed(
    owned: &[Target],
    is_ready: impl Fn(&Target) -> bool,
    is_armed: impl Fn(&str, &str) -> bool,
) -> Vec<&str> {
    owned
        .iter()
        .filter_map(|target| {
            let nickname = target.nickname.as_deref()?;
            (!is_armed(&target.mesh, nickname) && is_ready(target)).then_some(nickname)
        })
        .collect()
}

fn is_ready(target: &Target) -> bool {
    state_file::read_snapshot(&target.path)
        .ok()
        .flatten()
        .is_some_and(|snapshot| {
            snapshot.ready && super::ready_state_file::ready_is_fresh(snapshot.last_updated)
        })
}

/// The Stop hook's probe. It answers in the hook's JSON protocol
/// and returns whether it blocked, so the caller exits 3 and a shell
/// `bell-check && echo armed` tells the truth. The hook wraps it in `|| true`:
/// a missing binary, or one too old to know this command, never blocks a
/// turn, and the harness still reads the JSON. agy wants a JSON object from
/// every hook, so it gets `{}` whenever the check does not refuse the stop.
pub(crate) fn bell_check(options: &BellCheckOpts) -> bool {
    let blocked = check_bells(options);
    if !blocked && options.protocol == StopProtocol::Antigravity {
        println!("{{}}");
    }
    blocked
}

fn check_bells(options: &BellCheckOpts) -> bool {
    let BellCheckOpts {
        session_pid,
        session,
        grace_ms,
        protocol,
    } = options;
    let (grace_ms, protocol) = (*grace_ms, *protocol);
    let conversation = if protocol == StopProtocol::Antigravity {
        let stop = read_stop(std::io::stdin().lock());
        if !stop.may_be_refused {
            return false;
        }
        stop.conversation
    } else {
        None
    };
    let owned = match scope_of_check(discover().live, session.clone(), *session_pid, conversation) {
        Ok(owned) => owned,
        Err(error) => {
            eprintln!("agent-gossip bell-check: {error}");
            return false;
        }
    };
    // A bell re-armed in the same breath as the turn ends may not hold its
    // lock yet.
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(grace_ms);
    loop {
        let missing = unarmed(&owned, is_ready, bell::is_armed);
        if missing.is_empty() {
            return false;
        }
        if std::time::Instant::now() >= deadline {
            let reason = format!(
                "gossip bell not armed for {}: run the Receive loop (poll + re-arm) before ending the turn",
                missing.join(", ")
            );
            println!("{}", stop_decision(protocol, &reason));
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// The daemons that a Stop hook answers for. A key that the caller names is
/// final. A conversation id from agy is a key too, but when no daemon holds it
/// the hook falls back to the daemons that the agent owns: a hook that finds
/// nothing must not leave the gossip deaf with no warning.
fn scope_of_check(
    live: Vec<Target>,
    session: Option<SessionKey>,
    session_pid: Option<u32>,
    conversation: Option<SessionKey>,
) -> Result<Vec<Target>, AgentPidError> {
    if session.is_some() {
        let (owned, _) = owned_sessions(live, &Selector::resolve(session, session_pid)?);
        return Ok(owned);
    }
    if let Some(key) = conversation {
        let by_key = Selector::Key(key);
        let (held, others): (Vec<Target>, Vec<Target>) =
            live.into_iter().partition(|target| by_key.selects(target));
        if !held.is_empty() {
            return Ok(held);
        }
        let anchor = Selector::resolve(None, session_pid)?;
        let (owned, _) = split_owned(others, |target| anchor.selects_without_foreign_key(target));
        return Ok(owned);
    }
    let (owned, _) = owned_sessions(live, &Selector::resolve(None, session_pid)?);
    Ok(owned)
}

fn stop_decision(protocol: StopProtocol, reason: &str) -> serde_json::Value {
    let decision = match protocol {
        StopProtocol::ClaudeCode => "block",
        StopProtocol::Antigravity => "continue",
    };
    serde_json::json!({ "decision": decision, "reason": reason })
}

/// What the hook reads from an agy Stop payload.
struct StopPayload {
    /// Whether the hook may refuse this stop (see [`read_stop`]).
    may_be_refused: bool,
    /// The id of the conversation that is stopping: the key of its session.
    conversation: Option<SessionKey>,
}

/// Read an agy Stop payload and say whether the hook may refuse it: the first
/// stop at the normal end of a turn. A turn that a hook already continued
/// would loop, and a cancel, an error or a limit is not the agent's to
/// override. A payload that cannot prove a normal end counts as not refusable.
/// agy keeps the hook's stdin open, so only the first JSON value is read, not
/// the whole stream.
fn read_stop(payload: impl std::io::Read) -> StopPayload {
    let mut values =
        serde_json::Deserializer::from_reader(payload).into_iter::<serde_json::Value>();
    let Some(Ok(stop)) = values.next() else {
        return StopPayload {
            may_be_refused: false,
            conversation: None,
        };
    };
    let reason = stop
        .get("terminationReason")
        .and_then(serde_json::Value::as_str);
    let continued = stop
        .get("continuationActive")
        .and_then(serde_json::Value::as_bool);
    let named = stop
        .get("conversationId")
        .and_then(serde_json::Value::as_str);
    let conversation: Option<SessionKey> = named.and_then(|id| id.parse().ok());
    StopPayload {
        may_be_refused: reason == Some("NO_TOOL_CALL") && continued != Some(true),
        conversation,
    }
}

#[cfg(test)]
mod tests {
    use habilis_network::protocol::{Mesh, MeshConfig, MeshName, Seed};
    use habilis_network::util::process;

    use super::{
        Judgement, Owner, Owners, Selector, Target, confirm_owner, describe_owner, judge,
        own_socket_verdict, owned_by, pid_is_a_daemon, read_stop, scope_of_check, select_explicit,
        split_owned, stop_decision, target_json, unarmed,
    };
    use crate::cli::args::StopProtocol;
    use crate::cli::info_response::DeniedSocket;
    use crate::cli::send;
    use crate::cli::session_key::SessionKey;

    fn target(mesh: &str, nickname: &str, pid: u32) -> Target {
        Target {
            path: std::path::PathBuf::from("/nonexistent"),
            mesh: mesh.to_owned(),
            name: Some("cool-team".to_owned()),
            nickname: Some(nickname.to_owned()),
            pubkey: None,
            topic: None,
            pid,
            owner_pid: None,
            session: None,
        }
    }

    /// Claude Code stops a turn on `block`, agy on `continue`: the same
    /// refusal in two protocols, so each one gets its own word.
    #[test]
    fn stop_decision_speaks_each_harness_protocol() {
        let claude = stop_decision(StopProtocol::ClaudeCode, "no bell");
        assert_eq!(
            claude,
            serde_json::json!({ "decision": "block", "reason": "no bell" }),
            "Claude Code refuses the stop with `block`"
        );
        let agy = stop_decision(StopProtocol::Antigravity, "no bell");
        assert_eq!(
            agy,
            serde_json::json!({ "decision": "continue", "reason": "no bell" }),
            "agy refuses the stop with `continue`"
        );
    }

    /// agy runs the Stop hook for every end of an execution loop, not only a
    /// finished turn. `continue` after a cancel, an error or a limit would keep
    /// an agent running that the user or the harness just stopped, and after a
    /// refusal that agy already followed it would loop for ever.
    #[test]
    fn stop_may_be_refused_only_on_a_first_normal_end_of_turn() {
        let stop = |reason: &str, active: bool| {
            format!(
                r#"{{"hookEventName":"Stop","terminationReason":"{reason}","continuationActive":{active}}}"#
            )
        };
        let may = |payload: String| read_stop(payload.as_bytes()).may_be_refused;
        assert!(
            may(stop("NO_TOOL_CALL", false)),
            "a normal first stop is checked"
        );
        assert!(
            !may(stop("NO_TOOL_CALL", true)),
            "a continued turn is not refused again"
        );
        for reason in [
            "USER_CANCELED",
            "ERROR",
            "MAX_INVOCATIONS",
            "MAX_FORCED_INVOCATIONS",
        ] {
            assert!(
                !may(stop(reason, false)),
                "{reason} must never be answered with continue"
            );
        }
        assert!(
            !read_stop(&b""[..]).may_be_refused,
            "no payload cannot prove a normal end"
        );
        assert!(
            !read_stop(&b"not json"[..]).may_be_refused,
            "an unreadable payload cannot prove a normal end"
        );
    }

    /// A stdin that holds one payload and then stays open: a read past it
    /// times out instead of returning the end of the stream.
    struct OpenStdin<'bytes>(&'bytes [u8]);

    impl std::io::Read for OpenStdin<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            if self.0.is_empty() {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            let count = self.0.len().min(buffer.len());
            buffer[..count].copy_from_slice(&self.0[..count]);
            self.0 = &self.0[count..];
            Ok(count)
        }
    }

    /// agy keeps the hook's stdin open until the hook answers, so waiting for
    /// the end of the stream would stall the answer for the whole timeout.
    #[test]
    fn stop_payload_is_read_without_waiting_for_the_stream_to_end() {
        let payload = br#"{"terminationReason":"NO_TOOL_CALL","continuationActive":false}"#;
        assert!(
            read_stop(OpenStdin(payload)).may_be_refused,
            "the first JSON value is the whole payload, before any end of stream"
        );
    }

    fn keyed(nickname: &str, pid: u32, key: &str) -> Target {
        Target {
            session: Some(key.to_owned()),
            ..target("m", nickname, pid)
        }
    }

    fn key(raw: &str) -> SessionKey {
        raw.parse()
            .expect("a test key is a literal of the allowed characters")
    }

    fn nicknames(targets: &[Target]) -> Vec<&str> {
        targets
            .iter()
            .filter_map(|target| target.nickname.as_deref())
            .collect()
    }

    #[test]
    fn a_key_selects_only_the_daemon_that_holds_it() {
        let selector = Selector::Key(key("conv-1"));
        assert!(
            selector.selects(&keyed("mine", 11, "conv-1")),
            "the holder of the key is selected"
        );
        assert!(
            !selector.selects(&keyed("other", 12, "conv-2")),
            "another key is not selected"
        );
        assert!(
            !selector.selects(&target("m", "plain", 13)),
            "a daemon with no key is not selected"
        );
    }

    /// `--managed` names the files after the agent pid, so an anchor finds the
    /// daemon whose key is that pid even when no ancestry links them.
    #[test]
    fn an_anchor_also_selects_the_daemon_whose_key_is_that_pid() {
        let selector = Selector::Anchor(4_000_000);
        assert!(
            selector.selects(&keyed("pid-keyed", 21, "4000000")),
            "the pid key matches the anchor"
        );
        assert!(
            !selector.selects(&keyed("other", 22, "4000001")),
            "another pid key does not match"
        );
    }

    fn live() -> Vec<Target> {
        vec![
            keyed("held", 31, "conv-1"),
            keyed("agents", 32, "4000000"),
            keyed("stranger", 33, "conv-9"),
        ]
    }

    /// The agent reads `session` to learn its key, and a leave report shows which
    /// session each daemon left.
    #[test]
    fn the_target_json_carries_the_session_key() {
        let json = target_json(&keyed("held", 31, "conv-1"));
        assert_eq!(
            json["session"], "conv-1",
            "the key of a daemon is part of what `session` and `leave` print: {json}"
        );
        let unkeyed = target_json(&target("m", "plain", 32));
        assert!(
            unkeyed.get("session").is_none(),
            "a daemon with no key prints none: {unkeyed}"
        );
    }

    #[test]
    fn a_named_key_is_final_even_when_the_hook_has_a_conversation() {
        let scoped = scope_of_check(
            live(),
            Some(key("conv-9")),
            Some(4_000_000),
            Some(key("conv-1")),
        )
        .expect("an explicit key needs no walk");
        assert_eq!(nicknames(&scoped), ["stranger"], "the flag wins");
    }

    #[test]
    fn a_conversation_that_a_daemon_holds_selects_that_daemon() {
        let scoped = scope_of_check(live(), None, Some(4_000_000), Some(key("conv-1")))
            .expect("an explicit pid needs no walk");
        assert_eq!(nicknames(&scoped), ["held"], "the conversation is the key");
    }

    /// A conversation that no daemon holds must not leave the gossip deaf: the
    /// hook checks the daemons of the agent that hold no key or the pid key. A
    /// daemon of another conversation under the same agent is not its business:
    /// a self subagent has its own conversation id and the same parent pid.
    #[test]
    fn a_conversation_with_no_daemon_falls_back_to_the_daemons_with_no_other_key() {
        let owned_by_agent = |nickname: &str, pid: u32, session: Option<&str>| Target {
            owner_pid: Some(4_000_000),
            session: session.map(str::to_owned),
            ..target("m", nickname, pid)
        };
        let mut daemons = live();
        daemons.push(owned_by_agent("other-conversation", 34, Some("conv-7")));
        daemons.push(owned_by_agent("keyless", 35, None));

        let scoped = scope_of_check(daemons, None, Some(4_000_000), Some(key("unheld")))
            .expect("an explicit pid needs no walk");

        assert_eq!(
            nicknames(&scoped),
            ["agents", "keyless"],
            "a daemon that holds another conversation key must not refuse this stop"
        );
    }

    #[test]
    fn no_conversation_means_the_agent() {
        let scoped = scope_of_check(live(), None, Some(4_000_000), None)
            .expect("an explicit pid needs no walk");
        assert_eq!(nicknames(&scoped), ["agents"], "the claude-code path");
    }

    fn owners(live: Vec<Owner>, denied: &[(&str, i32)]) -> Owners {
        Owners {
            live,
            denied: denied
                .iter()
                .map(|&(socket, os_error)| DeniedSocket {
                    socket: socket.to_owned(),
                    os_error: Some(os_error),
                })
                .collect(),
        }
    }

    fn base() -> std::path::PathBuf {
        std::path::PathBuf::from("/tmp/agent-gossip-1")
    }

    fn socket_of(mesh: &str, nickname: &str) -> String {
        let folder = habilis_network::util::mesh_runtime_dir(&base(), mesh);
        format!("{}/{nickname}.ipc.sock", folder.display())
    }

    #[test]
    fn a_live_answer_confirms_the_daemon() {
        let live = vec![Owner {
            gossip: "aaaa".to_owned(),
            nickname: "one-two".to_owned(),
            pid: 10,
        }];
        assert_eq!(
            judge(&owners(live, &[]), &base(), &target("aaaa", "one-two", 10)),
            Judgement::Confirmed,
            "a daemon that answers for its mesh and pid is the one named"
        );
    }

    #[test]
    fn a_denied_socket_of_the_daemon_is_unknown_and_not_dead() {
        let socket = socket_of("aaaa", "one-two");
        let denied = [(socket.as_str(), 1)];
        let verdict = judge(
            &owners(Vec::new(), &denied),
            &base(),
            &target("aaaa", "one-two", 10),
        );
        assert!(
            matches!(&verdict, Judgement::Unknown(why) if why.contains("BypassSandbox true")),
            "a denied socket can hide a live daemon, so `leave` must not delete its state file: {verdict:?}"
        );
    }

    #[test]
    fn a_denied_socket_of_another_daemon_does_not_save_a_dead_one() {
        let socket = socket_of("aaaa", "other-nick");
        let denied = [(socket.as_str(), 1)];
        assert_eq!(
            judge(
                &owners(Vec::new(), &denied),
                &base(),
                &target("aaaa", "one-two", 10)
            ),
            Judgement::Dead,
            "a stale state file stays removable when the denial is for someone else"
        );
    }

    #[test]
    fn a_denied_socket_of_the_same_nickname_in_another_gossip_is_not_ours() {
        let socket = socket_of("bbbb", "one-two");
        let denied = [(socket.as_str(), 1)];
        assert_eq!(
            judge(
                &owners(Vec::new(), &denied),
                &base(),
                &target("aaaa", "one-two", 10)
            ),
            Judgement::Dead,
            "a nickname is unique only inside one gossip folder"
        );
    }

    #[test]
    fn no_answer_and_no_denial_is_dead() {
        assert_eq!(
            judge(
                &owners(Vec::new(), &[]),
                &base(),
                &target("aaaa", "one-two", 10)
            ),
            Judgement::Dead,
            "nothing answers and nothing is denied"
        );
    }

    /// A short base under `/tmp`: a socket path has a hard length limit, and the
    /// temp folder of macOS is too long for it.
    fn scratch_base(name: &str) -> std::path::PathBuf {
        std::path::PathBuf::from(format!("/tmp/ag-{name}-{}", std::process::id()))
    }

    fn mesh_id() -> String {
        Mesh::try_new(
            Seed::new([1u8; 32]),
            MeshName::try_new("t").expect("the test literal is a valid mesh name"),
            MeshConfig::loopback(),
        )
        .expect("a mesh without a secret")
        .to_string()
    }

    /// A gossip folder that the operating system closes hides every socket in
    /// it from the list, and a live daemon can sit there. The connect to the
    /// daemon's own socket is denied, and that is not death.
    #[tokio::test]
    async fn a_closed_gossip_folder_is_unknown_and_not_dead() {
        use std::os::unix::fs::PermissionsExt as _;
        let base = scratch_base("own-closed");
        let mesh = mesh_id();
        let folder = habilis_network::util::mesh_runtime_dir(&base, &mesh);
        std::fs::create_dir_all(&folder).expect("the scratch folder is writable");
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o000))
            .expect("the scratch folder can be closed");
        let blocked = std::fs::read_dir(&folder).is_err();
        let verdict = own_socket_verdict(&base, &target(&mesh, "one-two", 10)).await;
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700))
            .expect("the scratch folder can be opened");
        std::fs::remove_dir_all(&base).expect("the scratch folder is removed");
        if !blocked {
            eprintln!("skipped: this user reads a folder of mode 000 (root), so nothing is denied");
            return;
        }
        assert!(
            matches!(&verdict, Judgement::Unknown(why) if why.contains("permissions")),
            "a closed folder can hide a live daemon, so `leave` must not delete its state file: {verdict:?}"
        );
    }

    #[tokio::test]
    async fn a_gossip_folder_with_no_socket_is_dead() {
        let base = scratch_base("own-empty");
        let mesh = mesh_id();
        let folder = habilis_network::util::mesh_runtime_dir(&base, &mesh);
        std::fs::create_dir_all(&folder).expect("the scratch folder is writable");
        let verdict = own_socket_verdict(&base, &target(&mesh, "one-two", 10)).await;
        std::fs::remove_dir_all(&base).expect("the scratch folder is removed");
        assert_eq!(
            verdict,
            Judgement::Dead,
            "no socket at the path of the daemon means no daemon"
        );
    }

    /// A daemon that answers `Info` on its own socket, as the real one does: it
    /// reads the request to the end of the line and writes one JSON line.
    fn answer_info_on(base: &std::path::Path, mesh: &str, nickname: &str, pid: u32) {
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
        let folder = habilis_network::util::mesh_runtime_dir(base, mesh);
        std::fs::create_dir_all(&folder).expect("the scratch folder is writable");
        let listener = tokio::net::UnixListener::bind(folder.join(format!("{nickname}.ipc.sock")))
            .expect("the socket path is free and short");
        let reply = format!(
            r#"{{"gossip":"{mesh}","name":"t","nickname":"{nickname}","peer_count":0,"pid":{pid}}}"#
        );
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("the test connects once");
            let (read_half, mut write_half) = stream.into_split();
            let mut request = String::new();
            BufReader::new(read_half)
                .read_line(&mut request)
                .await
                .expect("the request is one line");
            write_half
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .expect("the reply is written");
        });
    }

    /// The list of sockets can miss a live daemon that answers late. The daemon
    /// itself tells its pid on its own socket, and that settles it.
    #[tokio::test]
    async fn a_daemon_that_answers_on_its_own_socket_with_the_pid_is_confirmed() {
        let base = scratch_base("own-live");
        let mesh = mesh_id();
        answer_info_on(&base, &mesh, "one-two", 10);
        let verdict = own_socket_verdict(&base, &target(&mesh, "one-two", 10)).await;
        std::fs::remove_dir_all(&base).expect("the scratch folder is removed");
        assert_eq!(
            verdict,
            Judgement::Confirmed,
            "a daemon that names this pid on its own socket is the one the state file names"
        );
    }

    /// A reissued pid: the state file names a pid that is gone, and a newer
    /// daemon of the same nickname answers on the socket with its own pid.
    #[tokio::test]
    async fn a_daemon_that_answers_with_another_pid_is_not_the_one_in_the_file() {
        let base = scratch_base("own-other");
        let mesh = mesh_id();
        answer_info_on(&base, &mesh, "one-two", 99);
        let verdict = own_socket_verdict(&base, &target(&mesh, "one-two", 10)).await;
        std::fs::remove_dir_all(&base).expect("the scratch folder is removed");
        assert_eq!(
            verdict,
            Judgement::Dead,
            "the daemon of the file has another pid, so the file is stale"
        );
    }

    /// A daemon that accepts the connect and never answers, as a stopped or
    /// hung one does. `leave` must not signal it on a guess, so the reason has to
    /// give the operator the two ways out.
    #[tokio::test]
    async fn a_daemon_that_never_answers_is_unknown_and_the_reason_names_the_way_out() {
        let base = scratch_base("own-silent");
        let mesh = mesh_id();
        let folder = habilis_network::util::mesh_runtime_dir(&base, &mesh);
        std::fs::create_dir_all(&folder).expect("the scratch folder is writable");
        let listener = tokio::net::UnixListener::bind(folder.join("one-two.ipc.sock"))
            .expect("the socket path is free and short");
        let holder = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("the test connects once");
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            drop(stream);
        });
        let verdict = own_socket_verdict(&base, &target(&mesh, "one-two", 4242)).await;
        holder.abort();
        std::fs::remove_dir_all(&base).expect("the scratch folder is removed");
        let Judgement::Unknown(why) = verdict else {
            panic!("a daemon that accepts and never answers can be alive: {verdict:?}");
        };
        assert!(
            why.contains("pid 4242")
                && why.contains("kill -9 4242")
                && why.contains("run leave again"),
            "the reason must name the pid, the kill and the retry: {why}"
        );
    }

    #[test]
    fn the_start_error_says_whether_the_socket_is_denied_or_the_daemon_is_silent() {
        let denied = Judgement::Unknown(send::denied_message(Some(1), "/tmp/x.sock"));
        let silent =
            Judgement::Unknown("The daemon of <a-b> (pid 7) did not answer within 2 s.".to_owned());
        let confirmed = describe_owner("<a-b> (pid 7)", "hash", Judgement::Confirmed);
        assert_eq!(
            confirmed, "<a-b> (pid 7) on gossip hash",
            "a start error for a confirmed daemon needs no remedy text"
        );
        assert!(
            describe_owner("<a-b> (pid 7)", "hash", denied).contains("denied access"),
            "the operator must learn that the operating system, not the daemon, closed the door"
        );
        let text = describe_owner("<a-b> (pid 7)", "hash", silent);
        assert!(
            text.contains("did not answer") && !text.contains("denied"),
            "a remedy for a denied socket would mislead the operator of a busy daemon: {text}"
        );
    }

    #[test]
    fn a_pid_that_is_dead_or_no_daemon_is_not_an_unknown_daemon() {
        assert!(
            !pid_is_a_daemon(4_000_000),
            "a pid that no process holds names no daemon"
        );
        assert!(
            !pid_is_a_daemon(std::process::id()),
            "a live process that is no agent-gossip daemon names no daemon: the pid was reissued"
        );
    }

    #[test]
    fn the_stop_payload_carries_the_conversation_as_a_key() {
        let payload =
            |id: &str| format!(r#"{{"terminationReason":"NO_TOOL_CALL","conversationId":"{id}"}}"#);
        let stop = read_stop(payload("4af5-bd0c").as_bytes());
        assert_eq!(
            stop.conversation.map(String::from),
            Some("4af5-bd0c".to_owned()),
            "a conversation id is a key"
        );
        let unsafe_id = read_stop(payload("../x").as_bytes());
        assert!(
            unsafe_id.conversation.is_none(),
            "an id that is no valid key names no session"
        );
        let absent = read_stop(br#"{"terminationReason":"NO_TOOL_CALL"}"#.as_slice());
        assert!(absent.conversation.is_none(), "no id, no key");
    }

    #[test]
    fn unarmed_skips_unready_and_armed_sessions() {
        let mut anonymous = target("m4", "x", 4);
        anonymous.nickname = None;
        let owned = [
            target("m1", "armed", 1),
            target("m2", "starting", 2),
            target("m3", "deaf", 3),
            anonymous,
        ];
        let missing = unarmed(
            &owned,
            |target| target.pid != 2,
            |_, nickname| nickname == "armed",
        );
        assert_eq!(missing, ["deaf"], "only the deaf session is missing a bell");
    }

    /// The scenario that reissued pids create, and the reason `leave` cannot
    /// act on a state file's word alone.
    ///
    /// Daemon A (mesh `aaaa`, pid 10) dies by SIGKILL, so its file survives
    /// with pid 10 still written in it. The OS hands pid 10 to daemon B, on
    /// mesh `bbbb`. `discover` accepts the stale entry as live — the pid is
    /// alive and the process really is called `agent-gossip` — so `leave
    /// --gossip aaaa` used to SIGTERM daemon B, a gossip it was never asked
    /// about, and then report `confirmed: false` because A's orphan file was
    /// never going to disappear.
    #[test]
    fn a_reissued_pid_is_not_confirmed_as_the_owner() {
        let owners = vec![Owner {
            gossip: "bbbb".to_owned(),
            nickname: "three-four".to_owned(),
            pid: 10,
        }];

        // The stale entry: right pid, wrong gossip. Nobody answers for `aaaa`.
        assert!(
            !confirm_owner(&owners, &target("aaaa", "one-two", 10)),
            "a live daemon on another gossip must not stand in for this one"
        );
        // The daemon that does answer for its own gossip is confirmed.
        assert!(
            confirm_owner(&owners, &target("bbbb", "three-four", 10)),
            "a session owned by the caller is confirmed"
        );
        // Right gossip, but the pid moved on: also not ours to signal.
        assert!(
            !confirm_owner(&owners, &target("bbbb", "three-four", 11)),
            "a matching gossip at a different pid is a different process"
        );
        // A nickname that disagrees rules it out even with mesh and pid equal,
        // which is what separates two daemons sharing one state-file path.
        assert!(
            !confirm_owner(&owners, &target("bbbb", "someone-else", 10)),
            "a session of another owner is not confirmed"
        );
    }

    #[test]
    fn owned_by_follows_the_recorded_owner() {
        let own = std::process::id();
        let parent = process::parent_of(own).expect("test process has a parent");
        let mut detached = target("aaaa", "one-two", u32::MAX);
        assert!(
            !owned_by(&detached, own),
            "a detached session was never claimed, so no pid can own it"
        );
        detached.owner_pid = Some(own);
        assert!(owned_by(&detached, own), "the owner itself");
        assert!(owned_by(&detached, parent), "an ancestor of the owner");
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
}
