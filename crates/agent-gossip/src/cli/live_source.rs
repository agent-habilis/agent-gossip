use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_gossip_dash::pane::Pane;
use agent_gossip_dash::source::Source;
use agent_gossip_dash::topology::Topology;
use anyhow::{Context as _, Result};
use chrono::Local;
use habilis_network::protocol::{AuthorKey, MeshId, Nickname};
use serde_json::Value;
use tokio::runtime::Builder;
use tokio::task::JoinHandle;

use super::rex_focus::RexFocus;
use super::send;
use crate::a2a::ipc_command::IpcCommand;
use crate::a2a::poll_read::PollRead;
use crate::a2a::telemetry_asks::BATCH_MAX;
use crate::a2a::telemetry_report::TelemetryReport;
use crate::computer_kind::computer_kind;
use crate::live_topology::{LiveTopology, Moment, Replies, Viewer, clock_of, pings_of};
use crate::{host_name, visibility};

/// How long from one round of questions to the next.
const ROUND_EVERY: Duration = Duration::from_secs(2);
/// A ping goes to every peer and back, so it is rare.
const PING_EVERY: Duration = Duration::from_secs(15);
/// How long from one round of task questions to the next.
const TELEMETRY_EVERY: Duration = Duration::from_secs(5);
/// How long one such round may take, all its batches together. A peer that is not reached in it
/// counts as one that does not answer.
const TELEMETRY_WAIT: Duration = Duration::from_secs(4);
/// How long until a daemon with no place for one more ask is asked again.
const NO_ROOM_PAUSE: Duration = Duration::from_millis(100);
/// A daemon that takes longer for one answer counts as one that does not answer.
const ANSWER_WAIT: Duration = Duration::from_secs(5);
/// How long the first snapshot may take.
const FIRST_WAIT: Duration = Duration::from_secs(15);

/// The newest topology that the screen did not take yet, so that no queue grows.
type Latest = Arc<Mutex<Option<Topology>>>;

/// The daemon of the screen, asked on a thread of its own: the screen never waits for it.
pub(super) struct LiveSource {
    latest: Latest,
    /// `None` when the screen runs outside rex.
    rex: Option<RexFocus>,
}

impl Source for LiveSource {
    fn poll(&mut self) -> Option<Topology> {
        let mut latest = self
            .latest
            .lock()
            .expect("a lock with no code that can panic is not poisoned");
        latest.take()
    }

    fn open_pane(&mut self, pane: Pane) {
        if let Some(rex) = &mut self.rex {
            rex.open(pane);
        }
    }

    fn pane_failure(&mut self) -> Option<&'static str> {
        self.rex.as_mut()?.failure()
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
        let rex = RexFocus::here();
        let rex_host = rex.as_ref().and_then(|_| host_name::short());
        std::thread::spawn(move || {
            runtime.block_on(watch((daemon, rex_host), &shared, &first_tx));
        });
        let first = first_rx
            .recv_timeout(FIRST_WAIT)
            .context("the daemon of the screen did not answer")?;
        Ok((first, Self { latest, rex }))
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
    asked: Option<Asked>,
    /// Where the next full round of task questions starts in the live members.
    from: usize,
}

async fn watch(
    (daemon, rex_host): (Daemon, Option<String>),
    latest: &Latest,
    first: &mpsc::Sender<Topology>,
) {
    let viewer = Viewer {
        gossip: daemon.name.clone(),
        visibility: visibility::of_id(&daemon.mesh),
        computer: computer_kind(),
        nickname: daemon.nickname.as_str().to_owned(),
        pubkey: daemon.pubkey.clone(),
        clock: local_clock,
        rex_host,
    };
    let mut watch = Watch {
        live: LiveTopology::new(viewer),
        daemon,
        started: Instant::now(),
        cursor: 0,
        replies: Replies::default(),
        asked: None,
        from: 0,
    };
    let mut ping: Option<JoinHandle<Option<Value>>> = None;
    let mut pinged: Option<Instant> = None;
    let mut shown: Option<(Topology, Instant)> = None;
    let mut told: Option<JoinHandle<Told>> = None;
    loop {
        if told.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(done) = told.take()
            && let Ok(done) = done.await
        {
            watch.take_in(done);
        }
        let keys = watch.live_keys();
        if told.is_none()
            && let Some(round) = next_round(&mut watch.asked, &keys, watch.from)
        {
            told = Some(tokio::spawn(asked_telemetry(
                watch.daemon.mesh.clone(),
                watch.daemon.nickname.clone(),
                round,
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

/// The task questions of one round.
struct Round {
    keys: Vec<AuthorKey>,
    /// Whether it asks every live member, and not only the new ones.
    full: bool,
}

/// What came back from a round.
struct Told {
    /// The members whose answer or silence the daemon gave.
    asked: Vec<AuthorKey>,
    reports: HashMap<String, TelemetryReport>,
    /// How far the start of the next full round moves.
    passed: usize,
}

/// The reply of a daemon to one ask.
struct Reply {
    /// The members that it asked: it has places for a few at a time, and none at times.
    asked: Vec<AuthorKey>,
    reports: Vec<(String, TelemetryReport)>,
}

/// A peer that the last round did not ask is asked at once, so that its links show. It is asked
/// alone: a member refuses the third ask of one window.
///
/// A full round starts `from` there in the live members, so that the ones that a round did not
/// reach go first in the next one.
fn next_round(last: &mut Option<Asked>, live: &[AuthorKey], from: usize) -> Option<Round> {
    if live.is_empty() {
        return None;
    }
    if let Some(last) = last
        && last.at.elapsed() < TELEMETRY_EVERY
    {
        let new = live.iter().copied().filter(|key| last.keys.insert(*key));
        let keys: Vec<AuthorKey> = new.collect();
        return (!keys.is_empty()).then_some(Round { keys, full: false });
    }
    *last = Some(Asked {
        at: Instant::now(),
        keys: live.iter().copied().collect(),
    });
    let mut keys = live.to_vec();
    keys.rotate_left(from % live.len());
    Some(Round { keys, full: true })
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

async fn asked_telemetry(mesh: MeshId, nickname: Nickname, round: Round) -> Told {
    let ask = |keys: Vec<AuthorKey>| {
        let command = IpcCommand::Telemetry {
            mesh: mesh.clone(),
            keys,
        };
        let nickname = nickname.clone();
        async move {
            let answer = send::send(&command, &nickname).await.ok()?;
            reply_of(&answer)
        }
    };
    asked_batches(round, TELEMETRY_WAIT, ask).await
}

/// Take in a round. What a live member told stays until it is asked again, so the roster bounds
/// `telemetry`. A kept report can be some rounds old, so its ages stand still until the next ask.
fn keep(telemetry: &mut HashMap<String, TelemetryReport>, told: Told, live: &[AuthorKey]) {
    let live: HashSet<String> = live.iter().map(ToString::to_string).collect();
    let asked: HashSet<String> = told.asked.iter().map(ToString::to_string).collect();
    telemetry.retain(|key, _| live.contains(key) && !asked.contains(key));
    telemetry.extend(told.reports);
}

/// Ask the keys of `round`, batch by batch, so that the daemon keeps room for other calls. The
/// ones that it had no place for are asked again, as long as the round lasts.
async fn asked_batches<Answer>(
    round: Round,
    wait: Duration,
    ask: impl Fn(Vec<AuthorKey>) -> Answer,
) -> Told
where
    Answer: Future<Output = Option<Reply>>,
{
    let deadline = tokio::time::Instant::now() + wait;
    let mut waiting = round.keys.clone();
    let mut told = Told {
        asked: Vec::new(),
        reports: HashMap::new(),
        passed: 0,
    };
    let mut is_cut = false;
    while !waiting.is_empty() && tokio::time::Instant::now() < deadline {
        let batch = waiting.iter().copied().take(BATCH_MAX).collect();
        let Ok(Some(reply)) = tokio::time::timeout_at(deadline, ask(batch)).await else {
            is_cut = true;
            break;
        };
        if reply.asked.is_empty() {
            tokio::time::sleep(NO_ROOM_PAUSE).await;
        }
        waiting.retain(|key| !reply.asked.contains(key));
        told.asked.extend(reply.asked);
        told.reports.extend(reply.reports);
    }
    if round.full {
        let reached: HashSet<&AuthorKey> = told.asked.iter().collect();
        let leading = round.keys.iter().take_while(|key| reached.contains(key));
        told.passed = leading.count();
        // A first batch that got no reply is stepped over, so that it cannot be first in every
        // round.
        if is_cut && told.asked.is_empty() {
            told.passed = BATCH_MAX;
        }
    }
    told
}

fn reply_of(answer: &str) -> Option<Reply> {
    let answer: Value = serde_json::from_str(answer).ok()?;
    let asked = answer["asked"].as_array()?.iter();
    let asked = asked.filter_map(|key| AuthorKey::decode_hex(key.as_str()?));
    let peers = answer["peers"].as_array().into_iter().flatten();
    let reports = peers.filter_map(|peer| {
        let key = peer["key"].as_str()?;
        let report = serde_json::from_value(peer["report"].clone()).ok()?;
        Some((key.to_owned(), report))
    });
    Some(Reply {
        asked: asked.collect(),
        reports: reports.collect(),
    })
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

    fn take_in(&mut self, told: Told) {
        self.from = self.from.wrapping_add(told.passed);
        let live = self.live_keys();
        keep(&mut self.replies.telemetry, told, &live);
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
    use std::cell::Cell;
    use std::collections::{HashMap, HashSet};
    use std::future::{Ready, ready};
    use std::time::Duration;

    use habilis_network::protocol::AuthorKey;

    use super::{Asked, Reply, Round, Told, asked_batches, next_round};
    use crate::a2a::telemetry_asks::BATCH_MAX;
    use crate::a2a::telemetry_report::TelemetryReport;

    fn key(index: usize) -> AuthorKey {
        let mut bytes = [0; 32];
        bytes[..8].copy_from_slice(&index.to_le_bytes());
        AuthorKey::from(bytes)
    }

    #[test]
    fn a_new_peer_is_asked_at_once_and_alone() {
        let (alice, bob) = (key(1), key(2));
        let mut last = None;
        assert!(next_round(&mut last, &[], 0).is_none(), "nobody to ask");
        let first =
            next_round(&mut last, &[alice], 0).expect("nothing was asked yet, so a round is due");
        assert!(first.full && first.keys == [alice], "it asks every member");
        assert!(next_round(&mut last, &[alice], 0).is_none(), "not yet");
        let new = next_round(&mut last, &[alice, bob], 0).expect("bob came");
        assert!(
            !new.full && new.keys == [bob],
            "a peer refuses the third ask of a window"
        );
        assert!(
            next_round(&mut last, &[alice, bob], 0).is_none(),
            "asked already"
        );
    }

    /// A daemon waits for each silent member of a batch before it answers.
    async fn answered_after_a_wait(silent: [AuthorKey; 2], batch: Vec<AuthorKey>) -> Option<Reply> {
        let is_waited = batch.iter().any(|key| silent.contains(key));
        tokio::time::sleep(Duration::from_millis(if is_waited { 150 } else { 0 })).await;
        Some(Reply {
            asked: batch,
            reports: Vec::new(),
        })
    }

    #[tokio::test(start_paused = true)]
    async fn silent_members_do_not_hide_the_ones_behind_them() {
        let keys: Vec<AuthorKey> = (0..BATCH_MAX * 3).map(key).collect();
        // 1 silent member in each of the first 2 batches: the daemon waits for them.
        let silent = [key(0), key(BATCH_MAX)];
        let ask = |batch: Vec<AuthorKey>| answered_after_a_wait(silent, batch);
        let mut from = 0;
        let mut reached = HashSet::new();
        for _ in 0..3 {
            let mut last: Option<Asked> = None;
            let round = next_round(&mut last, &keys, from).expect("a full round");
            let told = asked_batches(round, Duration::from_millis(200), ask).await;
            from += told.passed;
            reached.extend(told.asked);
        }
        assert_eq!(
            reached.len(),
            keys.len(),
            "each member is asked in 3 rounds"
        );
    }

    #[test]
    fn what_a_member_told_stays_until_it_is_asked_again() {
        let report = TelemetryReport::default;
        let mut telemetry: HashMap<String, TelemetryReport> = [1, 2, 3]
            .map(|index| (key(index).to_string(), report()))
            .into();
        let told = Told {
            asked: vec![key(2)],
            reports: HashMap::new(),
            passed: 1,
        };
        super::keep(&mut telemetry, told, &[key(1), key(2)]);
        let kept: Vec<&String> = telemetry.keys().collect();
        assert_eq!(
            kept,
            [&key(1).to_string()],
            "2 gave no answer this time, and 3 left the gossip"
        );
    }

    /// A daemon with the given places for each ask in turn, and then the same turns again.
    fn with_places(places: &[usize]) -> impl Fn(Vec<AuthorKey>) -> Ready<Option<Reply>> {
        let turn = Cell::new(0);
        move |mut batch: Vec<AuthorKey>| {
            batch.truncate(places[turn.get() % places.len()]);
            turn.set(turn.get() + 1);
            let report = |key: &AuthorKey| (key.to_string(), TelemetryReport::default());
            ready(Some(Reply {
                reports: batch.iter().map(report).collect(),
                asked: batch,
            }))
        }
    }

    /// Run `rounds` full rounds of `keys`, and give how many members have a report at the end.
    async fn reports_after(rounds: usize, keys: &[AuthorKey]) -> usize {
        let ask = with_places(&[0, 5, 0, 0, 1]);
        let mut telemetry = HashMap::new();
        let (mut from, mut held) = (0, 0);
        for _ in 0..rounds {
            let mut last: Option<Asked> = None;
            let round = next_round(&mut last, keys, from).expect("a full round");
            let told = asked_batches(round, Duration::from_secs(1), &ask).await;
            from += told.passed;
            super::keep(&mut telemetry, told, keys);
            assert!(
                telemetry.len() >= held,
                "a member not asked keeps what it told"
            );
            held = telemetry.len();
        }
        held
    }

    #[tokio::test(start_paused = true)]
    async fn each_member_gets_and_keeps_a_report_when_the_daemon_has_few_places() {
        for count in [32, 64, 100] {
            let keys: Vec<AuthorKey> = (0..count).map(key).collect();
            assert_eq!(
                reports_after(count, &keys).await,
                count,
                "each member has its turn in a while"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_next_round_starts_at_the_first_member_not_asked() {
        let keys: Vec<AuthorKey> = (0..BATCH_MAX * 2).map(key).collect();
        let round = |full| Round {
            keys: keys.clone(),
            full,
        };
        let wait = Duration::from_millis(50);
        let full_of_other_calls = with_places(&[0]);
        let none = asked_batches(round(true), wait, &full_of_other_calls).await;
        assert!(
            none.asked.is_empty() && none.passed == 0,
            "with no place, the same members are first again"
        );
        let few = asked_batches(round(true), wait, with_places(&[3, 0, 0, 0])).await;
        assert_eq!(
            few.passed,
            few.asked.len(),
            "the next round begins behind the last one that was reached"
        );
        let cut = asked_batches(round(true), wait, |_| ready(None)).await;
        assert_eq!(
            cut.passed, BATCH_MAX,
            "a daemon too slow for 1 batch must not block the others"
        );
        let new = asked_batches(round(false), wait, with_places(&[BATCH_MAX])).await;
        assert_eq!(new.passed, 0, "it is no turn of the whole list");
    }

    #[test]
    fn a_reply_names_the_members_that_were_asked() {
        let (alice, bob) = (key(1), key(2));
        let answer = serde_json::json!({"ok": true, "asked": [alice, bob], "peers": []});
        let reply = super::reply_of(&answer.to_string()).expect("a reply of this shape");
        assert_eq!(
            reply.asked,
            [alice, bob],
            "a member with no report was asked too"
        );
        assert!(
            super::reply_of(r#"{"ok":false}"#).is_none(),
            "a refusal is not a reply that asked nobody"
        );
    }
}
