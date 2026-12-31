use std::collections::VecDeque;
use std::time::Duration;

use habilis_network::embed::{EventLoopState, HandlerCtx};
use habilis_network::ops::{MeshSender, seal_broadcast_body};
use habilis_network::protocol::messages::{Authored, Verified, WireFrame};
use habilis_network::protocol::reassembly::{
    CacheReach, probe_shard, shard_body_budget, split_body,
};
use habilis_network::protocol::{
    AuthorKey, Identity, MeshId, MessageBody, MessageId, Nickname, Shard, ShardGroup, reassembly,
};
use habilis_network::util::consts::{
    MAX_LOGICAL_BODY_BYTES, MAX_MESSAGE_SIZE, MAX_SHARD_TOTAL, REASSEMBLY_STALE,
};
use n0_future::task::AbortOnDropHandle;
use n0_future::time::Instant;
#[cfg(feature = "host")]
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, oneshot};

use crate::a2a::broadcast_params::{
    BroadcastParams, ChatFrameParams, OutboundPart, ShardSeries, addressee_name, build_msg,
    send_msg_part,
};
#[cfg(not(feature = "host"))]
use crate::a2a::next_macrotask::next_macrotask;
use crate::a2a::room::RoomWatch;
use crate::a2a::rpc_error::RpcError;
use crate::a2a::session_request::{QueueTurn, SessionRequest};
use crate::a2a::settling::{Settling, Verdict};
use crate::a2a::shard_ask::ShardAsk;
use crate::a2a::{ipc_command, status_update_params, tuning};
use crate::emission;
use crate::output_event::BroadcastDropReason;

/// Broadcasts whose frames still wait to go out, in the order of their admission; only one of 1
/// frame may pass a split one that waits for room. A split body goes
/// out [`tuning::BROADCAST_BATCH_FRAMES`] frames per turn of the event loop, so the node answers
/// while a large one is sent. A node with no peer sends nothing: each broadcast waits here for the
/// next one, and its caller gets the record at once. Holds at most
/// [`tuning::BROADCAST_QUEUE_JOBS_CAP`] broadcasts and [`tuning::BROADCAST_QUEUE_BYTES_CAP`]; a
/// broadcast past either is refused.
#[derive(Default)]
pub(crate) struct BroadcastQueue {
    jobs: VecDeque<Job>,
    /// Admitted, and not composed or cut yet. Each is younger than each job.
    pending: VecDeque<Pending>,
    bytes: usize,
    /// The session channel of the loop that runs this app. With none, nothing could ask for the
    /// next batch, so the queue drains in the turn that admits.
    wake: Option<mpsc::Sender<SessionRequest>>,
    /// One request for the next batch is on its way, so no second one is sent.
    wake_queued: bool,
    /// The room of the mesh, followed from the first send on.
    room: Option<RoomWatch>,
    /// Tells the loop each change of the room. Only while a job waits for room.
    room_wait: Option<AbortOnDropHandle<()>>,
    /// When each pass of the last second was taken. At most [`tuning::BROADCAST_PASSES_PER_SECOND`].
    passed: VecDeque<Instant>,
    /// The split job whose shards are all out, until each peer has it or is named. The next split
    /// job waits for it.
    settling: Option<Settle>,
    /// The group of the last settled job, and when its shards leave the cache. The cache holds 1
    /// broadcast group, so a later one takes this place.
    settled: Option<(ShardGroup, Instant)>,
}

/// A large broadcast that was admitted and is not ready to send.
struct Pending {
    stage: Stage,
    reply: BroadcastReply,
    charge: usize,
    admitted: Instant,
}

/// The work that is done, 1 turn of the loop for each step.
enum Stage {
    Text(MessageBody),
    /// The sealed payload, and its messageId.
    Composed(BroadcastBody, MessageId),
}

struct Settle {
    job: Job,
    /// The record that the caller gets when it is settled.
    message: Authored,
    peers: Settling,
    /// Wakes the loop to look at it.
    _look: Option<AbortOnDropHandle<()>>,
}

/// Whether a frame would reach a peer. A node that was meshed stays so when everyone left, and what
/// it sends then reaches nobody, so it has to reach a peer now.
fn reaches_peers(state: &EventLoopState) -> bool {
    state.is_meshed() && state.reaches_a_peer()
}

/// The send does not wait: the loop that calls this is the reader of the channel. A full channel
/// gets the request from a task.
#[cfg(feature = "host")]
fn ask_for_batch(wake: &mpsc::Sender<SessionRequest>) {
    if let Err(TrySendError::Full(request)) =
        wake.try_send(SessionRequest::Queue(QueueTurn::NextBatch))
    {
        let wake = wake.clone();
        n0_future::task::spawn(async move {
            let _ = wake.send(request).await;
        });
    }
}

/// All the tasks of a tab are microtasks of 1 thread, so the page paints between 2 batches only
/// when the request for the next one goes through a macrotask.
#[cfg(not(feature = "host"))]
fn ask_for_batch(wake: &mpsc::Sender<SessionRequest>) {
    let wake = wake.clone();
    n0_future::task::spawn(async move {
        next_macrotask().await;
        let _ = wake.send(SessionRequest::Queue(QueueTurn::NextBatch)).await;
    });
}

fn look_at_settling(wake: mpsc::Sender<SessionRequest>) -> AbortOnDropHandle<()> {
    AbortOnDropHandle::new(n0_future::task::spawn(async move {
        loop {
            n0_future::time::sleep(tuning::SETTLE_LOOK).await;
            let turn = SessionRequest::Queue(QueueTurn::Settle);
            if wake.send(turn).await.is_err() {
                break;
            }
        }
    }))
}

/// Who waits for the record of a broadcast. A caller that went away does not stop the send.
pub(crate) enum BroadcastReply {
    Ipc(oneshot::Sender<String>),
    Session(oneshot::Sender<anyhow::Result<Accepted>>),
    Rpc(oneshot::Sender<Result<serde_json::Value, RpcError>>),
}

/// The record of an accepted broadcast.
#[derive(Debug)]
#[non_exhaustive]
#[cfg_attr(
    not(feature = "host"),
    expect(
        unreachable_pub,
        reason = "only the in-process API of a host hands it out"
    )
)]
pub struct Accepted {
    /// The id of the message.
    pub id: MessageId,
    /// The message as its author sees it.
    pub message: Authored,
    /// No frame is out yet: the node has no peer, and sends when one joins.
    pub waits_for_peer: bool,
    /// The peers that gained nothing before they had the whole message.
    pub not_reached: Vec<Nickname>,
}

impl Accepted {
    fn new(message: Authored, waits_for_peer: bool) -> Self {
        Self {
            id: message.id.clone(),
            message,
            waits_for_peer,
            not_reached: Vec::new(),
        }
    }
}

impl BroadcastReply {
    fn answer(self, outcome: anyhow::Result<Accepted>) {
        match self {
            Self::Ipc(response) => {
                let _ = response.send(ipc_command::broadcast_answer(outcome));
            }
            Self::Session(response) => {
                let _ = response.send(outcome);
            }
            Self::Rpc(response) => {
                let _ = response.send(message_result(outcome));
            }
        }
    }
}

/// A2A v1.0 `SendMessage` returns a oneof keyed by member name; a broadcast has no task, so it
/// echoes the daemon-authored Message as `{"message": …}`, and what the node has to add goes into
/// the metadata of that message.
fn message_result(outcome: anyhow::Result<Accepted>) -> Result<serde_json::Value, RpcError> {
    let accepted = outcome.map_err(|error| RpcError::internal(&error.to_string()))?;
    let echo: crate::a2a::Message = serde_json::from_str(accepted.message.body.as_str())
        .map_err(|error| RpcError::internal(&error.to_string()))?;
    let mut result = serde_json::json!({ "message": echo });
    if accepted.waits_for_peer {
        result["message"]["metadata"]["waits_for_peer"] = true.into();
    }
    if !accepted.not_reached.is_empty() {
        result["message"]["metadata"]["not_reached"] = serde_json::json!(accepted.not_reached);
    }
    Ok(result)
}

struct Job {
    body: BroadcastBody,
    frames: Frames,
    caller: Caller,
    charge: usize,
    admitted: Instant,
}

/// Who still has to hear of a job.
enum Caller {
    Waiting(BroadcastReply),
    /// Answered while the node had no peer. A job that is dropped now is news.
    Told(MessageId),
}

/// The jobs that expired, and whose callers already heard that they were accepted.
#[derive(Default)]
struct Expired {
    no_peer_joined: Vec<MessageId>,
    connection_lost: Vec<MessageId>,
}

/// What is left to send of a job.
enum Frames {
    Single(MessageId),
    Shards(ShardRun),
}

struct ShardRun {
    series: ShardSeries,
    group: ShardGroup,
    /// Where each shard ends in the wire body.
    ends: Vec<usize>,
    next: usize,
    /// When the last batch went out.
    moved: Instant,
    /// The first shard, which the logical frame copies its author and chain from.
    header: Option<Verified>,
    cache: Vec<WireFrame>,
}

impl Frames {
    fn count(&self) -> usize {
        match self {
            Self::Single(_) => 1,
            Self::Shards(run) => run.ends.len() - run.next,
        }
    }

    fn started(&self) -> bool {
        matches!(self, Self::Shards(run) if run.next > 0)
    }
}

/// The handles that a batch is signed and sent through.
#[derive(Clone, Copy)]
pub(crate) struct SendScope<'caller> {
    pub(crate) mesh: &'caller MeshId,
    pub(crate) author: &'caller Nickname,
    pub(crate) sender: &'caller MeshSender,
    pub(crate) out: &'caller emission::Output,
}

impl<'caller> SendScope<'caller> {
    pub(crate) fn of(context: &HandlerCtx<'caller>, out: &'caller emission::Output) -> Self {
        Self {
            mesh: context.mesh,
            author: context.author,
            sender: context.sender,
            out,
        }
    }
}

impl BroadcastQueue {
    fn fits(&self, charge: usize) -> bool {
        let settling = usize::from(self.settling.is_some());
        self.jobs.len() + self.pending.len() + settling < tuning::BROADCAST_QUEUE_JOBS_CAP
            && (self.bytes == 0
                || self.bytes.saturating_add(charge) <= tuning::BROADCAST_QUEUE_BYTES_CAP)
    }

    /// Give the queue the session channel of the loop, which it asks for its next batch through.
    pub(crate) fn set_wake(&mut self, wake: mpsc::Sender<SessionRequest>) {
        self.wake = Some(wake);
    }

    /// Ask the loop for the next batch, when one is due and not asked for. Only a turn that could
    /// send asks, so no request circles while the queue waits.
    fn schedule(&mut self) {
        // A split job behind one that settles has no turn: the look at the settling one has.
        let held: bool = self.settling.is_some()
            && !self
                .jobs
                .iter()
                .any(|job| matches!(job.frames, Frames::Single(_)));
        if self.wake_queued || (self.pending.is_empty() && (self.jobs.is_empty() || held)) {
            return;
        }
        let Some(wake) = self.wake.as_ref() else {
            return;
        };
        self.wake_queued = true;
        ask_for_batch(wake);
    }

    /// Whether a frame may go out now. While only the room is short, a task reports each change of
    /// it to the loop.
    fn open(&mut self, reaches_peers: bool, watch: impl FnOnce() -> RoomWatch) -> bool {
        // With no channel nothing could say that there is room again, so the queue does not wait.
        let Some(wake) = self.wake.as_ref() else {
            return reaches_peers;
        };
        if !tuning::ROOM_GATE || !reaches_peers || self.jobs.is_empty() {
            self.room_wait = None;
            return reaches_peers;
        }
        let watch = self.room.get_or_insert_with(watch);
        if watch.current().has_room {
            self.room_wait = None;
            return true;
        }
        if self.room_wait.is_none() {
            self.room_wait = Some(watch.clone().report(wake.clone()));
        }
        false
    }

    /// The turn that [`Self::schedule`] asked for. Returns whether a frame went out.
    pub(crate) async fn next_batch(
        &mut self,
        state: &mut EventLoopState,
        scope: SendScope<'_>,
    ) -> bool {
        self.wake_queued = false;
        self.prepare_step(state, scope);
        let sent = self
            .drain(tuning::BROADCAST_BATCH_FRAMES, state, scope)
            .await;
        // A turn that could send nothing asks for no next one, and a broadcast may still wait to
        // be composed.
        if !self.pending.is_empty() {
            self.schedule();
        }
        sent
    }

    /// Do 1 step of the oldest broadcast that is not ready: compose it, or cut it into a job.
    fn prepare_step(&mut self, state: &EventLoopState, scope: SendScope<'_>) {
        let Some(Pending {
            stage,
            reply,
            charge: estimate,
            admitted,
        }) = self.pending.pop_front()
        else {
            return;
        };
        let (reply, error) = match stage {
            Stage::Text(text) => match compose(scope.mesh, &text, state) {
                Ok((body, id)) => {
                    self.pending.push_front(Pending {
                        stage: Stage::Composed(body, id),
                        reply,
                        charge: estimate,
                        admitted,
                    });
                    return;
                }
                Err(error) => (reply, error),
            },
            Stage::Composed(body, id) => match cut(
                &BroadcastFrames::new(scope.mesh, scope.author, state),
                &body,
                id,
            ) {
                Ok((frames, charge)) => {
                    self.bytes = self.bytes.saturating_sub(estimate) + charge;
                    self.jobs.push_back(Job {
                        body,
                        frames,
                        caller: Caller::Waiting(reply),
                        charge,
                        admitted,
                    });
                    return;
                }
                Err(error) => (reply, error),
            },
        };
        self.bytes = self.bytes.saturating_sub(estimate);
        reply.answer(Err(error));
    }

    /// A peer may be in reach again: send what waited for one. A batch that is asked for already
    /// goes out in its own turn, so this does not send a second one.
    pub(crate) async fn peer_in_reach(&mut self, state: &mut EventLoopState, scope: SendScope<'_>) {
        if !self.jobs.is_empty() && !self.wake_queued {
            self.drain(tuning::BROADCAST_BATCH_FRAMES, state, scope)
                .await;
        }
    }

    /// The periodic turn: drop what can no longer be sent, and ask for the batch that a wait held
    /// back.
    pub(crate) async fn tick(&mut self, state: &mut EventLoopState, scope: SendScope<'_>) {
        // A room task can outlive the peer by a turn: with no peer the 5-minute rule runs.
        if self.room_wait.is_some() && reaches_peers(state) {
            self.hold_started(Instant::now());
        }
        let expired = self.expire(Instant::now());
        report_dropped(
            scope.out,
            expired.no_peer_joined,
            BroadcastDropReason::NoPeerJoined,
        );
        report_dropped(
            scope.out,
            expired.connection_lost,
            BroadcastDropReason::ConnectionLost,
        );
        self.settle(state, scope.out);
        self.drain(0, state, scope).await;
    }

    /// A wait for room is no lack of progress: the peers take data, more slowly than the node has
    /// it.
    fn hold_started(&mut self, now: Instant) {
        if let Some(Frames::Shards(run)) = self.jobs.front_mut().map(|job| &mut job.frames)
            && run.next > 0
        {
            run.moved = now;
        }
    }

    /// A receiver drops a group that gained no shard for [`REASSEMBLY_STALE`], so a part that
    /// paused for that long can never become whole. A job that sent nothing waits longer, up to
    /// [`tuning::BROADCAST_WAIT_MAX_AGE`].
    fn expire(&mut self, now: Instant) -> Expired {
        let mut expired = Expired::default();
        for job in std::mem::take(&mut self.jobs) {
            let (age, limit) = match &job.frames {
                Frames::Shards(run) if run.next > 0 => (run.moved, REASSEMBLY_STALE),
                Frames::Single(_) | Frames::Shards(_) => {
                    (job.admitted, tuning::BROADCAST_WAIT_MAX_AGE)
                }
            };
            if now.saturating_duration_since(age) < limit {
                self.jobs.push_back(job);
                continue;
            }
            self.bytes -= job.charge;
            if job.frames.started() {
                expired.connection_lost.extend(job.fail(anyhow::anyhow!(
                    "the connection was lost during the send, and no peer can complete the message; send it again"
                )));
            } else {
                expired.no_peer_joined.extend(job.fail(anyhow::anyhow!(
                    "the room is empty and no peer joined in time; message dropped"
                )));
            }
        }
        expired
    }

    /// The node leaves: no frame of a waiting job may follow its `Left`.
    pub(crate) fn fail_all(&mut self, out: &emission::Output) {
        self.bytes = 0;
        self.room_wait = None;
        let left = "this node left the gossip before the whole message went out";
        for pending in std::mem::take(&mut self.pending) {
            pending.reply.answer(Err(anyhow::anyhow!(left)));
        }
        let settling = self.settling.take().map(|settle| settle.job);
        let jobs = settling.into_iter().chain(std::mem::take(&mut self.jobs));
        let told: Vec<MessageId> = jobs
            .filter_map(|job| job.fail(anyhow::anyhow!(left)))
            .collect();
        report_dropped(out, told, BroadcastDropReason::NodeLeft);
    }

    /// Answer each caller whose job cannot start: the record is theirs now, and the frames wait.
    fn answer_waiting(&mut self, state: &mut EventLoopState, scope: SendScope<'_>) {
        for job in &mut self.jobs {
            if job.frames.started() || matches!(job.caller, Caller::Told(_)) {
                continue;
            }
            let message = job.record(&BroadcastFrames::new(scope.mesh, scope.author, state));
            job.accept(Accepted::new(message, true), state, scope.out);
        }
    }

    /// Take out the oldest broadcast of 1 frame behind a split one that waits, while the second has
    /// a pass left. No split one passes, and no short one passes another.
    fn take_passing(&mut self, now: Instant) -> Option<Job> {
        let front = self.jobs.front()?;
        if matches!(front.frames, Frames::Single(_)) {
            return None;
        }
        // Nothing is being sent while a body settles, so nothing paces what passes.
        let paced = self.settling.is_none();
        let index = self
            .jobs
            .iter()
            .position(|job| matches!(job.frames, Frames::Single(_)))?;
        self.passed
            .retain(|at| now.saturating_duration_since(*at) < Duration::from_secs(1));
        if paced && self.passed.len() >= tuning::BROADCAST_PASSES_PER_SECOND {
            return None;
        }
        self.passed.push_back(now);
        self.jobs.remove(index)
    }

    /// Send what may pass while the front waits for room. Returns whether a frame went out.
    async fn pass(&mut self, state: &mut EventLoopState, scope: SendScope<'_>) -> bool {
        let mut lost = Vec::new();
        let mut sent = false;
        while let Some(mut job) = self.take_passing(Instant::now()) {
            self.bytes -= job.charge;
            match job.step(1, state, scope).await {
                Ok(Some(message)) => {
                    sent = true;
                    job.accept(Accepted::new(message, false), state, scope.out);
                }
                Ok(None) => {}
                Err(error) => lost.extend(job.fail(error)),
            }
        }
        report_dropped(scope.out, lost, BroadcastDropReason::SendFailed);
        sent
    }

    /// Once no peer is left, a job that was on its way starts over, as the next peer has no part
    /// of it. Its frames are signed anew, past the join of that peer, under the same group: a
    /// peer that was only away takes the body once. A job whose last frame is out is not here.
    fn follow_peers(&mut self, reaches_a_peer: bool, now: Instant) {
        if reaches_a_peer {
            return;
        }
        // Every owed peer is gone and none took it, so it is as if it was never sent.
        if let Some(settle) = self.settling.take_if(|settle| !settle.peers.has_news()) {
            self.jobs.push_front(settle.job);
        }
        self.rewind_started(now);
    }

    /// Take the settling job back, to be sent from its first shard.
    fn start_over(&mut self, now: Instant) {
        if let Some(settle) = self.settling.take() {
            self.jobs.push_front(settle.job);
            self.rewind_started(now);
            self.schedule();
        }
    }

    fn rewind_started(&mut self, now: Instant) {
        for job in &mut self.jobs {
            job.rewind(now);
        }
    }

    /// Send up to `budget` frames from the front of the queue. A node with no peer sends nothing:
    /// the buffer of the engine holds few frames, and what it holds is hidden from a peer that
    /// joins in a later second. Returns whether a frame went out.
    async fn drain(
        &mut self,
        budget: usize,
        state: &mut EventLoopState,
        scope: SendScope<'_>,
    ) -> bool {
        let reaches_peers = reaches_peers(state);
        // Not `reaches_peers`: a node that the engine only suspects keeps its links.
        self.follow_peers(state.reaches_a_peer(), Instant::now());
        if !reaches_peers {
            self.answer_waiting(state, scope);
        }
        if !self.open(reaches_peers, || RoomWatch::of(scope.sender)) {
            return reaches_peers && self.pass(state, scope).await;
        }
        let budget = if self.wake.is_none() {
            usize::MAX
        } else {
            budget
        };
        let mut left = budget;
        let mut lost = Vec::new();
        let mut passed = false;
        while left > 0 {
            let split_next: bool = self
                .jobs
                .front()
                .is_some_and(|job| matches!(job.frames, Frames::Shards(_)));
            if split_next && self.settling.is_some() {
                passed = self.pass(state, scope).await;
                break;
            }
            let Some(mut job) = self.jobs.pop_front() else {
                break;
            };
            let before = job.frames.count();
            match job.step(left, state, scope).await {
                Ok(None) => {
                    left = left.saturating_sub(before - job.frames.count());
                    self.jobs.push_front(job);
                }
                Ok(Some(message)) => {
                    left = left.saturating_sub(before);
                    self.sent_whole((job, message), state, scope.out);
                }
                Err(error) => {
                    self.bytes -= job.charge;
                    lost.extend(job.fail(error));
                }
            }
        }
        report_dropped(scope.out, lost, BroadcastDropReason::SendFailed);
        self.schedule();
        passed || left < budget
    }

    /// A job whose last frame is out. A split one settles first, when a peer is owed it.
    fn sent_whole(
        &mut self,
        (mut job, message): (Job, Authored),
        state: &mut EventLoopState,
        out: &emission::Output,
    ) {
        // With no channel nothing could end the wait.
        if let (Frames::Shards(_), Some(wake)) = (&job.frames, self.wake.clone()) {
            // Each live key, also one with no row in the roster: it receives all the same.
            let owed: Vec<(AuthorKey, Nickname)> = state
                .live_keys()
                .filter_map(|key| Some((*key, state.known_nickname_of(key)?)))
                .collect();
            self.settling = Some(Settle {
                job,
                message,
                peers: Settling::new(owed, Instant::now()),
                _look: Some(look_at_settling(wake)),
            });
            self.settle(state, out);
            return;
        }
        self.bytes -= job.charge;
        job.accept(Accepted::new(message, false), state, out);
    }

    /// What a peer says of a group: the shards that it holds.
    pub(crate) fn heard(&mut self, peer: &AuthorKey, ask: &ShardAsk) {
        if let Some(settle) = self.settling.as_mut()
            && matches!(&settle.job.frames, Frames::Shards(run) if run.group == ask.group)
        {
            settle
                .peers
                .heard(peer, (ask.held, ask.is_complete()), Instant::now());
        }
    }

    pub(crate) fn peer_gone(&mut self, peer: &AuthorKey) {
        if let Some(settle) = self.settling.as_mut() {
            settle.peers.left(peer);
        }
    }

    /// Answer the caller of a body that settled, and let the next split one start.
    pub(crate) fn settle(&mut self, state: &mut EventLoopState, out: &emission::Output) {
        let now = Instant::now();
        if let Some((group, _)) = self.settled.take_if(|(_, at)| *at <= now) {
            state.shard_cache_mut().drop_broadcast(&group);
        }
        let Some(settle) = self.settling.as_mut() else {
            return;
        };
        settle.peers.expire(now);
        match settle.peers.verdict(state.live_keys().next().is_some()) {
            Verdict::Wait => return,
            Verdict::StartOver => {
                self.start_over(now);
                return;
            }
            Verdict::Answer => {}
        }
        let Some(Settle {
            mut job,
            message,
            peers,
            ..
        }) = self.settling.take()
        else {
            return;
        };
        self.bytes -= job.charge;
        if let Frames::Shards(run) = &job.frames {
            self.settled = Some((run.group.clone(), now + tuning::SETTLED_CACHE_FOR));
        }
        let mut accepted = Accepted::new(message, false);
        accepted.not_reached = peers.into_not_reached();
        job.accept(accepted, state, out);
        self.schedule();
    }
}

/// The caller of this broadcast has its answer, so who it may have missed is news.
fn report_not_reached(out: &emission::Output, id: MessageId, peers: Vec<Nickname>) {
    if !peers.is_empty() {
        out.broadcast_not_reached(id, peers);
    }
}

/// An accepted broadcast that does not go out is news for its author: 1 line and 1 event for all
/// that one cause dropped.
fn report_dropped(out: &emission::Output, ids: Vec<MessageId>, reason: BroadcastDropReason) {
    if ids.is_empty() {
        return;
    }
    tracing::warn!(
        target: "agent_gossip::a2a",
        count = ids.len(),
        ?reason,
        "accepted broadcasts were dropped"
    );
    out.broadcast_dropped(ids, reason);
}

impl Job {
    /// The record of the whole message, signed now. A split one takes its author and chain from
    /// its first shard, which is signed for this only.
    fn record(&self, frames: &BroadcastFrames<'_>) -> Authored {
        match &self.frames {
            Frames::Single(id) => {
                let frame = frames.single(self.body.wire.clone(), id.clone());
                self.body.seen(&frame)
            }
            Frames::Shards(run) => {
                let header = frames.shard(self.body.chunk(&run.ends, 0), run.series.shard(0));
                reassembly::synthesize_from(&header, self.body.plain.clone(), &run.group)
            }
        }
    }

    fn rewind(&mut self, now: Instant) {
        let Frames::Shards(run) = &mut self.frames else {
            return;
        };
        if run.next == 0 {
            return;
        }
        run.next = 0;
        run.header = None;
        run.cache.clear();
        // The wait for a peer is counted from the loss, not from the first admission.
        self.admitted = now;
    }

    /// Echo the message to its author and answer the caller, once: a job that was told is
    /// left as it is.
    fn accept(&mut self, accepted: Accepted, state: &EventLoopState, out: &emission::Output) {
        let told = Caller::Told(accepted.id.clone());
        let Caller::Waiting(reply) = std::mem::replace(&mut self.caller, told) else {
            report_not_reached(out, accepted.id, accepted.not_reached);
            return;
        };
        let message = &accepted.message;
        out.print_message(message, true, addressee_name(state, message).as_ref());
        reply.answer(Ok(accepted));
    }

    /// Give a waiting caller the error. A caller that was told gets the id back, for the report.
    fn fail(self, error: anyhow::Error) -> Option<MessageId> {
        match self.caller {
            Caller::Told(id) => Some(id),
            Caller::Waiting(reply) => {
                reply.answer(Err(error));
                None
            }
        }
    }

    /// Send up to `budget` frames. The record comes with the last one.
    async fn step(
        &mut self,
        budget: usize,
        state: &mut EventLoopState,
        scope: SendScope<'_>,
    ) -> anyhow::Result<Option<Authored>> {
        let frames = BroadcastFrames::new(scope.mesh, scope.author, state);
        let run = match &mut self.frames {
            Frames::Single(id) => {
                let frame = frames.single(self.body.wire.clone(), id.clone());
                let part = OutboundPart {
                    message: &frame,
                    bytes: frame.serialize()?,
                    echo: false,
                };
                send_msg_part(state, scope.sender, scope.out, part).await?;
                return Ok(Some(self.body.seen(&frame)));
            }
            Frames::Shards(run) => run,
        };
        let until = run.ends.len().min(run.next.saturating_add(budget));
        for index in run.next..until {
            let message = frames.shard(self.body.chunk(&run.ends, index), run.series.shard(index));
            let bytes = message.serialize()?;
            run.cache.push(bytes.clone());
            let part = OutboundPart {
                message: &message,
                bytes,
                echo: false,
            };
            send_msg_part(state, scope.sender, scope.out, part).await?;
            run.header.get_or_insert(message);
            run.next = index + 1;
            run.moved = Instant::now();
        }
        if run.next < run.ends.len() {
            return Ok(None);
        }
        state.shard_cache_mut().insert(
            run.group.clone(),
            CacheReach::Broadcast,
            std::mem::take(&mut run.cache),
        );
        let header = run.header.as_ref().expect("a split body has a first shard");
        Ok(Some(reassembly::synthesize_from(
            header,
            self.body.plain.clone(),
            &run.group,
        )))
    }
}

/// The body of one broadcast in both forms: the plaintext the operator sees and
/// the body the wire carries, which is sealed on a passworded mesh.
struct BroadcastBody {
    plain: MessageBody,
    wire: MessageBody,
    encrypted: bool,
}

impl BroadcastBody {
    /// On a passworded mesh, seal the chat body so a relay or a captured frame
    /// can't read it. Everything downstream (dedup, shard reassembly) operates
    /// on the sealed frame; only the local echo + the returned Message carry
    /// plaintext.
    fn seal(state: &EventLoopState, plain: MessageBody) -> anyhow::Result<Self> {
        let wire = seal_broadcast_body(state, &plain)?;
        Ok(Self {
            plain,
            wire,
            encrypted: state.broadcast_key().is_some(),
        })
    }

    /// The text of 1 shard, with the shards ending at `ends`.
    fn chunk(&self, ends: &[usize], index: usize) -> MessageBody {
        let start = index.checked_sub(1).map_or(0, |previous| ends[previous]);
        MessageBody::try_new(&self.wire.as_str()[start..ends[index]])
            .expect("a substring of a valid body is valid")
    }

    /// The single frame as its author sees it: with the text that was sealed.
    fn seen(&self, frame: &Verified) -> Authored {
        if !self.encrypted {
            return frame.authored();
        }
        frame
            .open_with(|_| Some(self.plain.clone()))
            .expect("a sealed frame opens to the body it was sealed from")
    }
}

/// The frames of one broadcast: the single frame, the probe, and each shard.
struct BroadcastFrames<'caller> {
    mesh: &'caller MeshId,
    author: &'caller Nickname,
    signer: Identity,
}

impl<'caller> BroadcastFrames<'caller> {
    fn new(mesh: &'caller MeshId, author: &'caller Nickname, state: &EventLoopState) -> Self {
        Self {
            mesh,
            author,
            // A clone, not a borrow: the shard loop signs after it borrows the state mutably.
            signer: state.identity().clone(),
        }
    }

    fn frame(&self, body: MessageBody, id: Option<MessageId>) -> ChatFrameParams<'caller> {
        ChatFrameParams {
            mesh: self.mesh,
            author: self.author,
            body,
            id,
        }
    }

    /// The whole payload in one frame, its id the A2A messageId.
    fn single(&self, body: MessageBody, id: MessageId) -> Verified {
        build_msg(self.frame(body, Some(id)), None, &self.signer)
    }

    /// One shard: an ordinary frame with its own minted id.
    fn shard(&self, chunk: MessageBody, shard: Shard) -> Verified {
        build_msg(self.frame(chunk, None), Some(shard), &self.signer)
    }

    /// An empty-body frame sized against the *largest* shard's envelope, whose
    /// index and total have the most digits.
    fn probe(&self, group: &ShardGroup) -> Verified {
        build_msg(
            self.frame(MessageBody::try_new("").expect("empty body is valid"), None),
            Some(probe_shard(group)),
            &self.signer,
        )
    }
}

/// Cut a sealed body that is over one frame into shards.
fn plan_shards(
    frames: &BroadcastFrames<'_>,
    body: &BroadcastBody,
    group: ShardGroup,
) -> anyhow::Result<ShardRun> {
    let budget = shard_body_budget(MAX_MESSAGE_SIZE, frames.probe(&group).wire_len());
    // Split the *wire* (sealed, when encrypted) body — shards carry chunks of
    // the ciphertext envelope that reassemble into it; the receiver decrypts the
    // reassembled body. The echoed/returned logical still carries plaintext.
    let chunks = split_body(body.wire.as_str(), budget).ok_or_else(|| {
        // Report the wire length that is actually being split: when encrypted
        // it is the ~1.4x-inflated sealed body, which is why a chat that fits
        // passwordless can exceed the shard cap here.
        let note = if body.encrypted {
            " (sealing inflates the body ~1.4x)"
        } else {
            ""
        };
        anyhow::anyhow!(
            "message too large: a {}-byte wire body needs more than {MAX_SHARD_TOTAL} shards{note}",
            body.wire.as_str().len()
        )
    })?;
    let ends: Vec<usize> = chunks
        .scan(0, |end, chunk| {
            *end += chunk.len();
            Some(*end)
        })
        .collect();
    Ok(ShardRun {
        series: ShardSeries::new(group.clone(), ends.len()),
        group,
        ends,
        next: 0,
        moved: Instant::now(),
        header: None,
        cache: Vec::new(),
    })
}

/// Gate the caller's *logical* body up front. Downstream only ever sees the composed, sealed,
/// shard-split wire body, so without this an oversized input does not get refused — it gets split
/// into ~18k frames and dies as an opaque "pending outbound buffer full", or floods every peer.
/// Same ceiling and same blob-channel advice as the RPC path (`send_directed_rpc`), so the
/// caller-facing limit is one number regardless of which path a body takes.
fn check_ceiling(text: &MessageBody) -> anyhow::Result<()> {
    if text.as_str().len() > MAX_LOGICAL_BODY_BYTES {
        return Err(anyhow::anyhow!(
            "message body too large: {} bytes exceeds the input ceiling \
             ({MAX_LOGICAL_BODY_BYTES} bytes); use the blob channel for files",
            text.as_str().len()
        ));
    }
    Ok(())
}

/// The A2A payload of one broadcast, sealed on a passworded mesh, and its messageId.
fn compose(
    mesh: &MeshId,
    text: &MessageBody,
    state: &EventLoopState,
) -> anyhow::Result<(BroadcastBody, MessageId)> {
    let payload = status_update_params::compose_broadcast(mesh, text.as_str());
    let payload_id = MessageId::try_new(payload.message_id.as_str())
        .expect("an a2a message id is a valid frame id");
    let body = BroadcastBody::seal(state, status_update_params::payload_body(&payload)?)?;
    Ok((body, payload_id))
}

/// The frames of a composed broadcast, and the charge it holds in the queue.
fn cut(
    builder: &BroadcastFrames<'_>,
    body: &BroadcastBody,
    payload_id: MessageId,
) -> anyhow::Result<(Frames, usize)> {
    // A frame is longer than its body, and signing a large body only to see that costs a second.
    let fits: bool = body.wire.as_str().len() < MAX_MESSAGE_SIZE && {
        let single = builder.single(body.wire.clone(), payload_id.clone());
        single.wire_len() <= MAX_MESSAGE_SIZE
    };
    let frames = if fits {
        Frames::Single(payload_id)
    } else {
        // Each shard is an ordinary frame with its own minted id, cached for shard
        // repair; the *group* carries the A2A messageId, so the reassembled logical
        // frame — the only thing echoed and returned — is named by it.
        let group = ShardGroup::parse_uuid(payload_id.as_str())
            .expect("an a2a message id is a valid shard group");
        Frames::Shards(plan_shards(builder, body, group)?)
    };
    // A job holds both texts. A short body is charged a whole frame, so the cap bounds the count of
    // jobs too.
    let held: usize = body.plain.as_str().len() + body.wire.as_str().len();
    Ok((frames, held.max(MAX_MESSAGE_SIZE)))
}

fn queue_full(state: &EventLoopState) -> anyhow::Error {
    anyhow::anyhow!(if reaches_peers(state) {
        "too many messages wait to be sent; message dropped, send it again later"
    } else {
        "the room is empty and too many messages wait for a peer; message dropped"
    })
}

/// Admit one outbound chat message and send what may go out now. The single
/// source of truth for the send path of every driver, so they cannot drift.
/// `text` is the operator/agent input; it is wrapped here — and only here —
/// into the A2A payload the wire carries (see
/// [`crate::a2a::status_update_params::compose_broadcast`]), so
/// role/context/extension stamping cannot drift between callers. A payload too
/// large for one frame is transparently split into `shard`-tagged messages the
/// receiver reassembles; the record that `reply` gets, once the last frame is
/// out or at once when the node has no peer, is the whole logical frame either way, its id pinned to the payload's
/// A2A `messageId`. Returns whether a frame went out in this turn.
///
/// `reply` gets an error for a body past the [`MAX_LOGICAL_BODY_BYTES`] input
/// ceiling or one that needs more than [`MAX_SHARD_TOTAL`] shards, for a full
/// queue, and for a failed send.
pub(crate) async fn send_broadcast(
    params: BroadcastParams<'_>,
    state: &mut EventLoopState,
    scope: SendScope<'_>,
    reply: BroadcastReply,
) -> bool {
    let BroadcastParams { queue, text } = params;
    // With no channel a whole body would go out in 1 turn and freeze the page, and nothing would
    // say so.
    #[cfg(not(feature = "host"))]
    if queue.wake.is_none() {
        reply.answer(Err(anyhow::anyhow!(
            "this client has no channel to send in batches; message dropped"
        )));
        return false;
    }
    if let Err(error) = check_ceiling(&text) {
        reply.answer(Err(error));
        return false;
    }
    // With no channel no later turn can be asked for.
    let large = text.as_str().len() > tuning::BROADCAST_LATER_BYTES;
    let behind_one = !queue.pending.is_empty();
    let later = queue.wake.is_some() && (large || behind_one);
    if later {
        // Both texts of a job, before they are there.
        let length = text.as_str().len();
        let charge = length.saturating_mul(2).max(MAX_MESSAGE_SIZE);
        if !queue.fits(charge) {
            reply.answer(Err(queue_full(state)));
            return false;
        }
        queue.bytes += charge;
        queue.pending.push_back(Pending {
            stage: Stage::Text(text),
            reply,
            charge,
            admitted: Instant::now(),
        });
        queue.schedule();
        return false;
    }
    let prepared = compose(scope.mesh, &text, state).and_then(|(body, id)| {
        let builder = BroadcastFrames::new(scope.mesh, scope.author, state);
        let (frames, charge) = cut(&builder, &body, id)?;
        Ok((body, frames, charge))
    });
    let (body, frames, charge) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            reply.answer(Err(error));
            return false;
        }
    };
    if !queue.fits(charge) {
        reply.answer(Err(queue_full(state)));
        return false;
    }
    let idle = queue.jobs.is_empty();
    queue.bytes += charge;
    queue.jobs.push_back(Job {
        body,
        frames,
        caller: Caller::Waiting(reply),
        charge,
        admitted: Instant::now(),
    });
    if !idle && reaches_peers(state) {
        queue.schedule();
        return false;
    }
    queue
        .drain(tuning::BROADCAST_BATCH_FRAMES, state, scope)
        .await
}

#[cfg(test)]
mod tests {
    use habilis_network::protocol::messages::Message;
    use habilis_network::protocol::{
        AuthorKey, Identity, MeshId, MessageBody, MessageId, Nickname, ShardGroup,
    };
    use habilis_network::util::consts::{MAX_LOGICAL_BODY_BYTES, REASSEMBLY_STALE};
    use n0_future::time::Instant;
    use tokio::sync::{mpsc, oneshot, watch};

    use super::{
        Accepted, BroadcastBody, BroadcastQueue, BroadcastReply, Caller, Frames, Job, Pending,
        QueueTurn, SessionRequest, Settle, Settling, ShardRun, ShardSeries, Stage, tuning,
    };
    use crate::a2a::room::{Room, RoomWatch};
    use crate::emission::Output;
    use crate::output_event::{BroadcastDropReason, OutputEvent};

    fn waiting_job(reply: BroadcastReply) -> Job {
        let body = MessageBody::try_new("hi").expect("a legal body");
        Job {
            body: BroadcastBody {
                plain: body.clone(),
                wire: body,
                encrypted: false,
            },
            frames: Frames::Single(MessageId::random()),
            caller: Caller::Waiting(reply),
            charge: 1,
            admitted: Instant::now(),
        }
    }

    /// A job whose caller heard that it was accepted.
    fn told_job(id: &MessageId) -> Job {
        let mut job = waiting_job(BroadcastReply::Session(oneshot::channel().0));
        job.caller = Caller::Told(id.clone());
        job
    }

    #[test]
    fn a_leave_answers_every_waiting_job_with_an_error() {
        let mut queue = BroadcastQueue::default();
        let (first, mut first_answer) = oneshot::channel();
        let (second, mut second_answer) = oneshot::channel();
        queue
            .jobs
            .push_back(waiting_job(BroadcastReply::Session(first)));
        queue
            .jobs
            .push_back(waiting_job(BroadcastReply::Session(second)));
        queue.bytes = 2;
        queue.fail_all(&Output::silent());
        for answer in [&mut first_answer, &mut second_answer] {
            let outcome = answer.try_recv().expect("the caller is answered");
            assert!(
                outcome.is_err_and(|error| error.to_string().contains("left the gossip")),
                "the error says why the message is not out"
            );
        }
        assert!(queue.jobs.is_empty(), "no job can send after the leave");
        assert_eq!(queue.bytes, 0, "nothing waits");
    }

    #[test]
    fn a_body_of_the_largest_size_always_fits_an_empty_queue() {
        // Sealed, the largest body holds more than the cap: its text, and 1.4 times that.
        let sealed = 3 * MAX_LOGICAL_BODY_BYTES;
        let mut queue = BroadcastQueue::default();
        assert!(queue.fits(sealed * 2), "none waits, so it fits");

        let (reply, _answer) = oneshot::channel();
        queue
            .jobs
            .push_back(waiting_job(BroadcastReply::Session(reply)));
        queue.bytes = tuning::BROADCAST_QUEUE_BYTES_CAP - sealed;
        assert!(queue.fits(sealed), "up to the cap");
        assert!(
            !queue.fits(sealed + 1),
            "past the cap a broadcast is refused"
        );
    }

    /// A split job that sent `sent` of its 2 shards.
    fn split_job(sent: usize, reply: BroadcastReply) -> Job {
        let group = ShardGroup::parse_uuid(MessageId::random().as_str())
            .expect("a message id has the form that a shard group takes");
        let mut job = waiting_job(reply);
        job.frames = Frames::Shards(ShardRun {
            series: ShardSeries::new(group.clone(), 2),
            group,
            ends: vec![1, 2],
            next: sent,
            moved: Instant::now(),
            header: None,
            cache: Vec::new(),
        });
        job
    }

    #[test]
    fn a_started_job_expires_and_the_jobs_behind_it_stay_in_order() {
        let mut queue = BroadcastQueue::default();
        let (started, mut started_answer) = oneshot::channel();
        queue
            .jobs
            .push_back(split_job(1, BroadcastReply::Session(started)));
        let mut behind = Vec::new();
        for _ in 0..3 {
            let (reply, answer) = oneshot::channel();
            queue
                .jobs
                .push_back(waiting_job(BroadcastReply::Session(reply)));
            behind.push(answer);
        }
        queue.bytes = 4;
        let now = Instant::now();
        queue.expire(now);
        assert_eq!(queue.jobs.len(), 4, "a short pause ends nothing");
        queue.expire(now + REASSEMBLY_STALE);
        queue.expire(now + REASSEMBLY_STALE * 3);
        let outcome = started_answer.try_recv().expect("the caller is answered");
        assert!(
            outcome.is_err_and(|error| error.to_string().contains("connection was lost")),
            "the error says why the message cannot arrive"
        );
        assert_eq!(queue.jobs.len(), 3, "a job that sent nothing never expires");
        assert_eq!(queue.bytes, 3, "the charge of the ended job is free");
        for answer in &mut behind {
            assert!(answer.try_recv().is_err(), "they wait for their turn");
        }
    }

    #[test]
    fn a_job_that_sent_nothing_waits_1_day_for_a_peer() {
        let mut queue = BroadcastQueue::default();
        let id = MessageId::random();
        queue.jobs.push_back(told_job(&id));
        queue.bytes = 1;
        let now = Instant::now();
        let kept = queue.expire(now + tuning::BROADCAST_WAIT_MAX_AGE / 2);
        assert!(
            kept.no_peer_joined.is_empty(),
            "half of the age is not the age"
        );
        let expired = queue.expire(now + tuning::BROADCAST_WAIT_MAX_AGE);
        assert_eq!(
            expired.no_peer_joined,
            [id],
            "its author heard ok, so it is news"
        );
        assert!(queue.jobs.is_empty(), "no peer gets it later");
        assert_eq!(queue.bytes, 0, "the charge is free");
    }

    #[test]
    fn a_broadcast_past_the_count_cap_is_refused() {
        let mut queue = BroadcastQueue::default();
        for _ in 0..tuning::BROADCAST_QUEUE_JOBS_CAP - 1 {
            queue.jobs.push_back(told_job(&MessageId::random()));
        }
        assert!(queue.fits(1), "up to the cap");
        queue.jobs.push_back(told_job(&MessageId::random()));
        assert!(!queue.fits(1), "bytes are free, the count is not");
    }

    fn pending(reply: BroadcastReply) -> Pending {
        Pending {
            stage: Stage::Text(MessageBody::try_new("large").expect("a legal body")),
            reply,
            charge: 1,
            admitted: Instant::now(),
        }
    }

    #[test]
    fn a_leave_answers_a_broadcast_that_is_not_composed_yet() {
        let mut queue = BroadcastQueue::default();
        let (reply, mut answer) = oneshot::channel();
        queue
            .pending
            .push_back(pending(BroadcastReply::Session(reply)));
        queue.bytes = 1;
        queue.fail_all(&Output::silent());
        let outcome = answer.try_recv().expect("the caller is answered");
        assert!(
            outcome.is_err_and(|error| error.to_string().contains("left the gossip")),
            "the error says why the message is not out"
        );
        assert!(
            queue.pending.is_empty(),
            "nothing is composed after the leave"
        );
        assert_eq!(queue.bytes, 0, "nothing waits");
    }

    #[tokio::test]
    async fn a_broadcast_that_is_not_composed_asks_for_a_turn() {
        let (wake, mut requests) = mpsc::channel(4);
        let mut queue = BroadcastQueue::default();
        queue.set_wake(wake);
        let (reply, _answer) = oneshot::channel();
        queue
            .pending
            .push_back(pending(BroadcastReply::Session(reply)));
        queue.schedule();
        assert!(
            matches!(
                requests.recv().await,
                Some(SessionRequest::Queue(QueueTurn::NextBatch))
            ),
            "no job waits, and the text still has to be composed"
        );
    }

    #[test]
    fn a_leave_reports_each_accepted_job_in_1_event() {
        let (events, mut seen) = mpsc::unbounded_channel();
        let out = Output::capture(events);
        let mut queue = BroadcastQueue::default();
        let ids = [MessageId::random(), MessageId::random()];
        for id in &ids {
            queue.jobs.push_back(told_job(id));
        }
        queue.bytes = 2;
        queue.fail_all(&out);
        let event = seen.try_recv().expect("a drop is news");
        assert!(
            matches!(
                &event,
                OutputEvent::BroadcastDropped { ids: dropped, reason: BroadcastDropReason::NodeLeft }
                    if *dropped == ids
            ),
            "got {event:?}"
        );
        assert!(seen.try_recv().is_err(), "1 event for both");
    }

    #[tokio::test]
    async fn a_full_channel_still_gets_one_request_for_the_next_batch() {
        let (wake, mut requests) = mpsc::channel(1);
        wake.try_send(SessionRequest::Wake(mpsc::channel(1).0))
            .expect("nothing was sent yet, so there is room for 1");
        let mut queue = BroadcastQueue::default();
        queue.set_wake(wake.clone());
        let (reply, _answer) = oneshot::channel();
        queue
            .jobs
            .push_back(waiting_job(BroadcastReply::Session(reply)));
        queue.schedule();
        queue.schedule();
        assert!(
            requests.recv().await.is_some(),
            "the request that filled it"
        );
        assert!(
            matches!(
                requests.recv().await,
                Some(SessionRequest::Queue(QueueTurn::NextBatch))
            ),
            "the wake is not lost"
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), requests.recv())
                .await
                .is_err(),
            "2 calls ask for 1 batch"
        );
    }

    /// A queue with 1 waiting job and a room that the test sets.
    fn queue_with_room(
        has_room: bool,
    ) -> (
        BroadcastQueue,
        watch::Sender<Room>,
        mpsc::Receiver<SessionRequest>,
    ) {
        let (wake, requests) = mpsc::channel(1);
        let (room, watched) = watch::channel(Room { has_room });
        let mut queue = BroadcastQueue::default();
        queue.set_wake(wake);
        queue.room = Some(RoomWatch::Injected(watched));
        queue.jobs.push_back(told_job(&MessageId::random()));
        (queue, room, requests)
    }

    fn open(queue: &mut BroadcastQueue) -> bool {
        queue.open(true, || unreachable!("the test sets the room"))
    }

    #[tokio::test]
    async fn no_room_sends_no_batch_and_room_again_goes_on() {
        let (mut queue, room, mut requests) = queue_with_room(false);
        assert!(!open(&mut queue), "there is no room");
        assert!(!open(&mut queue), "there is still no room");
        room.send(Room { has_room: true })
            .expect("the queue watches");
        assert!(
            matches!(
                requests.recv().await,
                Some(SessionRequest::Queue(QueueTurn::RoomChanged))
            ),
            "the loop hears of the room"
        );
        assert!(open(&mut queue), "there is room");
        assert!(queue.room_wait.is_none(), "nothing is left to wait for");
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), requests.recv())
                .await
                .is_err(),
            "2 refusals left 1 task, which is gone"
        );
    }

    #[tokio::test]
    async fn an_empty_queue_waits_for_no_room() {
        let (mut queue, _room, _requests) = queue_with_room(false);
        open(&mut queue);
        assert!(queue.room_wait.is_some(), "a job waits");
        queue.fail_all(&Output::silent());
        assert!(queue.room_wait.is_none(), "the leave ends the wait");
        open(&mut queue);
        assert!(queue.room_wait.is_none(), "no job, so no task");
    }

    #[test]
    fn a_wait_for_room_does_not_end_a_started_job() {
        let mut queue = BroadcastQueue::default();
        queue
            .jobs
            .push_back(split_job(1, BroadcastReply::Session(oneshot::channel().0)));
        queue.bytes = 1;
        let later = Instant::now() + REASSEMBLY_STALE;
        queue.hold_started(later);
        queue.expire(later);
        assert_eq!(queue.jobs.len(), 1, "it waited for room, not for a peer");
    }

    fn next_shard(queue: &BroadcastQueue) -> Vec<usize> {
        let jobs = queue.jobs.iter();
        jobs.filter_map(|job| match &job.frames {
            Frames::Shards(run) => Some(run.next),
            Frames::Single(_) => None,
        })
        .collect()
    }

    #[test]
    fn a_split_job_starts_over_only_when_no_peer_is_left() {
        let mut queue = BroadcastQueue::default();
        let (reply, mut answer) = oneshot::channel();
        queue
            .jobs
            .push_back(split_job(1, BroadcastReply::Session(reply)));
        queue.bytes = 1;
        let now = Instant::now();

        queue.follow_peers(true, now);
        assert_eq!(next_shard(&queue), [1], "a second peer still takes it");

        let lost = now + REASSEMBLY_STALE * 2;
        queue.follow_peers(false, lost);
        assert_eq!(next_shard(&queue), [0], "the next peer needs the head");
        queue.follow_peers(true, lost);
        assert_eq!(next_shard(&queue), [0], "a peer came, from the start");
        assert!(
            !queue.jobs[0].frames.started(),
            "so its caller hears that it waits for a peer"
        );
        assert!(answer.try_recv().is_err(), "no ok while nobody has it");
        queue.expire(lost + REASSEMBLY_STALE);
        assert_eq!(
            queue.jobs.len(),
            1,
            "the wait for a peer counts from the loss"
        );
    }

    /// A queue whose first split job settles, owed to 1 peer, and the answer of its caller.
    fn settling_queue() -> (BroadcastQueue, oneshot::Receiver<anyhow::Result<Accepted>>) {
        let (reply, answer) = oneshot::channel();
        let job = split_job(2, BroadcastReply::Session(reply));
        let frame = Message::new_joined(&MeshId::from("mesh"), &Nickname::from("author"))
            .sign(&Identity::generate());
        let message = frame.authored();
        let owed = [(AuthorKey::from([1; 32]), Nickname::from("slow-otter"))];
        let queue = BroadcastQueue {
            bytes: 1,
            settling: Some(Settle {
                job,
                message,
                peers: Settling::new(owed, Instant::now()),
                _look: None,
            }),
            ..BroadcastQueue::default()
        };
        (queue, answer)
    }

    #[test]
    fn a_leave_while_a_body_settles_is_an_error_for_its_caller() {
        let (mut queue, mut answer) = settling_queue();

        queue.fail_all(&Output::silent());

        let outcome = answer.try_recv().expect("the caller is answered");
        assert!(outcome.is_err(), "nobody can pull from a node that left");
        assert!(queue.settling.is_none(), "nothing is left to settle");
    }

    #[test]
    fn short_broadcasts_pass_a_body_that_settles_and_split_ones_wait() {
        let (mut queue, _answer) = settling_queue();
        queue
            .jobs
            .push_back(split_job(0, BroadcastReply::Session(oneshot::channel().0)));
        for _ in 0..tuning::BROADCAST_PASSES_PER_SECOND * 3 {
            queue.jobs.push_back(told_job(&MessageId::random()));
        }

        assert_eq!(
            single_ids(&mut queue, Instant::now()),
            tuning::BROADCAST_PASSES_PER_SECOND * 3,
            "no send is going on that they could slow"
        );
        assert_eq!(queue.jobs.len(), 1, "the next split one stays");
    }

    #[test]
    fn a_body_that_nobody_has_starts_over_for_the_members_that_are_there() {
        let (mut queue, mut answer) = settling_queue();
        queue.peer_gone(&AuthorKey::from([1; 32]));

        queue.start_over(Instant::now());

        assert!(queue.settling.is_none(), "it is a job again");
        assert_eq!(next_shard(&queue), [0], "from its first shard");
        assert!(answer.try_recv().is_err(), "no ok while nobody has it");
    }

    #[test]
    fn a_body_that_every_owed_peer_left_is_taken_back() {
        let (mut queue, mut answer) = settling_queue();
        queue.peer_gone(&AuthorKey::from([1; 32]));

        queue.follow_peers(false, Instant::now());

        assert!(queue.settling.is_none(), "it waits for a peer again");
        assert_eq!(next_shard(&queue), [0], "from its first shard");
        assert!(answer.try_recv().is_err(), "no ok while nobody has it");
    }

    fn single_ids(queue: &mut BroadcastQueue, now: Instant) -> usize {
        std::iter::from_fn(|| queue.take_passing(now)).count()
    }

    #[test]
    fn a_short_broadcast_passes_a_split_one_a_few_times_a_second() {
        let mut queue = BroadcastQueue::default();
        queue
            .jobs
            .push_back(split_job(1, BroadcastReply::Session(oneshot::channel().0)));
        for _ in 0..tuning::BROADCAST_PASSES_PER_SECOND + 2 {
            queue.jobs.push_back(told_job(&MessageId::random()));
        }
        let now = Instant::now();
        assert_eq!(
            single_ids(&mut queue, now),
            tuning::BROADCAST_PASSES_PER_SECOND,
            "the rest wait for the next second"
        );
        assert_eq!(
            single_ids(&mut queue, now + std::time::Duration::from_secs(1)),
            2,
            "a second later there are passes again"
        );
        assert_eq!(queue.jobs.len(), 1, "the split one stays");
    }

    #[test]
    fn no_split_broadcast_passes_and_none_passes_a_short_one() {
        let mut queue = BroadcastQueue::default();
        queue
            .jobs
            .push_back(split_job(1, BroadcastReply::Session(oneshot::channel().0)));
        queue
            .jobs
            .push_back(split_job(0, BroadcastReply::Session(oneshot::channel().0)));
        assert!(
            queue.take_passing(Instant::now()).is_none(),
            "a second split one waits its turn"
        );
        let mut short = BroadcastQueue::default();
        short.jobs.push_back(told_job(&MessageId::random()));
        short.jobs.push_back(told_job(&MessageId::random()));
        assert!(
            short.take_passing(Instant::now()).is_none(),
            "short ones keep their order"
        );
    }

    #[test]
    fn a_missed_peer_of_an_answered_broadcast_is_an_event() {
        let (events, mut seen) = mpsc::unbounded_channel();
        let out = Output::capture(events);
        let id = MessageId::random();
        super::report_not_reached(&out, id.clone(), Vec::new());
        assert!(seen.try_recv().is_err(), "nobody missed, no news");
        let peers = vec![Nickname::from("slow-otter")];
        super::report_not_reached(&out, id.clone(), peers.clone());
        let event = seen.try_recv().expect("a missed peer is news");
        assert!(
            matches!(
                &event,
                OutputEvent::BroadcastNotReached { id: missed, not_reached }
                    if *missed == id && *not_reached == peers
            ),
            "got {event:?}"
        );
    }
}
