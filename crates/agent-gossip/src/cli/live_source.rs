use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_gossip_topology::source::Source;
use agent_gossip_topology::topology::Topology;
use anyhow::{Context as _, Result};
use chrono::Local;
use habilis_network::protocol::{AuthorKey, MeshId, Nickname};
use serde_json::Value;
use tokio::runtime::Builder;
use tokio::task::JoinHandle;

use super::send;
use crate::a2a::ipc_command::IpcCommand;
use crate::a2a::poll_read::PollRead;
use crate::a2a::telemetry_asks::BATCH_MAX;
use crate::a2a::telemetry_report;
use crate::a2a::telemetry_report::TelemetryReport;
use crate::live_topology::{LiveTopology, Moment, Replies, Viewer, clock_of, pings_of};

/// How long from one round of questions to the next.
const ROUND_EVERY: Duration = Duration::from_secs(2);
/// A ping goes to every peer and back, so it is rare.
const PING_EVERY: Duration = Duration::from_secs(15);
/// How long from one round of task questions to the next.
const TELEMETRY_EVERY: Duration = Duration::from_secs(5);
/// How long one such round may take, all its batches together. A peer that is not reached in it
/// counts as one that does not answer.
const TELEMETRY_WAIT: Duration = Duration::from_secs(4);
/// A daemon that takes longer for one answer counts as one that does not answer.
const ANSWER_WAIT: Duration = Duration::from_secs(5);
/// How long the first snapshot may take.
const FIRST_WAIT: Duration = Duration::from_secs(15);

/// The newest topology that the screen did not take yet, so that no queue grows.
type Latest = Arc<Mutex<Option<Topology>>>;

/// The daemon of the screen, asked on a thread of its own: the screen never waits for it.
pub(super) struct LiveSource {
    latest: Latest,
}

impl Source for LiveSource {
    fn poll(&mut self) -> Option<Topology> {
        let mut latest = self
            .latest
            .lock()
            .expect("a lock with no code that can panic is not poisoned");
        latest.take()
    }
}

/// The daemon to ask.
pub(super) struct Daemon {
    pub(super) mesh: MeshId,
    pub(super) name: String,
    pub(super) nickname: Nickname,
    pub(super) pubkey: String,
}

impl LiveSource {
    /// Start to ask `daemon`, and give the source with its first topology.
    pub(super) fn start(daemon: Daemon) -> Result<(Topology, Self)> {
        let latest = Latest::default();
        let shared = Arc::clone(&latest);
        let (first_tx, first_rx) = mpsc::channel();
        let runtime = Builder::new_current_thread().enable_all().build()?;
        std::thread::spawn(move || runtime.block_on(watch(daemon, &shared, &first_tx)));
        let first = first_rx
            .recv_timeout(FIRST_WAIT)
            .context("the daemon of the screen did not answer")?;
        Ok((first, Self { latest }))
    }
}

/// What the rounds keep from one to the next.
struct Watch {
    daemon: Daemon,
    live: LiveTopology,
    started: Instant,
    /// The newest event that the screen read.
    cursor: u64,
    replies: Replies,
}

async fn watch(daemon: Daemon, latest: &Latest, first: &mpsc::Sender<Topology>) {
    let viewer = Viewer {
        gossip: daemon.name.clone(),
        tells_labels: telemetry_report::labels_shown(&daemon.mesh),
        nickname: daemon.nickname.as_str().to_owned(),
        pubkey: daemon.pubkey.clone(),
        clock: local_clock,
    };
    let mut watch = Watch {
        live: LiveTopology::new(viewer),
        daemon,
        started: Instant::now(),
        cursor: 0,
        replies: Replies::default(),
    };
    let mut ping: Option<JoinHandle<Option<Value>>> = None;
    let mut pinged: Option<Instant> = None;
    let mut shown: Option<(Topology, Instant)> = None;
    let mut told: Option<JoinHandle<HashMap<String, TelemetryReport>>> = None;
    let mut asked: Option<Asked> = None;
    loop {
        if told.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(done) = told.take()
            && let Ok(reports) = done.await
        {
            watch.replies.telemetry = reports;
        }
        let keys = watch.live_keys();
        if told.is_none() && is_due(asked.as_ref(), &keys) {
            asked = Some(Asked {
                at: Instant::now(),
                keys: keys.iter().copied().collect(),
            });
            told = Some(tokio::spawn(asked_telemetry(
                watch.daemon.mesh.clone(),
                watch.daemon.nickname.clone(),
                keys,
            )));
        }
        if ping.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(done) = ping.take()
            && let Ok(Some(reply)) = done.await
        {
            watch.replies.pings = pings_of(&reply);
        }
        if ping.is_none() && pinged.is_none_or(|at| at.elapsed() >= PING_EVERY) {
            pinged = Some(Instant::now());
            ping = Some(tokio::spawn(asked_ping(
                watch.daemon.mesh.clone(),
                watch.daemon.nickname.clone(),
            )));
        }
        match watch.round().await {
            Ok(topology) => {
                let _ = first.send(topology.clone());
                publish(latest, topology.clone());
                shown = Some((topology, Instant::now()));
            }
            Err(error) => {
                tracing::debug!(target: "agent_gossip::a2a", %error, "the screen got no answer");
                if let Some((topology, at)) = &shown {
                    let mut old = topology.clone();
                    old.lose(i32::try_from(at.elapsed().as_secs()).unwrap_or(i32::MAX));
                    publish(latest, old);
                }
            }
        }
        tokio::time::sleep(ROUND_EVERY).await;
    }
}

/// The last round of task questions.
struct Asked {
    at: Instant,
    /// The live members of that round, so no more than the roster holds.
    keys: HashSet<AuthorKey>,
}

/// A peer that the last round did not ask is asked at once, so that its links show.
fn is_due(last: Option<&Asked>, keys: &[AuthorKey]) -> bool {
    !keys.is_empty()
        && last.is_none_or(|last| {
            last.at.elapsed() >= TELEMETRY_EVERY || keys.iter().any(|key| !last.keys.contains(key))
        })
}

fn publish(latest: &Latest, topology: Topology) {
    *latest
        .lock()
        .expect("a lock with no code that can panic is not poisoned") = Some(topology);
}

/// A ping answers when its window closes, so it runs beside the rounds.
async fn asked_ping(mesh: MeshId, nickname: Nickname) -> Option<Value> {
    let command = IpcCommand::Ping { mesh, wait: true };
    let answer = send::send(&command, &nickname).await.ok()?;
    serde_json::from_str(&answer).ok()
}

/// Ask all of `keys`, batch by batch, so that the daemon keeps room for other calls.
async fn asked_telemetry(
    mesh: MeshId,
    nickname: Nickname,
    keys: Vec<AuthorKey>,
) -> HashMap<String, TelemetryReport> {
    let deadline = tokio::time::Instant::now() + TELEMETRY_WAIT;
    let mut reports = HashMap::new();
    for batch in keys.chunks(BATCH_MAX) {
        let command = IpcCommand::Telemetry {
            mesh: mesh.clone(),
            keys: batch.to_vec(),
        };
        let sent = send::send(&command, &nickname);
        let Ok(Ok(answer)) = tokio::time::timeout_at(deadline, sent).await else {
            break;
        };
        reports.extend(reports_of(&answer));
    }
    reports
}

fn reports_of(answer: &str) -> Vec<(String, TelemetryReport)> {
    let answer: Value = serde_json::from_str(answer).unwrap_or_default();
    let peers = answer["peers"].as_array().into_iter().flatten();
    let reports = peers.filter_map(|peer| {
        let key = peer["key"].as_str()?;
        let report = serde_json::from_value(peer["report"].clone()).ok()?;
        Some((key.to_owned(), report))
    });
    reports.collect()
}

fn local_clock(unix: u64) -> String {
    clock_of(unix, &Local)
}

impl Watch {
    /// The peers to ask about their tasks: a quiet one does not answer.
    fn live_keys(&self) -> Vec<AuthorKey> {
        let rows = self.replies.peers["peers"].as_array().into_iter().flatten();
        let live = rows.filter(|row| row["quiet"] != true);
        let keys = live.filter_map(|row| row["pubkey"].as_str());
        keys.filter_map(AuthorKey::decode_hex).collect()
    }

    async fn ask(&self, command: IpcCommand) -> Result<Value> {
        let answer = tokio::time::timeout(ANSWER_WAIT, send::send(&command, &self.daemon.nickname))
            .await
            .context("the daemon is slow")??;
        let answer: Value = serde_json::from_str(&answer)?;
        anyhow::ensure!(answer["ok"] != false, "the daemon refused: {answer}");
        Ok(answer)
    }

    async fn round(&mut self) -> Result<Topology> {
        let mesh = || self.daemon.mesh.clone();
        let peers = self.ask(IpcCommand::Peers { mesh: mesh() }).await?;
        let topology = self.ask(IpcCommand::Topology { mesh: mesh() }).await?;
        let meta = self.ask(IpcCommand::MetaGet { mesh: mesh() }).await?;
        let read = PollRead::Peek {
            after: Some(self.cursor),
            long: false,
        };
        let events = self.ask(IpcCommand::Poll { mesh: mesh(), read }).await?;
        let newest = events.as_array().into_iter().flatten();
        let newest = newest.filter_map(|event| event["seq"].as_u64()).max();
        self.cursor = newest.unwrap_or(self.cursor);
        self.replies = Replies {
            peers,
            topology,
            meta,
            pings: std::mem::take(&mut self.replies.pings),
            telemetry: std::mem::take(&mut self.replies.telemetry),
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let moment = Moment {
            elapsed: self.started.elapsed(),
            clock: local_clock(now.as_secs()),
        };
        self.live.hear(&events);
        let snapshot = self.live.snapshot(&self.replies, &moment);
        let mut mapped = Topology::new(snapshot)?;
        mapped.mark_flow();
        Ok(mapped)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use habilis_network::protocol::AuthorKey;

    use super::{Asked, is_due};

    #[test]
    fn a_new_peer_is_asked_at_once() {
        let key = |byte: &str| AuthorKey::decode_hex(&byte.repeat(32)).expect("64 hex digits");
        let (alice, bob) = (key("aa"), key("bb"));
        assert!(!is_due(None, &[]), "nobody to ask");
        assert!(is_due(None, &[alice]), "the first round");
        let asked = Asked {
            at: Instant::now(),
            keys: [alice].into(),
        };
        assert!(!is_due(Some(&asked), &[alice]), "not before the next round");
        assert!(is_due(Some(&asked), &[alice, bob]), "bob came");
    }
}
