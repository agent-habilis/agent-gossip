use std::collections::{HashMap, HashSet, VecDeque};
#[cfg(feature = "host")]
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use habilis_network::embed::EventLoopState;
use habilis_network::ops::SendVerdict;
#[cfg(feature = "host")]
use habilis_network::ops::blob::{BlobServer, ContentId};
use habilis_network::protocol::messages::{Authored, Verified, WireFrame};
use habilis_network::protocol::reassembly::RepairTicket;
use habilis_network::protocol::{
    AuthorKey, Channel, DedupKey, MeshId, Nickname, ShardGroup, UnixSecs,
};
use habilis_network::util::bounded_fifo_set::BoundedFifoSet;
use habilis_network::util::clock::Instant;
use n0_future::time::Instant as TokioInstant;
use tokio::sync::mpsc;
use tokio::sync::oneshot::{Receiver, Sender};

#[cfg(feature = "host")]
use crate::a2a::a2a_binding::{self, A2aBinding};
use crate::a2a::approval_verdict::ApprovedResult;
use crate::a2a::broadcast_queue::BroadcastQueue;
use crate::a2a::extensions::{
    META_PROGRESS, META_SEQ, META_STATUS_TEXT, META_STATUS_TRUNCATED, META_WAITING,
};
#[cfg(feature = "host")]
use crate::a2a::rpc_error::A2aRequest;
use crate::a2a::rpc_error::{self, RpcError};
use crate::a2a::send_outcome::SendOutcome;
use crate::a2a::session_request::SessionRequest;
#[cfg(feature = "adversarial")]
use crate::a2a::session_request::TaskProbe;
use crate::a2a::shard_serves::ShardServes;
use crate::a2a::status_update_params::{Progress, capped_text, clean_label, last_result};
use crate::a2a::surfaced_event::SurfacedState;
use crate::a2a::task_list_file::{TaskListFile, role_of_entry};
use crate::a2a::task_phase::{PhaseLeg, ReachablePhases, TaskPhase};
#[cfg(feature = "adversarial")]
use crate::a2a::task_record::ClosedTask;
use crate::a2a::task_record::{ClosedTasks, TaskRecord};
use crate::a2a::unconfirmed_cancels::UnconfirmedCancels;
use crate::a2a::waited_ping_round::WaitedPingRound;
use crate::a2a::{
    META_LABEL, TaskId, TaskState, Waiting, broadcast_params, node, task_record, tuning,
};
#[cfg(feature = "host")]
use crate::cli::daemon_ownership::DaemonOwnership;
use crate::emission::{Output, OutputEvent, SurfacedTap};

/// The tapped `Output` plus its surfaced-event receiver — the app's slice of the
/// daemon's surfacing plumbing, assembled by the caller (CLI / api / MCP) from
/// its base `Output` and handed to [`A2aApp::new_with_io`].
pub(crate) struct SurfacedIo {
    output: Output,
    surfaced_rx: mpsc::Receiver<OutputEvent>,
    tap: SurfacedTap,
    /// Startup diagnostics this product announces alongside the engine's bare
    /// `Ready`: the port *we* bound.
    startup: Startup,
}

/// What [`StartupSink`] splices into the engine's identity-only `Ready`.
#[derive(Debug, Default, Clone)]
pub(crate) struct Startup {
    pub(crate) a2a_port: Option<u16>,
    /// Set when the engine emits `Ready`, so that the daemon can tell an error of its start from an
    /// error of its run. The sink is owned by the engine, and the starter reads the flag.
    pub(crate) ready_seen: Arc<AtomicBool>,
}

/// Renders `Ready` with this product's startup diagnostics attached, and passes
/// every other engine surfacing straight through.
///
/// The engine emits mesh identity and nothing else — it has no notion of what
/// we serve on localhost, so the app attaches the `a2a_port` here.
struct StartupSink {
    output: Output,
    startup: Startup,
}

impl habilis_network::embed::NodeSink for StartupSink {
    fn emit(&self, event: habilis_network::embed::NodeEvent) {
        use habilis_network::embed::NodeEvent;
        if let NodeEvent::Ready {
            mesh,
            name,
            nickname,
        } = &event
        {
            self.startup.ready_seen.store(true, Ordering::Release);
            self.output.ready(crate::emission::ReadyParams {
                mesh,
                name,
                nickname,
                a2a_port: self.startup.a2a_port,
            });
            return;
        }
        self.output.emit(event);
    }
}

impl SurfacedIo {
    /// Tap `base` so every surfaced event is mirrored into the ring receiver.
    pub(crate) fn new(base: Output) -> Self {
        let (tap, rx) = SurfacedTap::channel(tuning::SURFACED_TAP_CAP);
        Self {
            output: base.set_tap(tap.clone()),
            surfaced_rx: rx,
            tap,
            startup: Startup::default(),
        }
    }

    /// A tap small enough that a test fills it while the loop drains it.
    #[cfg(test)]
    pub(crate) fn with_tap_capacity(base: Output, capacity: usize) -> Self {
        let (tap, rx) = SurfacedTap::channel(capacity);
        Self {
            output: base.set_tap(tap.clone()),
            surfaced_rx: rx,
            tap,
            startup: Startup::default(),
        }
    }

    /// Attach this product's startup diagnostics to the `ready` announcement.
    /// The in-process paths skip it — they bind no port.
    #[cfg(feature = "host")]
    pub(crate) fn set_startup(mut self, startup: Startup) -> Self {
        self.startup = startup;
        self
    }

    /// The engine sink for this tapped `Output`: a clone shared with the app's
    /// renderer, wrapped as a [`NodeSink`](habilis_network::embed::NodeSink) so the engine emits `NodeEvent`s
    /// through the *same* tap the app's own `Output` writes to. Both feed the
    /// surfaced-events ring in surfacing order.
    pub(crate) fn sink(&self) -> impl habilis_network::embed::NodeSink + 'static {
        StartupSink {
            output: self.output.clone(),
            startup: self.startup.clone(),
        }
    }
}

/// All a2a-application state the event loop owns, split out of
/// `EventLoopState` so the mesh engine and the a2a layer keep disjoint state.
pub(crate) struct A2aApp {
    /// In-flight tasks this node is a party to, keyed by `task_id`
    /// (see [`crate::a2a::task_record`]). The coarse state machine + the two
    /// task timers (debounce sweep, keepalive) read/write this;
    /// the agent owns the content. Third-party relays never insert here.
    pub tasks: HashMap<TaskId, TaskRecord>,
    /// Tasks the sweep reaped after they closed, with their peer and last
    /// state. The record goes 2 min after close, but a relay can deliver a
    /// leg of it hours later, and the peer can still ask for the task.
    pub closed_tasks: ClosedTasks,
    /// `Message::dedup_key` of every chat line surfaced, the same
    /// `(pubkey, id)` key the engine dedups on. The engine forgets a key after
    /// a bounded count of frames, and a relay can then deliver the line again.
    pub surfaced_chat: BoundedFifoSet<DedupKey>,
    /// Outstanding gossip A2A RPC calls: an `a2a_req` was sent to a
    /// peer and we're waiting for its `a2a_resp` (matched by `rpc_id`) or the
    /// call's deadline. Fulfilled directly by the matching response frame.
    /// Bounded by [`POLL_WAITERS_CAP`](crate::a2a::tuning::POLL_WAITERS_CAP).
    pub a2a_waiters: Vec<A2aWaiter>,
    #[cfg(feature = "host")]
    /// The blob channel's serving endpoint + content-addressed store, bound
    /// lazily on the first large-file offload (an `a2a artifact`/`call --file`)
    /// and kept for the process lifetime so its address stays stable while we're
    /// alive to serve. `None` until the first offload; closed on shutdown.
    pub blob_server: Option<BlobServer>,
    #[cfg(feature = "host")]
    /// Blob groups of openings that never reached a worker, for the next task sweep to evict. A
    /// group is named by its task, whose record the call took back. Bounded by
    /// `ORPHAN_BLOBS_CAP`: past it the oldest is forgotten, and the caps of the blob store evict
    /// its blob.
    orphan_blobs: VecDeque<ContentId>,
    /// Ends owed to peers: a task that this node ended by a leg of its own, whose peer still beats
    /// as if it never got that leg. The receive path sends them after the frame that owed one, so it
    /// holds one frame's pushes at most.
    owed_ends: Vec<(TaskId, AuthorKey)>,
    pub(crate) unconfirmed_cancels: UnconfirmedCancels,
    /// Tasks that a frame put in doubt, with the key of the worker: a beat showed a leg that never
    /// arrived, or the worker refused an approval. The receive path asks each worker for its task
    /// after that frame, so the Vec holds one frame's pushes at most.
    to_ask: Vec<(TaskId, AuthorKey)>,
    /// The localhost A2A JSON-RPC binding's bound port + bearer token, set by
    /// [`serve_a2a`](Self::serve_a2a) when `--a2a-serve` is on. `None` (the
    /// default) means no local binding; the fields are written to the session
    /// state file (the local client's mode-600 discovery channel) at startup.
    a2a_port: Option<u16>,
    #[cfg_attr(
        not(feature = "host"),
        expect(dead_code, reason = "a page serves no localhost binding")
    )]
    a2a_token: Option<String>,
    /// The member key of this node on its mesh, or `None` where no file keeps one. The state file
    /// shows it as `member`.
    #[cfg_attr(
        not(feature = "host"),
        expect(dead_code, reason = "a page keeps no member key")
    )]
    member: Option<AuthorKey>,
    #[cfg(feature = "host")]
    /// The session that owns this daemon and the MCP server that holds it, for the state file.
    ownership: DaemonOwnership,
    /// The task list a status line reads, beside the state file. `None` where the daemon keeps no
    /// state file of its own (an in-process session).
    task_list: Option<TaskListFile>,
    /// The a2a layer's concrete render sink (the tapped `Output`). Used for
    /// a2a-specific surfacings (`print_task` / `task_message` / `print_message`
    /// / `task_timeout`) the engine's generic `NodeSink` doesn't cover; generic
    /// events reach the same tap through `ctx.sink`.
    pub(crate) output: Output,
    pub(crate) broadcasts: BroadcastQueue,
    /// The surfaced-events ring + long-poll waiters (the `poll`/`fetch`
    /// history). Held here so the daemon engine never names its element type.
    pub(crate) surfaced: SurfacedState,
    pub(crate) waited_ping: WaitedPingRound,
    /// Receiver end of the `Output` tap, drained into [`surfaced`](Self::surfaced)
    /// each loop iteration. `None` for a detached test `A2aApp` (no live loop).
    pub(crate) surfaced_rx: Option<mpsc::Receiver<OutputEvent>>,
    /// The sender end of the tap, kept to read how many events it dropped.
    surfaced_tap: Option<SurfacedTap>,
    /// Our own task legs waiting to enter the task record, 1 queue for each task, in the order they
    /// were sent. A leg enters it when the peer got it, and never before an earlier leg of its task
    /// has been settled: the record of a task then holds only what the peer got, in the order the
    /// peer got it. The order matters inside 1 task (a leg that comes before its predecessor is
    /// ignored by the state machine) and nowhere else: the legs of 1 task go to 1 peer and touch 1
    /// record, so a peer that does not answer holds back only its own tasks. All the queues
    /// together hold at most [`tuning::OWN_LEGS_CAP`] legs, and a queue that is empty is removed.
    own_legs: HashMap<TaskId, VecDeque<QueuedLeg>>,
    /// The place of the next own leg in send order. Each queued leg keeps its number, and the legs
    /// that are ready in 1 drain are returned sorted by it, so that the order of the queues in the map
    /// (random per process) never shows.
    next_own_leg: u64,
    /// Our own content legs whose send has no outcome yet. Each enters the dev log and the shard
    /// cache only if it was sent: a repair ask is served from the cache, so a leg whose send failed
    /// would otherwise reach the peer after the user was told it failed.
    pub(crate) unsent_legs: Vec<UnsentLeg>,
    /// The id and the addressee of each directed frame and task message we sent.
    /// Frame ids ride in cleartext headers, so any member can name one: a
    /// receipt counts only from the peer the frame went to.
    pub(crate) sent_refs: BoundedFifoSet<(String, AuthorKey)>,
    /// The senders of the shards that peers asked for.
    pub(crate) serves: ShardServes<Verified>,
    /// The session channel of the loop, which the next shard of a sender is asked for through.
    pub(crate) serve_wake: Option<mpsc::Sender<SessionRequest>>,
    /// Each complete that did not start, and when. The engine gives it once, so the app sends it
    /// again for [`tuning::COMPLETE_RESEND_FOR`]. At most [`tuning::UNSENT_COMPLETES_CAP`]; the
    /// oldest is dropped, and its author then names this node as not reached.
    pub(crate) unsent_completes: VecDeque<(RepairTicket, Instant)>,
    /// How many cached shard frames this node re-sent to requesters. Adversarial-suite only: it
    /// proves that a repair ask was served, whatever else delivers the body.
    #[cfg(feature = "adversarial")]
    pub(crate) shards_resent: usize,
    /// How many task legs that arrive are still to be dropped. Adversarial-suite only: it stands
    /// for a frame that the overlay loses after its sender counted it as sent.
    #[cfg(feature = "adversarial")]
    pub(crate) legs_to_drop: usize,
}

/// Own frames that enter the dev log and the shard cache once `sent` resolves to true.
pub(crate) struct UnsentLeg {
    pub(crate) frames: Vec<Verified>,
    /// A big shard group's wire frames, for the `shard/repair` cache.
    pub(crate) cache: Option<(ShardGroup, Vec<WireFrame>)>,
    pub(crate) sent: Receiver<bool>,
}

fn bytes_of(frames: &[WireFrame]) -> usize {
    frames.iter().map(WireFrame::len).sum()
}

impl UnsentLeg {
    fn held_bytes(&self) -> usize {
        let frames: usize = self.frames.iter().map(|frame| frame.wire_len()).sum();
        let cache: usize = self
            .cache
            .as_ref()
            .map_or(0, |(_, cached)| bytes_of(cached));
        frames + cache
    }
}

/// An own task leg to ingest into the task record once the peer got it.
pub(crate) struct DeliveredLeg {
    pub(crate) echo: Authored,
    pub(crate) task_id: TaskId,
}

struct QueuedLeg {
    /// The place of the leg in send order, among all the own legs.
    send_order: u64,
    leg: DeliveredLeg,
    /// The verdict of the send of the leg. Resolved when the send has an outcome.
    delivered: Receiver<SendVerdict>,
    /// The outcome as of the last poll. Read it with `poll_outcome`.
    outcome: SendOutcome,
}

impl QueuedLeg {
    /// The outcome of the send by now. Every reader asks here, so that none of them uses the verdict up.
    fn poll_outcome(&mut self) -> SendOutcome {
        let ends_the_task = matches!(
            task_record::own_phase_leg(&self.leg.echo),
            Some(PhaseLeg::End(_))
        );
        let polled = self.delivered.try_recv();
        self.outcome = self.outcome.after(&polled, ends_the_task);
        self.outcome
    }
}

/// The legs at the head of one task queue whose send has an outcome, in order: the ones that the
/// record takes. A leg without an outcome stops the walk, and each other leg is dropped.
fn take_settled_head(queue: &mut VecDeque<QueuedLeg>) -> Vec<(u64, DeliveredLeg)> {
    let mut ready = Vec::new();
    while let Some(head) = queue.front_mut() {
        let outcome = head.poll_outcome();
        if outcome == SendOutcome::Pending {
            break;
        }
        let Some(QueuedLeg {
            send_order, leg, ..
        }) = queue.pop_front()
        else {
            break;
        };
        if outcome == SendOutcome::Counts {
            ready.push((send_order, leg));
        }
    }
    ready
}

impl A2aApp {
    /// Build a detached a2a-application state (a silent sink, no surfacing tap)
    /// — for unit tests that drive handlers without a live event loop.
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::with_surfacing(Output::silent(), None)
    }

    /// Build the a2a-application state wired to a live surfacing tap: the tapped
    /// `Output` for a2a renders and the receiver drained into the ring.
    pub(crate) fn new_with_io(io: SurfacedIo) -> Self {
        let SurfacedIo {
            output,
            surfaced_rx,
            tap,
            // Consumed by `sink()`, which the caller already built.
            startup: _,
        } = io;
        Self::with_surfacing(output, Some((surfaced_rx, tap)))
    }

    /// `tap` is the receiver and the sender of the surfacing tap, `None` for a detached test
    /// `A2aApp` that has no live loop to drain it.
    fn with_surfacing(
        output: Output,
        tap: Option<(mpsc::Receiver<OutputEvent>, SurfacedTap)>,
    ) -> Self {
        let (surfaced_rx, surfaced_tap) = tap.unzip();
        Self {
            tasks: HashMap::new(),
            closed_tasks: ClosedTasks::new(tuning::TASKS_CAP),
            surfaced_chat: BoundedFifoSet::new(tuning::CHAT_SURFACED_IDS_CAP),
            a2a_waiters: Vec::new(),
            #[cfg(feature = "host")]
            blob_server: None,
            #[cfg(feature = "host")]
            orphan_blobs: VecDeque::new(),
            owed_ends: Vec::new(),
            unconfirmed_cancels: UnconfirmedCancels::default(),
            to_ask: Vec::new(),
            a2a_port: None,
            a2a_token: None,
            member: None,
            #[cfg(feature = "host")]
            ownership: DaemonOwnership::default(),
            task_list: None,
            output,
            broadcasts: BroadcastQueue::default(),
            surfaced: SurfacedState::new(),
            waited_ping: WaitedPingRound::default(),
            surfaced_rx,
            surfaced_tap,
            own_legs: HashMap::new(),
            next_own_leg: 0,
            unsent_legs: Vec::new(),
            sent_refs: BoundedFifoSet::new(tuning::CHAT_SURFACED_IDS_CAP),
            serves: ShardServes::default(),
            serve_wake: None,
            unsent_completes: VecDeque::new(),
            #[cfg(feature = "adversarial")]
            shards_resent: 0,
            #[cfg(feature = "adversarial")]
            legs_to_drop: 0,
        }
    }

    /// Say whether a new own task leg of `bytes` may wait for its send. Refuses past
    /// [`tuning::OWN_LEGS_CAP`] legs or [`tuning::OWN_LEGS_BYTES_CAP`] bytes.
    pub(crate) fn admit_own_leg(&self, bytes: usize) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.own_legs_len() < tuning::own_legs_cap(),
            "{} own task legs still wait for their send (limit {}), so this leg was not sent",
            self.own_legs_len(),
            tuning::own_legs_cap()
        );
        self.admit_own_bytes_within(bytes, tuning::own_legs_bytes_cap())
    }

    /// Say whether a new own content leg of `bytes` may wait for its send. Refuses past
    /// [`tuning::UNSENT_LEGS_CAP`] legs or [`tuning::UNSENT_LEGS_BYTES_CAP`] bytes.
    pub(crate) fn admit_unsent_leg(&self, bytes: usize) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.unsent_legs.len() < tuning::unsent_legs_cap(),
            "{} own content legs still wait for their send (limit {}), so this leg was not sent",
            self.unsent_legs.len(),
            tuning::unsent_legs_cap()
        );
        self.admit_unsent_bytes_within(bytes, tuning::unsent_legs_bytes_cap())
    }

    /// Count `count` cached shard frames that this node re-sent to a requester.
    #[cfg(feature = "adversarial")]
    pub(crate) fn note_shards_resent(&mut self, count: usize) {
        self.shards_resent += count;
    }

    /// How many own legs wait in all the queues together.
    pub(crate) fn own_legs_len(&self) -> usize {
        self.own_legs.values().map(VecDeque::len).sum()
    }

    /// The bytes of body that the own legs in the queues hold.
    pub(crate) fn own_legs_held_bytes(&self) -> usize {
        let queued = self.own_legs.values().flatten();
        let lengths = queued.map(|queued| queued.leg.echo.body.as_str().len());
        lengths.sum()
    }

    /// The bytes that the own content legs in the list hold: the sealed frames and the shard cache.
    pub(crate) fn unsent_legs_held_bytes(&self) -> usize {
        self.unsent_legs.iter().map(UnsentLeg::held_bytes).sum()
    }

    fn admit_own_bytes_within(&self, bytes: usize, budget: usize) -> anyhow::Result<()> {
        let held = self.own_legs_held_bytes();
        anyhow::ensure!(
            self.own_legs.is_empty() || held.saturating_add(bytes) <= budget,
            "{held} bytes of own task legs still wait for their send, the budget is {budget}, so this leg of {bytes} bytes was not sent"
        );
        Ok(())
    }

    fn admit_unsent_bytes_within(&self, bytes: usize, budget: usize) -> anyhow::Result<()> {
        let held = self.unsent_legs_held_bytes();
        anyhow::ensure!(
            self.unsent_legs.is_empty() || held.saturating_add(bytes) <= budget,
            "{held} bytes of own content legs still wait for their send, the budget is {budget}, so this leg of {bytes} bytes was not sent"
        );
        Ok(())
    }

    /// Queue an own task leg behind the legs of its task that were sent before it. `delivered`
    /// resolves to the verdict of its send.
    pub(crate) fn queue_own_leg(&mut self, leg: DeliveredLeg, delivered: Receiver<SendVerdict>) {
        let send_order = self.next_own_leg;
        self.next_own_leg += 1;
        self.own_legs
            .entry(leg.task_id.clone())
            .or_default()
            .push_back(QueuedLeg {
                send_order,
                leg,
                delivered,
                outcome: SendOutcome::Pending,
            });
    }

    /// The legs at the head of each task queue that the record takes, in the order they were sent
    /// (across the tasks too: the order of the queues in the map does not show). A leg whose send
    /// has no outcome yet holds back the legs of its own task behind it, and no other. A leg that
    /// the record does not take is dropped, and a queue that is empty is removed.
    pub(crate) fn take_delivered_legs(&mut self) -> Vec<DeliveredLeg> {
        let mut ready = Vec::new();
        for queue in self.own_legs.values_mut() {
            ready.extend(take_settled_head(queue));
        }
        self.own_legs.retain(|_, queue| !queue.is_empty());
        ready.sort_by_key(|(send_order, _)| *send_order);
        ready.into_iter().map(|(_, leg)| leg).collect()
    }

    /// The seq of the last own result of `task_id` that the peer got or can still get, and 0 for
    /// none: what the next result names. A result whose send failed is not named, because its agent
    /// heard so and sends the content again.
    pub(crate) fn last_own_result(&mut self, task_id: &TaskId) -> u64 {
        self.drain_delivered_legs();
        let taken = self
            .tasks
            .get(task_id)
            .map_or(0, |rec| rec.seqs.own_result());
        let can_arrive = self.legs_that_can_arrive(task_id);
        let results = can_arrive.filter_map(|leg| task_record::own_result_seq(&leg.echo));
        results.fold(taken, u64::max)
    }

    /// The queued own legs of `task_id` that the peer got or can still get. A leg whose send failed can
    /// stay in the queue behind a slow one, and it counts for nothing there.
    fn legs_that_can_arrive(&mut self, task_id: &TaskId) -> impl Iterator<Item = &DeliveredLeg> {
        let queued = self.own_legs.get_mut(task_id).into_iter().flatten();
        queued.filter_map(|queued| {
            (queued.poll_outcome() != SendOutcome::Dropped).then_some(&queued.leg)
        })
    }

    /// Remember that `ref_id` went to `to`, so its receipts can be checked.
    pub(crate) fn note_sent_ref(&mut self, ref_id: &str, to: &AuthorKey) {
        self.sent_refs.insert((ref_id.to_owned(), *to));
    }

    /// Ingest the own legs of `task_id` that wait on their delivery verdict, as delivered. Two
    /// callers, on the worker's side only: a new message of the initiator, which comes after those
    /// legs on this side, and the completion that the daemon sends on an approval, which counts at
    /// once as a cancel does. A leg whose send already failed is dropped, unless it is the result
    /// that `approved` means: the approval proves that this one reached the initiator, whatever its
    /// verdict said. The receipt of a leg can come after the peer's answer to it, and the answer
    /// must find the record where the leg put it.
    pub(crate) fn settle_own_legs_of(
        &mut self,
        task_id: &TaskId,
        approved: Option<ApprovedResult>,
    ) {
        let Some(queue) = self.own_legs.remove(task_id) else {
            return;
        };
        for mut queued in queue {
            // A leg that does not count never reached the peer as far as this node knows, and its
            // agent heard so. An approval proves only the result it approves, not a later leg.
            let is_dropped = queued.poll_outcome() == SendOutcome::Dropped;
            let leg = queued.leg;
            let is_proven = task_record::own_result_seq(&leg.echo).is_some_and(|seq| {
                approved.is_some_and(|approved| approved.other_than(seq).is_none())
            });
            if !is_dropped || is_proven {
                broadcast_params::ingest_own_leg(self, &leg.echo, &leg.task_id);
            }
        }
    }

    /// Every phase that `task_id` can reach once the own legs still waiting on their delivery have
    /// a verdict: the record learns of a leg only as the peer gets it, and drops one whose send
    /// failed.
    pub(crate) fn reachable_phases(&mut self, task_id: &TaskId) -> Option<ReachablePhases> {
        let rec = self.tasks.get(task_id)?;
        let (phase, role) = (rec.phase, rec.role);
        let can_arrive = self.legs_that_can_arrive(task_id);
        let legs = can_arrive.filter_map(|leg| task_record::own_phase_leg(&leg.echo));
        Some(legs.fold(ReachablePhases::of(phase), |reachable, leg| {
            reachable.with_queued(leg, role)
        }))
    }

    /// The tasks that a queued own leg can end. A path that cancels a task of its own accord leaves
    /// these alone: the peer can have the end already. The send of each leg gets its verdict by
    /// `SEND_BACKSTOP`, which is shorter than the default of `task_timeout_secs`, so a task leaves
    /// this set, with its end or without it. The drain comes first, so that a leg with a verdict is
    /// in the record and not in this set.
    pub(crate) fn ends_in_queue(&mut self) -> HashSet<TaskId> {
        let mut ending: HashSet<TaskId> = self.own_legs.keys().cloned().collect();
        ending.retain(|task_id| {
            let reachable = self.reachable_phases(task_id);
            reachable.is_some_and(|phases| phases.possible_end().is_some())
        });
        ending
    }

    /// The tasks that the sweep leaves alone, though their peer is silent: the ones that a queued
    /// own leg ends, and the approved ones whose approval call still waits for its answer. That
    /// answer is the word of the worker, and the deadline of the call bounds the wait.
    pub(crate) fn held_from_sweep(&mut self) -> HashSet<TaskId> {
        let mut held = self.ends_in_queue();
        let approvals = self
            .a2a_waiters
            .iter()
            .filter_map(|waiter| self.approval_in_wait(waiter).cloned());
        held.extend(approvals);
        held
    }

    /// The task whose approval `waiter` still waits on: the call approves, no later message of this
    /// node replaced it, and the record is still approved.
    fn approval_in_wait<'waiter>(&self, waiter: &'waiter A2aWaiter) -> Option<&'waiter TaskId> {
        let follow_up = waiter.follow_up.as_ref().filter(|sent| sent.approves)?;
        let record = self.tasks.get(&follow_up.task_id)?;
        (record.seqs.sent() == follow_up.seq && record.phase == TaskPhase::Approved)
            .then_some(&follow_up.task_id)
    }

    /// What the error of a call that ends with no answer adds. Nothing sends an approval again, so
    /// its caller must hear that it has to.
    fn unanswered_note(&self, waiter: &A2aWaiter) -> &'static str {
        match self.approval_in_wait(waiter) {
            Some(_) => UNANSWERED_APPROVAL,
            None => "",
        }
    }

    /// Ingest the own task legs that the record takes since the last call.
    pub(crate) fn drain_delivered_legs(&mut self) {
        for DeliveredLeg { echo, task_id } in self.take_delivered_legs() {
            broadcast_params::ingest_own_leg(self, &echo, &task_id);
        }
    }

    /// Drain the `Output` tap into the ring, keeping only pollable events, then
    /// fulfill any long-poll waiter the new events advanced past.
    pub(crate) fn drain_surfaced_ring(&mut self) {
        let tapped = self.surfaced_tap.as_ref().zip(self.surfaced_rx.as_mut());
        let (drained, lost) = tapped.map_or_else(Default::default, |(tap, rx)| tap.drain(rx));
        for event in drained {
            if node::is_pollable(&event) {
                self.surfaced.push(event);
            }
        }
        if lost > 0 {
            self.surfaced.push(OutputEvent::EventsLost { lost });
        }
        self.surfaced.fulfill_ready_poll_waiters();
    }

    /// Give the app the session channel of its loop, see [`BroadcastQueue::set_wake`].
    pub(crate) fn set_wake(&mut self, wake: mpsc::Sender<SessionRequest>) {
        self.serve_wake = Some(wake.clone());
        self.broadcasts.set_wake(wake);
    }

    #[cfg(feature = "host")]
    /// Take ownership of an already-bound localhost A2A binding: record its
    /// port + bearer token (for the state file) and spawn the HTTP task,
    /// returning the request channel the event loop services. Called by the
    /// CLI when `--a2a-serve` is set.
    pub(crate) fn serve_a2a(&mut self, binding: A2aBinding) -> mpsc::Receiver<A2aRequest> {
        self.a2a_port = Some(binding.port);
        self.a2a_token = Some(binding.token.clone());
        let (tx, rx) = mpsc::channel::<A2aRequest>(a2a_binding::REQUEST_QUEUE);
        a2a_binding::spawn(binding, tx);
        rx
    }

    #[cfg(feature = "host")]
    pub(crate) fn set_member(&mut self, member: Option<AuthorKey>) {
        self.member = member;
    }

    #[cfg(feature = "host")]
    pub(crate) fn set_ownership(&mut self, ownership: DaemonOwnership) {
        self.ownership = ownership;
    }

    #[cfg(feature = "host")]
    pub(crate) fn ownership(&self) -> DaemonOwnership {
        self.ownership
    }

    #[cfg(feature = "host")]
    pub(crate) fn set_task_list(&mut self, task_list: TaskListFile) {
        self.task_list = Some(task_list);
    }

    #[cfg(feature = "host")]
    pub(crate) fn task_list_path(&self) -> Option<&Path> {
        self.task_list.as_ref().map(TaskListFile::path)
    }

    /// Brings the status line's task list up to the task table; free when nothing changed.
    pub(crate) fn refresh_task_list(&mut self) {
        if let Some(task_list) = self.task_list.as_mut() {
            task_list.refresh(&self.tasks);
        }
    }

    #[cfg(feature = "adversarial")]
    pub(crate) fn serve_task_probe(&mut self, probe: TaskProbe) {
        match probe {
            TaskProbe::DropLegs { count, response } => {
                self.legs_to_drop = count;
                let _ = response.send(());
            }
            TaskProbe::StateOf { task_id, response } => {
                let open = self.tasks.get(&task_id).map(|record| record.phase.state());
                let closed = || self.closed_tasks.get(&task_id).map(ClosedTask::state);
                let _ = response.send(open.or_else(closed));
            }
        }
    }

    /// The task list a plugin draws, brought up to the task table first. `None` for a daemon with
    /// no state file, which keeps no list.
    pub(crate) fn task_list_document(&mut self) -> Option<String> {
        self.refresh_task_list();
        self.task_list.as_ref().map(TaskListFile::document)
    }

    /// Record this agent's role from its own entry of the meta document, and write it to the
    /// task list file at once, before the merge that changed it answers: a `session` run right after
    /// the merge reads the file.
    pub(crate) fn sync_role(&mut self, state: &EventLoopState) {
        let document = state.view(Channel::Meta);
        let own = state.identity().author_key().to_string();
        let role = role_of_entry(document.get(own.as_str()));
        if let Some(task_list) = self.task_list.as_mut() {
            task_list.set_role(role);
        }
        self.refresh_task_list();
    }

    pub(crate) fn remove_task_list(&self) {
        if let Some(task_list) = self.task_list.as_ref() {
            task_list.remove();
        }
    }

    #[cfg(feature = "host")]
    pub(crate) fn member(&self) -> Option<AuthorKey> {
        self.member
    }

    /// The a2a bind port + bearer token, if the local binding is on.
    #[cfg(feature = "host")]
    pub(crate) fn a2a_discovery(&self) -> Option<(u16, &str)> {
        self.a2a_port.zip(self.a2a_token.as_deref())
    }

    /// The bound a2a port (`0` when no local binding), for gossip-RPC ops that
    /// echo it.
    pub(crate) fn a2a_port(&self) -> u16 {
        self.a2a_port.unwrap_or_default()
    }

    /// Register an outstanding gossip A2A call. Returns the responder back
    /// (unregistered) when the registry is at `POLL_WAITERS_CAP`, so the
    /// caller can fail it fast instead of parking silently.
    #[must_use]
    pub(crate) fn register_a2a_waiter(&mut self, waiter: A2aWaiter) -> Option<A2aResponder> {
        if self.a2a_waiters.len() >= tuning::POLL_WAITERS_CAP {
            return Some(waiter.responder);
        }
        self.a2a_waiters.push(waiter);
        None
    }

    /// Take back the record that an opening call made at dispatch, because the worker was never
    /// reached or refused the task. The file of the call, held under the task id, goes to the next
    /// sweep.
    pub(crate) fn drop_opening(&mut self, opening: Option<&Opening>) {
        let Some(Opening { task_id, file, .. }) = opening else {
            return;
        };
        self.tasks.remove(task_id);
        if *file {
            self.orphan_call_file(task_id);
        }
    }

    /// Take back the record of an opening whose brief was sent and surfaced, and end its own `task`
    /// event, so the sender's task list does not keep a row for a task the worker never took.
    fn withdraw_opening(&mut self, opening: Option<&Opening>, mesh: &MeshId) {
        if let Some(Opening {
            task_id,
            sender: (author, author_key),
            ..
        }) = opening
        {
            self.surface_own_cancel(task_id, (author, author_key), mesh);
        }
        self.drop_opening(opening);
    }

    /// Surface an end that this node decided and that no leg carries, so the task list of its agent
    /// ends the row.
    pub(crate) fn surface_own_cancel(
        &self,
        task_id: &TaskId,
        (author, author_key): (&Nickname, &AuthorKey),
        mesh: &MeshId,
    ) {
        let Some(rec) = self.tasks.get(task_id) else {
            return;
        };
        let mesh = mesh.as_str().to_owned();
        let author = author.as_str().to_owned();
        let peer = rec.peer.as_str().to_owned();
        let label = rec.label.clone();
        self.output.task_message(OutputEvent::TaskMessage {
            id: String::new(),
            ts: UnixSecs::now(),
            mesh,
            author,
            author_key: *author_key,
            peer,
            task_id: task_id.as_str().to_owned(),
            state: Some(TaskState::Canceled),
            text: String::new(),
            label,
            payload: None,
            is_self: true,
        });
    }

    /// Take the parked call that `corr` names, so the caller can answer it now.
    pub(crate) fn take_a2a_waiter(
        &mut self,
        corr: &habilis_network::protocol::CorrId,
    ) -> Option<A2aWaiter> {
        let index = self
            .a2a_waiters
            .iter()
            .position(|waiter| waiter.corr == *corr)?;
        Some(self.a2a_waiters.swap_remove(index))
    }

    /// Resolve the waiter matching `corr` **from the peer we called** (`from_key`) with its
    /// JSON-RPC response `body`, and drop it. A response with no matching waiter, or one
    /// purporting to answer a call we made to a *different* peer (a forged reply with a guessed
    /// `corr`), is a no-op, and so is a reply that comes after the deadline: the waiter is gone.
    ///
    /// The `Task` that the response returns is reconciled with the record we hold. An error reply
    /// to an opening takes the record of the opening back.
    pub(crate) fn fulfill_a2a_waiter(
        &mut self,
        corr: &habilis_network::protocol::CorrId,
        from_key: &AuthorKey,
        body: &str,
    ) {
        let Some(index) = self
            .a2a_waiters
            .iter()
            .position(|waiter| waiter.corr == *corr && waiter.peer_key == *from_key)
        else {
            return;
        };
        let waiter = self.a2a_waiters.swap_remove(index);
        // An opening is kept only by a reply that names its task: an error, a reply that does
        // not parse and a reply about another task leave nothing that this node can follow.
        let answered = waiter.opening.as_ref().is_none_or(|opening| {
            !is_error_reply(body)
                && returned_task(body).is_some_and(|task| task.id == opening.task_id)
        });
        // The answer to this node's latest leg of the task shows the worker after that leg, so it
        // may correct the phase even with no new leg of the worker. An older answer may not: a
        // later leg of this node moved the record since.
        let latest: Option<&FollowUp> = waiter.follow_up.as_ref().filter(|follow_up| {
            self.tasks
                .get(&follow_up.task_id)
                .is_some_and(|rec| rec.seqs.sent() == follow_up.seq)
        });
        // An approval's answer shows the worker before its completion, or a worker that completes
        // by hand: it settles no phase, and the approval stays until the end.
        let latest_task = latest
            .filter(|follow_up| !follow_up.approves)
            .map(|follow_up| follow_up.task_id.clone());
        // The worker refused the approval: take it back, unless a later leg of this node already
        // replaced it.
        let refused = latest.filter(|follow_up| follow_up.approves && is_error_reply(body));
        if let Some(follow_up) = refused {
            let task_id = follow_up.task_id.clone();
            task_record::take_back_approval(&mut self.tasks, &task_id);
            // The two sides disagree on what is in review, so the worker's record must settle it.
            self.ask_for_task(&task_id, from_key);
        }
        if answered {
            self.reconcile_returned_task(from_key, body, latest_task.as_ref());
        } else {
            self.withdraw_opening(waiter.opening.as_ref(), &waiter.mesh);
        }
        waiter.responder.send_response(body);
    }

    /// Unlinks the spool files of the blobs of the `reaped` tasks and of the orphan groups.
    #[cfg(feature = "host")]
    pub(crate) async fn evict_blobs(&mut self, reaped: &[TaskId]) {
        let orphans = self.take_orphan_blobs();
        let Some(server) = self.blob_server.as_ref() else {
            return;
        };
        for task_id in reaped {
            server
                .evict_content(&ContentId::new(task_id.as_str()))
                .await;
        }
        for group in &orphans {
            server.evict_content(group).await;
        }
    }

    /// A browser serves no blobs.
    #[cfg(not(feature = "host"))]
    #[expect(clippy::unused_async, reason = "the host twin awaits the blob store")]
    pub(crate) async fn evict_blobs(&mut self, _reaped: &[TaskId]) {}

    #[cfg(feature = "host")]
    fn orphan_call_file(&mut self, task_id: &TaskId) {
        self.orphan_blob(ContentId::new(task_id.as_str()));
    }

    /// A browser serves no blobs, so a call leaves none behind.
    #[cfg(not(feature = "host"))]
    #[expect(clippy::unused_self, reason = "the host twin queues the blob group")]
    fn orphan_call_file(&mut self, _task_id: &TaskId) {}

    /// Queue the blob group `group` of a call that never reached a worker for the next sweep.
    #[cfg(feature = "host")]
    fn orphan_blob(&mut self, group: ContentId) {
        if self.orphan_blobs.len() >= tuning::ORPHAN_BLOBS_CAP {
            self.orphan_blobs.pop_front();
            tracing::warn!(
                "an orphan blob group was forgotten: its blob waits for the blob store caps"
            );
        }
        self.orphan_blobs.push_back(group);
    }

    /// Whether we have an outstanding A2A call to `peer` correlated by `corr` — the gate that
    /// keeps an unsolicited/forged response from being acted on.
    pub(crate) fn has_a2a_waiter(
        &self,
        corr: &habilis_network::protocol::CorrId,
        peer_key: &AuthorKey,
    ) -> bool {
        self.a2a_waiters
            .iter()
            .any(|waiter| waiter.corr == *corr && waiter.peer_key == *peer_key)
    }

    /// Owe `peer_key` the end of `task_id`. A task that is already owed is not listed twice.
    pub(crate) fn owe_end(&mut self, task_id: &TaskId, peer_key: &AuthorKey) {
        if !self.owed_ends.iter().any(|(owed, _)| owed == task_id) {
            self.owed_ends.push((task_id.clone(), *peer_key));
        }
    }

    /// Whether any end is owed.
    pub(crate) fn owes_ends(&self) -> bool {
        !self.owed_ends.is_empty()
    }

    pub(crate) fn take_owed_ends(&mut self) -> Vec<(TaskId, AuthorKey)> {
        std::mem::take(&mut self.owed_ends)
    }

    /// Owe `peer_key` the cancels that it has not confirmed, so that a sync with it delivers a
    /// missed cancel without waiting for a 30 s beat. Answers how many are owed.
    pub(crate) fn queue_sync_cancels(&mut self, peer_key: &AuthorKey, now: Instant) -> usize {
        let due = self.unconfirmed_cancels.due_for(peer_key, now);
        for task_id in &due {
            self.owe_end(task_id, peer_key);
        }
        due.len()
    }

    /// Ask the worker `peer_key` for `task_id` after this frame.
    pub(crate) fn ask_for_task(&mut self, task_id: &TaskId, peer_key: &AuthorKey) {
        self.to_ask.push((task_id.clone(), *peer_key));
    }

    /// The tasks that the receive path asks their workers about now.
    pub(crate) fn take_to_ask(&mut self) -> Vec<(TaskId, AuthorKey)> {
        std::mem::take(&mut self.to_ask)
    }

    #[cfg(feature = "host")]
    /// The blob groups the task sweep must evict: the groups of openings that never reached a
    /// worker. The groups of the tasks it reaps are named by the tasks, and the sweep evicts them
    /// by id.
    pub(crate) fn take_orphan_blobs(&mut self) -> Vec<ContentId> {
        Vec::from(std::mem::take(&mut self.orphan_blobs))
    }

    /// Reconcile the `Task` that a reply returned (a `SendMessage` result is `{"task":…}`, a
    /// `GetTask` result is the bare `Task`) with the record that this node holds. A reply that
    /// returns no task, or a task we hold no record of, changes nothing: only dispatch opens a
    /// record on this side.
    fn reconcile_returned_task(
        &mut self,
        peer_key: &AuthorKey,
        body: &str,
        latest_task: Option<&TaskId>,
    ) {
        let Some(returned) = returned_task(body) else {
            return;
        };
        // Only the task that this node's latest leg went into is answered by it.
        let answers_latest = latest_task == Some(&returned.id);
        // The worker echoes the label of the brief, so the alarm can name the task, and so can a
        // notice of a gap.
        task_record::set_label(&mut self.tasks, &returned.id, peer_key, returned.label);
        let gap = task_record::reconcile_initiator(
            &mut self.tasks,
            task_record::ReconcileParams {
                task_id: &returned.id,
                peer_key,
                snapshot: returned.snapshot,
                now: Instant::now(),
                answers_latest,
            },
        );
        // A question or an end that the record had not taken in. A lost one wakes the agent of the
        // sender; an approved end only ends the row, since the end leg after it is a replay.
        if let Some(gap) = gap {
            self.output.task_gap(&gap);
        }
    }

    /// The earliest A2A-call deadline, for the loop's `sleep_until_opt` arm.
    pub(crate) fn earliest_a2a_deadline(&self) -> Option<TokioInstant> {
        self.a2a_waiters.iter().map(|waiter| waiter.deadline).min()
    }

    /// Time out every A2A call past its deadline. An opening answers with its task, marked
    /// unconfirmed, because the record exists from dispatch and the worker may hold the task: the
    /// record stays, and the sweep cancels it if no leg of the worker arrives. Any other call
    /// answers with the timeout error.
    pub(crate) fn expire_a2a_waiters(&mut self, now: TokioInstant) {
        let (expired, survivors): (Vec<A2aWaiter>, Vec<A2aWaiter>) =
            std::mem::take(&mut self.a2a_waiters)
                .into_iter()
                .partition(|waiter| waiter.deadline <= now);
        self.a2a_waiters = survivors;
        for waiter in expired {
            let note = self.unanswered_note(&waiter);
            match self.unconfirmed_reply(&waiter) {
                Some(body) => waiter.responder.send_response(&body),
                None => waiter.responder.send_timeout_with(note),
            }
        }
    }

    /// The reply of an opening that timed out, when its record still exists.
    fn unconfirmed_reply(&self, waiter: &A2aWaiter) -> Option<String> {
        let task_id = &waiter.opening.as_ref()?.task_id;
        let rec = self.tasks.get(task_id)?;
        let task = rpc_error::unconfirmed_task(task_id, rec, &waiter.mesh);
        Some(serde_json::json!({ "result": { "task": task } }).to_string())
    }

    /// Time out every outstanding A2A call on shutdown.
    pub(crate) fn close_a2a_waiters(&mut self) {
        for waiter in std::mem::take(&mut self.a2a_waiters) {
            waiter.responder.send_timeout();
        }
    }

    /// A peer left the mesh gracefully. Waiters first: an opening that waits on the peer takes its
    /// record back, so the caller who is told that the peer left never sees a `task_timeout` for a
    /// task id it never got. The tasks that remain are then ended, but for one with a queued end and
    /// an approved one. A task held by a queued end that then fails stays open until the sweep,
    /// and closes with the reason of a timeout.
    pub(crate) fn peer_left(&mut self, (peer_key, peer): (&AuthorKey, &Nickname)) {
        self.drain_delivered_legs();
        self.fail_a2a_waiters_for_peer((peer_key, peer));
        let out = self.output.clone();
        let ending = self.ends_in_queue();
        task_record::fail_tasks_for_departed_peer(&mut self.tasks, (peer_key, &ending), &out);
    }

    /// Resolve every parked A2A call to `peer` with a peer-left error, now —
    /// the response can never arrive. The graceful-`Left` analogue of
    /// [`Self::expire_a2a_waiters`].
    pub(crate) fn fail_a2a_waiters_for_peer(&mut self, (peer_key, peer): (&AuthorKey, &Nickname)) {
        let survivors: Vec<A2aWaiter> = std::mem::take(&mut self.a2a_waiters)
            .into_iter()
            .filter_map(|waiter| {
                if waiter.peer_key == *peer_key {
                    let note = self.unanswered_note(&waiter);
                    self.withdraw_opening(waiter.opening.as_ref(), &waiter.mesh);
                    waiter.responder.send_peer_left(peer, note);
                    None
                } else {
                    Some(waiter)
                }
            })
            .collect();
        self.a2a_waiters = survivors;
    }
}

const UNANSWERED_APPROVAL: &str = "; the approval is not confirmed, the task stays approved, send the approval again if no end comes";

/// How a fulfilled/expired gossip A2A call's response is delivered, per
/// transport: the CLI/IPC path wants the JSON-RPC response string to print;
/// the in-process path wants the parsed response `Value`; the localhost
/// JSON-RPC binding wants the `Result<Value, RpcError>` its HTTP handler
/// returns (so an external A2A client's `message/send` to a peer is served
/// over the same request/response waiter — task creation over the compliant
/// transport).
pub(crate) enum A2aResponder {
    Ipc(Sender<String>),
    Typed(Sender<serde_json::Value>),
    Rpc(Sender<Result<serde_json::Value, RpcError>>),
}

impl A2aResponder {
    /// Deliver the peer's JSON-RPC response (`body` is the full
    /// `{"result"|"error"}` object string).
    pub(crate) fn send_response(self, body: &str) {
        match self {
            A2aResponder::Ipc(tx) => {
                let _ = tx.send(body.to_string());
            }
            A2aResponder::Typed(tx) => {
                let value = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
                let _ = tx.send(value);
            }
            A2aResponder::Rpc(tx) => {
                let _ = tx.send(rpc_result_from_body(body));
            }
        }
    }

    /// Deliver a timeout (no response arrived before the deadline).
    pub(crate) fn send_timeout(self) {
        self.send_timeout_with("");
    }

    fn send_timeout_with(self, note: &str) {
        self.send_error(&format!(
            "a2a request timed out (peer unreachable or slow){note}"
        ));
    }

    /// Deliver a peer-left error (the addressee broadcast a graceful `Left`,
    /// so no response can come).
    pub(crate) fn send_peer_left(self, peer: &Nickname, note: &str) {
        self.send_error(&format!("a2a peer '{peer}' left the mesh{note}"));
    }

    /// Fail the call with `-32000` and `message`, in each transport's shape.
    fn send_error(self, message: &str) {
        let error = || serde_json::json!({ "error": { "code": -32000, "message": message } });
        match self {
            A2aResponder::Ipc(tx) => {
                let _ = tx.send(error().to_string());
            }
            A2aResponder::Typed(tx) => {
                let _ = tx.send(error());
            }
            A2aResponder::Rpc(tx) => {
                let _ = tx.send(Err(RpcError {
                    code: -32000,
                    message: message.to_string(),
                }));
            }
        }
    }
}

/// The `Task` that a reply returned: its id, what it says about the task, and the label that the
/// worker echoes.
struct ReturnedTask {
    id: TaskId,
    snapshot: task_record::Snapshot,
    label: Option<String>,
}

/// The `Task` of a JSON-RPC response `body`. A `SendMessage` result is `{"task":…}`, and a
/// `GetTask` result is the bare `Task`; a v1.0 Task has no inline `kind`, so it is recognized by
/// its required `id` and `status.state`. `None` for a body that is no response or holds no task.
fn returned_task(body: &str) -> Option<ReturnedTask> {
    let value = serde_json::from_str::<serde_json::Value>(body).ok()?;
    let result = &value["result"];
    let task = if result.get("task").is_some() {
        &result["task"]
    } else {
        result
    };
    let id = task["id"].as_str().and_then(TaskId::from_uuid_str)?;
    let state = task["status"]["state"]
        .as_str()
        .and_then(|raw| serde_json::from_value(serde_json::Value::String(raw.to_owned())).ok())?;
    let meta = &task["metadata"];
    let mut text = meta[META_STATUS_TEXT]
        .as_str()
        .and_then(|text| capped_text(text, tuning::TASK_STATUS_TEXT_MAX_CHARS));
    if let Some(capped) = text.as_mut() {
        capped.truncated |= meta[META_STATUS_TRUNCATED].as_bool().unwrap_or(false);
    }
    let waiting = Waiting::parse_wire(meta.get(META_WAITING));
    let review = meta["mesh:review"].as_bool().unwrap_or(false);
    let snapshot = task_record::Snapshot {
        state,
        seq: meta[META_SEQ].as_u64(),
        progress: progress_of(meta),
        text,
        waiting,
        review,
        last_result: last_result(meta, &id),
    };
    let label = meta[META_LABEL].as_str().and_then(clean_label);
    Some(ReturnedTask {
        id,
        snapshot,
        label,
    })
}

/// The progress that a task's metadata states: a whole percentage from 0 to 100.
fn progress_of(meta: &serde_json::Value) -> Option<Progress> {
    let percent = u8::try_from(meta[META_PROGRESS].as_u64()?).ok()?;
    Progress::try_from(percent).ok()
}

/// Whether a peer's JSON-RPC response `body` is an error.
fn is_error_reply(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body).is_ok_and(|value| !value["error"].is_null())
}

/// Parse a peer's JSON-RPC response `body` (`{"result":…}` | `{"error":…}`)
/// into the `Result<Value, RpcError>` the localhost binding's HTTP handler
/// returns. A malformed/absent body reads as an internal error.
fn rpc_result_from_body(body: &str) -> Result<serde_json::Value, RpcError> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return Err(RpcError::internal("peer returned a malformed a2a response"));
    };
    if !value["error"].is_null() {
        let code: i64 = value["error"]["code"].as_i64().unwrap_or(-32603);
        let message: String = value["error"]["message"]
            .as_str()
            .unwrap_or("peer error")
            .to_string();
        return Err(RpcError { code, message });
    }
    Ok(value["result"].clone())
}

/// The task that an opening call made at dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Opening {
    pub(crate) task_id: TaskId,
    /// Whether the call attached a file, which the blob group named by the task holds.
    pub(crate) file: bool,
    /// Who sent the brief: the author of the own `task` event that ends a withdrawn opening.
    pub(crate) sender: (Nickname, AuthorKey),
}

/// An outstanding gossip A2A call, waiting for a response frame with a matching
/// correlation id `corr` from `peer`, or for `deadline` to elapse.
pub(crate) struct A2aWaiter {
    pub(crate) corr: habilis_network::protocol::CorrId,
    /// The key the call was sent to. A reply must be signed by this key: a nickname alone can be
    /// held by two members. Defence-in-depth: a reply without the random corr id is not forged.
    pub(crate) peer_key: AuthorKey,
    pub(crate) deadline: TokioInstant,
    pub(crate) responder: A2aResponder,
    /// The task this call opened, whose record exists from dispatch: an error reply takes it
    /// back. A follow-up opens none.
    pub(crate) opening: Option<Opening>,
    /// The mesh of the call, for the task that a timed-out opening answers with.
    pub(crate) mesh: MeshId,
    /// The follow-up this call sends into a task this node opened, if it is one.
    pub(crate) follow_up: Option<FollowUp>,
}

/// A follow-up in flight: its task, the `mesh:seq` it carries, and whether it approves.
pub(crate) struct FollowUp {
    pub(crate) task_id: TaskId,
    pub(crate) seq: u64,
    pub(crate) approves: bool,
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use habilis_network::ops::SendVerdict;
    use habilis_network::ops::blob::ContentId;
    use habilis_network::protocol::{
        AuthorKey, MeshId, Message, MessageBody, MessageKind, Nickname,
    };
    use tokio::sync::oneshot;

    use super::{A2aResponder, DeliveredLeg, rpc_result_from_body};
    use crate::a2a::seq_ledger::SeqLedger;
    use crate::a2a::task_phase::{TaskPhase, WorkWait};
    use crate::a2a::task_record::{TaskRecord, TaskRole};
    use crate::a2a::{TaskId, TaskState, node, tuning, wire};
    use crate::emission::{Output, OutputEvent};

    fn leg(body: &str) -> DeliveredLeg {
        leg_of("550e8400-e29b-41d4-a716-446655440000", body)
    }

    fn leg_of(task: &str, body: &str) -> DeliveredLeg {
        let echo = Message::new_frame(
            &MeshId::from("test"),
            &Nickname::from("alice"),
            MessageKind::App {
                tag: wire::app_tag("status"),
                to: None,
                corr: None,
            },
            MessageBody::from(body),
        );
        DeliveredLeg {
            echo: echo
                .sign(&habilis_network::protocol::Identity::generate())
                .authored(),
            task_id: TaskId::from(task),
        }
    }

    #[test]
    fn the_tap_holds_at_most_its_cap_of_events() {
        let mut io = super::SurfacedIo::new(Output::silent());
        for _ in 0..10 * tuning::SURFACED_TAP_CAP {
            io.output.peer_return(&Nickname::from("alice"), &bob_key());
        }

        let mut queued = 0;
        while io.surfaced_rx.try_recv().is_ok() {
            queued += 1;
        }

        assert_eq!(
            queued,
            tuning::SURFACED_TAP_CAP,
            "10 times the cap was offered before one drain: the channel must not grow past the cap"
        );
    }

    #[test]
    fn the_ring_gets_one_marker_that_counts_the_events_the_tap_dropped() {
        let mut app = super::A2aApp::new_with_io(super::SurfacedIo::new(Output::silent()));
        for _ in 0..10 * tuning::SURFACED_TAP_CAP {
            app.output.peer_return(&Nickname::from("alice"), &bob_key());
        }

        app.drain_surfaced_ring();
        let batch = app.surfaced.poll_since(None);

        let newest = batch.events.last().map(|item| &item.event);
        assert!(
            matches!(
                newest,
                Some(OutputEvent::EventsLost { lost }) if *lost == 9 * tuning::SURFACED_TAP_CAP as u64
            ),
            "the newest ring entry must say how many events the tap dropped, got {newest:?}"
        );
    }

    #[test]
    fn orphan_blobs_stop_at_the_cap_and_drop_the_oldest() {
        let mut app = super::A2aApp::new();
        for index in 0..10 * tuning::ORPHAN_BLOBS_CAP {
            app.orphan_blob(ContentId::new(&format!("group-{index}")));
        }

        let kept: Vec<&ContentId> = app.orphan_blobs.iter().collect();
        let newest = ContentId::new(&format!("group-{}", 10 * tuning::ORPHAN_BLOBS_CAP - 1));
        assert_eq!(
            kept.len(),
            tuning::ORPHAN_BLOBS_CAP,
            "10 times the cap was offered: the list must not grow past the cap"
        );
        assert_eq!(
            kept.last().copied(),
            Some(&newest),
            "the newest orphan is kept, the oldest are the ones dropped"
        );
        assert!(
            !kept.contains(&&ContentId::new("group-0")),
            "the oldest orphan must be gone, or the cap drops the new ones"
        );
    }

    /// A task is owed once, however many beats of the peer ask for its end.
    #[test]
    fn a_task_is_owed_its_end_once() {
        let mut app = super::A2aApp::new();
        let task_id = TaskId::random();
        for _ in 0..5 {
            app.owe_end(&task_id, &bob_key());
        }
        assert_eq!(app.take_owed_ends().len(), 1, "one beat or five, one end");
    }

    #[test]
    fn own_legs_stop_at_the_cap_and_the_rest_is_refused() {
        let mut app = super::A2aApp::new();
        let mut held = Vec::new();
        let mut refused = 0;
        for _ in 0..10 * tuning::OWN_LEGS_CAP {
            if app.admit_own_leg(0).is_err() {
                refused += 1;
                continue;
            }
            let (tx, rx) = oneshot::channel();
            held.push(tx);
            app.queue_own_leg(leg("status"), rx);
        }

        assert_eq!(
            app.own_legs_len(),
            tuning::OWN_LEGS_CAP,
            "10 times the cap was offered: the queue must not grow past the cap"
        );
        assert_eq!(
            refused,
            9 * tuning::OWN_LEGS_CAP,
            "a leg that finds the queue full must be refused, not queued"
        );
    }

    #[test]
    fn unsent_legs_stop_at_the_cap_and_the_rest_is_refused() {
        let mut app = super::A2aApp::new();
        let mut held = Vec::new();
        let mut refused = 0;
        for _ in 0..10 * tuning::UNSENT_LEGS_CAP {
            if app.admit_unsent_leg(0).is_err() {
                refused += 1;
                continue;
            }
            let (tx, sent) = oneshot::channel();
            held.push(tx);
            app.unsent_legs.push(super::UnsentLeg {
                frames: Vec::new(),
                cache: None,
                sent,
            });
        }

        assert_eq!(
            app.unsent_legs.len(),
            tuning::UNSENT_LEGS_CAP,
            "10 times the cap was offered: the list must not grow past the cap"
        );
        assert_eq!(
            refused,
            9 * tuning::UNSENT_LEGS_CAP,
            "a leg that finds the queue full must be refused, not queued"
        );
    }

    const MIB: usize = 1024 * 1024;

    #[test]
    fn own_legs_stop_at_the_byte_budget_and_the_rest_is_refused() {
        let budget = 16 * MIB;
        let mut app = super::A2aApp::new();
        let mut held = Vec::new();
        let mut refused = 0;
        for _ in 0..10 * budget / MIB {
            if app.admit_own_bytes_within(MIB, budget).is_err() {
                refused += 1;
                continue;
            }
            let (tx, rx) = oneshot::channel();
            held.push(tx);
            app.queue_own_leg(leg(&"x".repeat(MIB)), rx);
        }

        assert_eq!(
            app.own_legs_held_bytes(),
            budget,
            "10 times the budget was offered: the held bytes must not pass the budget"
        );
        assert_eq!(
            refused,
            9 * budget / MIB,
            "a leg that would pass the budget must be refused, not queued"
        );
    }

    #[test]
    fn one_own_leg_always_fits_even_past_the_budget() {
        let app = super::A2aApp::new();

        assert!(
            app.admit_own_bytes_within(2 * MIB, MIB).is_ok(),
            "the largest legal body must not be refused for its size when nothing waits"
        );
    }

    #[test]
    fn unsent_legs_stop_at_the_byte_budget_and_the_rest_is_refused() {
        let frame = Message::new_frame(
            &MeshId::from("test"),
            &Nickname::from("alice"),
            MessageKind::App {
                tag: wire::app_tag("status"),
                to: None,
                corr: None,
            },
            MessageBody::from("x"),
        )
        .sign(&habilis_network::protocol::Identity::generate());
        let size = frame.wire_len();
        let budget = 64 * size;
        let mut app = super::A2aApp::new();
        let mut held = Vec::new();
        let mut refused = 0;
        for _ in 0..10 * 64 {
            if app.admit_unsent_bytes_within(size, budget).is_err() {
                refused += 1;
                continue;
            }
            let (tx, sent) = oneshot::channel();
            held.push(tx);
            app.unsent_legs.push(super::UnsentLeg {
                frames: vec![frame.clone()],
                cache: None,
                sent,
            });
        }

        assert_eq!(
            app.unsent_legs_held_bytes(),
            budget,
            "10 times the budget was offered: the held bytes must not pass the budget"
        );
        assert_eq!(
            refused,
            9 * 64,
            "a leg that would pass the budget must be refused, not queued"
        );
    }

    fn bodies(legs: &[DeliveredLeg]) -> Vec<&str> {
        legs.iter().map(|leg| leg.echo.body.as_str()).collect()
    }

    /// Two legs go to one cold peer and share its dial, so the verdict of the second can come
    /// first. The record must still take the status before the artifact: the task ends in the
    /// state of the last leg.
    #[test]
    fn own_legs_enter_the_record_in_send_order_when_a_later_verdict_comes_first() {
        let mut app = super::A2aApp::new();
        let (status_tx, status_rx) = oneshot::channel();
        let (artifact_tx, artifact_rx) = oneshot::channel();
        app.queue_own_leg(leg("status"), status_rx);
        app.queue_own_leg(leg("artifact"), artifact_rx);

        artifact_tx
            .send(SendVerdict::Delivered)
            .expect("the queue holds the receiver");
        assert!(
            app.take_delivered_legs().is_empty(),
            "the artifact waits behind the status, whose send has no outcome"
        );

        status_tx
            .send(SendVerdict::Delivered)
            .expect("the queue holds the receiver");
        let taken = app.take_delivered_legs();
        assert_eq!(
            bodies(&taken),
            ["status", "artifact"],
            "both legs are taken in order"
        );
        assert!(app.take_delivered_legs().is_empty(), "a leg enters once");
    }

    /// The order that the record needs is the order of the legs of 1 task: a leg of another task
    /// touches another record, so a peer that does not answer holds back only its own tasks.
    #[test]
    fn a_leg_of_another_task_enters_the_record_while_a_dead_peer_task_has_no_verdict() {
        let mut app = super::A2aApp::new();
        let dead = "550e8400-e29b-41d4-a716-446655440000";
        let live = "6ba7b810-9dad-41d1-80b4-00c04fd430c8";
        let (_dead_tx, dead_rx) = oneshot::channel();
        let (live_tx, live_rx) = oneshot::channel();
        app.queue_own_leg(leg_of(dead, "to the dead peer"), dead_rx);
        app.queue_own_leg(leg_of(live, "to the live peer"), live_rx);

        live_tx
            .send(SendVerdict::Delivered)
            .expect("the queue holds the receiver");

        let taken = app.take_delivered_legs();
        assert_eq!(
            bodies(&taken),
            ["to the live peer"],
            "the leg of the live peer does not wait for the verdict of the dead one"
        );
    }

    /// The legs of different tasks that are ready in 1 drain enter the record in the order they were
    /// sent, whatever order the queues are walked in: the events that a reader sees are a function of
    /// what was sent. 16 tasks make a chance order agree 1 time in 16 factorial.
    #[test]
    fn the_ready_legs_of_many_tasks_come_back_in_send_order() {
        let mut app = super::A2aApp::new();
        let mut senders = Vec::new();
        for index in 0..16 {
            let task = format!("6ba7b810-9dad-41d1-80b4-00c04fd430{index:02x}");
            let (verdict_tx, verdict_rx) = oneshot::channel();
            app.queue_own_leg(leg_of(&task, &format!("leg {index:02}")), verdict_rx);
            senders.push(verdict_tx);
        }

        // The verdicts come in the opposite order of the sends.
        for verdict_tx in senders.into_iter().rev() {
            verdict_tx
                .send(SendVerdict::Delivered)
                .expect("the queue holds the receiver");
        }

        let taken = app.take_delivered_legs();
        let sent: Vec<String> = (0..16).map(|index| format!("leg {index:02}")).collect();
        let sent_bodies: Vec<&str> = sent.iter().map(String::as_str).collect();
        assert_eq!(
            bodies(&taken),
            sent_bodies,
            "1 drain gives the ready legs of all the tasks in the order they were sent"
        );
    }

    /// A leg that the dial did not send leaves no record, and does not hold back the next one.
    #[test]
    fn a_leg_that_was_not_delivered_leaves_no_record_and_does_not_block_the_next() {
        let mut app = super::A2aApp::new();
        let (status_tx, status_rx) = oneshot::channel();
        let (artifact_tx, artifact_rx) = oneshot::channel();
        app.queue_own_leg(leg("status"), status_rx);
        app.queue_own_leg(leg("artifact"), artifact_rx);

        status_tx
            .send(SendVerdict::NotDelivered("no dial".to_owned()))
            .expect("the queue holds the receiver");
        artifact_tx
            .send(SendVerdict::Delivered)
            .expect("the queue holds the receiver");
        let taken = app.take_delivered_legs();
        assert_eq!(
            bodies(&taken),
            ["artifact"],
            "only the artifact is taken after the cancel"
        );
    }

    /// A send whose task ended without an outcome is unconfirmed: a leg that is no end stays out of
    /// the record.
    #[test]
    fn a_leg_whose_send_task_was_dropped_is_not_delivered() {
        let mut app = super::A2aApp::new();
        let (status_tx, status_rx) = oneshot::channel::<SendVerdict>();
        app.queue_own_leg(leg("status"), status_rx);
        drop(status_tx);
        assert!(
            app.take_delivered_legs().is_empty(),
            "delivered legs are taken once"
        );
        assert!(app.own_legs.is_empty(), "the failed leg left the queue");
    }

    /// The localhost binding's `A2aResponder::Rpc` unwraps a peer's JSON-RPC
    /// response body into the `Result<Value, RpcError>` its HTTP handler
    /// returns: `result` → `Ok`, `error` → the peer's code/message, and a
    /// malformed/absent body → an internal error (never a panic).
    #[test]
    fn rpc_result_from_body_maps_result_error_and_garbage() {
        // A result comes back as Ok(the result value).
        let ok = rpc_result_from_body(r#"{"result":{"task":{"id":"t1"}}}"#)
            .expect("the body holds a result key and no error key, so the parse yields a value");
        assert_eq!(ok["task"]["id"], "t1", "an ok call returns the task id");

        // A JSON-RPC error carries the peer's code + message verbatim.
        let err = rpc_result_from_body(r#"{"error":{"code":-32602,"message":"unknown peer"}}"#)
            .expect_err("an error body is Err");
        assert_eq!(
            err.code, -32602,
            "an unknown peer is an invalid params error"
        );
        assert_eq!(
            err.message, "unknown peer",
            "the unknown peer error names the peer"
        );

        // Garbage is an internal error, not a panic.
        let garbage = rpc_result_from_body("not json").expect_err("garbage is Err");
        assert_eq!(
            garbage.code, -32603,
            "a garbage request is an internal error"
        );
    }

    /// The `Rpc` responder delivers a fulfilled peer response and a deadline
    /// timeout to the localhost HTTP handler's oneshot as `Result<Value,
    /// RpcError>`.
    #[test]
    fn rpc_responder_delivers_response_and_timeout() {
        // A fulfilled response resolves to the parsed result.
        let (ok_tx, ok_rx) = oneshot::channel();
        A2aResponder::Rpc(ok_tx).send_response(r#"{"result":{"task":{"id":"x"}}}"#);
        assert_eq!(
            ok_rx
                .blocking_recv()
                .expect("the sender replies before it is dropped")
                .expect("the test sends a fulfilled response")["task"]["id"],
            "x",
            "the call answers with the task id"
        );

        // A deadline timeout resolves to the standard -32000 error.
        let (timeout_tx, timeout_rx) = oneshot::channel();
        A2aResponder::Rpc(timeout_tx).send_timeout();
        assert_eq!(
            timeout_rx
                .blocking_recv()
                .expect("the sender replies before it is dropped")
                .expect_err("the test sends a timeout")
                .code,
            -32000,
            "the call is parked until the reply"
        );
    }

    /// A graceful `Left` resolves exactly the departed peer's parked calls —
    /// with a peer-left error, immediately — and leaves other peers' waiters
    /// parked for their own deadlines.
    #[test]
    fn peer_left_fails_only_that_peers_waiters() {
        let mut app = super::A2aApp::new();
        let far = tokio::time::Instant::now() + std::time::Duration::from_mins(5);
        let (bob_tx, bob_rx) = oneshot::channel();
        let (carol_tx, carol_rx) = oneshot::channel();
        app.a2a_waiters.push(super::A2aWaiter {
            corr: wire::corr_id("corr-bob"),
            peer_key: bob_key(),
            deadline: far,
            responder: A2aResponder::Typed(bob_tx),
            opening: None,
            mesh: MeshId::from("test"),
            follow_up: None,
        });
        app.a2a_waiters.push(super::A2aWaiter {
            corr: wire::corr_id("corr-carol"),
            peer_key: carol_key(),
            deadline: far,
            responder: A2aResponder::Typed(carol_tx),
            opening: None,
            mesh: MeshId::from("test"),
            follow_up: None,
        });

        app.fail_a2a_waiters_for_peer((&bob_key(), &Nickname::from("bob")));

        let bob_response = bob_rx.blocking_recv().expect("bob's call resolves now");
        assert_eq!(
            bob_response["error"]["code"], -32000,
            "bob receives the error code"
        );
        assert_eq!(
            bob_response["error"]["message"], "a2a peer 'bob' left the mesh",
            "the waiter is registered for the peer"
        );
        assert_eq!(app.a2a_waiters.len(), 1, "carol's waiter survives");
        assert_eq!(
            app.a2a_waiters[0].peer_key,
            carol_key(),
            "the waiter belongs to carol"
        );
        drop(app);
        assert!(
            carol_rx.blocking_recv().is_err(),
            "carol's waiter was never resolved, only dropped with the app"
        );
    }

    /// Two keys can use one nickname. When one of them leaves, only the calls sent to it fail.
    #[test]
    fn peer_left_fails_only_the_waiters_of_the_key_that_left() {
        let mut app = super::A2aApp::new();
        let far = tokio::time::Instant::now() + std::time::Duration::from_mins(5);
        let (left_tx, left_rx) = oneshot::channel();
        let (twin_tx, twin_rx) = oneshot::channel();
        for (name, key, tx) in [
            ("left", bob_key(), left_tx),
            ("twin", other_bob_key(), twin_tx),
        ] {
            app.a2a_waiters.push(super::A2aWaiter {
                corr: wire::corr_id(name),
                peer_key: key,
                deadline: far,
                responder: A2aResponder::Typed(tx),
                opening: None,
                mesh: MeshId::from("test"),
                follow_up: None,
            });
        }

        app.fail_a2a_waiters_for_peer((&bob_key(), &Nickname::from("bob")));

        assert!(
            left_rx.blocking_recv().is_ok(),
            "the call to the key that left resolves now"
        );
        assert_eq!(
            app.a2a_waiters.len(),
            1,
            "the call to the twin key survives"
        );
        assert_eq!(
            app.a2a_waiters[0].peer_key,
            other_bob_key(),
            "the survivor is the call to the twin key"
        );
        drop(app);
        assert!(
            twin_rx.blocking_recv().is_err(),
            "the twin call was never resolved, only dropped with the app"
        );
    }

    /// Two members can share a nickname; only the key that the call was sent to may answer it.
    #[test]
    fn a_reply_from_another_key_with_the_same_name_does_not_fulfill_the_waiter() {
        let mut app = super::A2aApp::new();
        let (tx, mut rx) = oneshot::channel();
        app.a2a_waiters.push(super::A2aWaiter {
            corr: wire::corr_id("corr-key"),
            peer_key: bob_key(),
            deadline: tokio::time::Instant::now() + std::time::Duration::from_mins(5),
            responder: A2aResponder::Typed(tx),
            opening: None,
            mesh: MeshId::from("test"),
            follow_up: None,
        });

        app.fulfill_a2a_waiter(&wire::corr_id("corr-key"), &other_bob_key(), "{}");

        assert!(
            rx.try_recv().is_err(),
            "a reply signed by another key that uses the name 'bob' must not resolve bob's call"
        );
        assert_eq!(app.a2a_waiters.len(), 1, "bob's call is still waiting");
    }

    fn carol_key() -> AuthorKey {
        AuthorKey::from([0xca; 32])
    }

    /// One of 64 keys, matching the 64 names of the filler peers: no key reaches its own quota.
    fn bob_key() -> AuthorKey {
        AuthorKey::from([0xb0; 32])
    }

    fn other_bob_key() -> AuthorKey {
        AuthorKey::from([0xb1; 32])
    }

    fn waiter(corr: &str) -> super::A2aWaiter {
        let (tx, _rx) = oneshot::channel();
        super::A2aWaiter {
            corr: wire::corr_id(corr),
            peer_key: bob_key(),
            deadline: tokio::time::Instant::now() + std::time::Duration::from_mins(5),
            responder: A2aResponder::Typed(tx),
            opening: None,
            mesh: MeshId::from("test"),
            follow_up: None,
        }
    }

    /// The record that an opening call to bob makes at dispatch.
    fn dispatch_opening(app: &mut super::A2aApp, corr: &str) -> TaskId {
        let task_id = TaskId::random();
        app.tasks.insert(
            task_id.clone(),
            TaskRecord::open(
                (bob_key(), Nickname::from("bob")),
                TaskRole::Initiator,
                TaskPhase::of_state(TaskState::Submitted),
                Instant::now(),
            ),
        );
        let mut parked = waiter(corr);
        parked.opening = Some(super::Opening {
            task_id: task_id.clone(),
            file: true,
            sender: (Nickname::from("alice"), bob_key()),
        });
        app.a2a_waiters.push(parked);
        task_id
    }

    fn task_reply(task_id: &TaskId, state: &str) -> String {
        task_reply_at(task_id, state, 100)
    }

    /// The reply of a worker that holds `task_id` in `state` after `seq` legs.
    fn task_reply_at(task_id: &TaskId, state: &str, seq: u64) -> String {
        serde_json::json!({
            "result": { "task": {
                "id": task_id,
                "status": { "state": state },
                "metadata": { "mesh:seq": seq },
            } }
        })
        .to_string()
    }

    fn fulfill(app: &mut super::A2aApp, corr: &str, key: &AuthorKey, body: &str) {
        app.fulfill_a2a_waiter(&wire::corr_id(corr), key, body);
    }

    /// The worker refused an approval it found no result in review for: the mark comes back off,
    /// so the end that follows wakes the agent and a second approval is refused here. A refused
    /// follow-up that was no approval leaves the record alone.
    #[test]
    fn a_refused_approval_takes_the_mark_back() {
        let refusal = r#"{"error":{"code":-32602,"message":"no result in review"}}"#;
        // (whether the call approves, the seq it carried, the phase after the refusal)
        for (approves, seq, after) in [
            (true, 3, TaskPhase::Working(WorkWait::Free)),
            (false, 3, TaskPhase::Approved),
            (true, 2, TaskPhase::Approved),
        ] {
            let mut app = super::A2aApp::new();
            let task_id = TaskId::random();
            let mut rec = TaskRecord::open(
                (bob_key(), Nickname::from("bob")),
                TaskRole::Initiator,
                TaskPhase::Approved,
                Instant::now(),
            );
            rec.seqs = SeqLedger::at((3, 0), 0);
            app.tasks.insert(task_id.clone(), rec);
            let mut parked = waiter("corr-approve");
            parked.follow_up = Some(super::FollowUp {
                task_id: task_id.clone(),
                seq,
                approves,
            });
            app.a2a_waiters.push(parked);
            fulfill(&mut app, "corr-approve", &bob_key(), refusal);
            assert_eq!(
                app.tasks[&task_id].phase, after,
                "only a refused approval that is this node's latest leg loses its mark ({approves}, seq {seq})"
            );
            assert_eq!(
                app.take_to_ask().is_empty(),
                after == TaskPhase::Approved,
                "the refusal says that the two sides disagree, and the worker's record settles it"
            );
        }
    }

    /// The worker refused the opening: the record the call made at dispatch goes, and its file
    /// goes to the next sweep.
    #[test]
    fn an_error_reply_takes_back_the_record_of_an_opening() {
        let mut app = super::A2aApp::new();
        let task_id = dispatch_opening(&mut app, "corr-refused");
        let refusal = serde_json::json!({ "error": { "code": -32004, "message": "full" } });

        fulfill(&mut app, "corr-refused", &bob_key(), &refusal.to_string());

        assert!(
            !app.tasks.contains_key(&task_id),
            "a task that the worker refused is not ours to keep"
        );
        assert_eq!(
            app.take_orphan_blobs(),
            vec![ContentId::new(task_id.as_str())],
            "the file of a refused opening goes to the next sweep"
        );
    }

    /// A refused opening that attached no file has no group to release.
    #[test]
    fn a_refused_opening_without_a_file_releases_no_group() {
        let mut app = super::A2aApp::new();
        let task_id = dispatch_opening(&mut app, "corr-plain");
        app.a2a_waiters[0].opening = Some(super::Opening {
            task_id,
            file: false,
            sender: (Nickname::from("alice"), bob_key()),
        });
        let refusal = serde_json::json!({ "error": { "code": -32004, "message": "full" } });

        fulfill(&mut app, "corr-plain", &bob_key(), &refusal.to_string());

        assert!(
            app.take_orphan_blobs().is_empty(),
            "no file went with the call, so no group waits for the sweep"
        );
    }

    /// A reply that does not name the task of the opening leaves nothing to follow: one that does
    /// not parse and one about another task take the record back.
    #[test]
    fn a_reply_that_does_not_name_the_task_takes_back_the_record_of_an_opening() {
        for body in [
            "not json".to_owned(),
            task_reply(&TaskId::random(), "TASK_STATE_SUBMITTED"),
        ] {
            let mut app = super::A2aApp::new();
            let task_id = dispatch_opening(&mut app, "corr-odd");

            fulfill(&mut app, "corr-odd", &bob_key(), &body);

            assert!(
                !app.tasks.contains_key(&task_id),
                "{body} leaves nothing that the caller can follow"
            );
        }
    }

    /// The snapshot that a `GetTask` returns moves a record whose legs were lost, and a lost
    /// question reaches the sender as a `task_gap` that carries the text of the question.
    #[test]
    fn a_snapshot_that_moves_the_task_into_a_question_raises_a_task_gap() {
        let mut app = super::A2aApp::new_with_io(super::SurfacedIo::new(Output::silent()));
        let task_id = dispatch_opening(&mut app, "corr-gap");
        let reply = serde_json::json!({
            "result": {
                "id": task_id,
                "status": { "state": "TASK_STATE_INPUT_REQUIRED" },
                "metadata": { "mesh:seq": 4, "mesh:status_text": "which port?" },
            }
        })
        .to_string();

        fulfill(&mut app, "corr-gap", &bob_key(), &reply);

        assert_eq!(
            app.tasks[&task_id].state(),
            TaskState::InputRequired,
            "the snapshot moved the record to where the worker is"
        );
        app.drain_surfaced_ring();
        let gaps: Vec<Option<String>> = app
            .surfaced
            .poll_since(None)
            .events
            .iter()
            .filter_map(|item| match &item.event {
                OutputEvent::TaskGap { notice } => Some(notice.text.clone()),
                OutputEvent::NicknameHeld { .. }
                | OutputEvent::Ready { .. }
                | OutputEvent::Message { .. }
                | OutputEvent::Presence { .. }
                | OutputEvent::PeerTimeout { .. }
                | OutputEvent::PeerReturn { .. }
                | OutputEvent::Info { .. }
                | OutputEvent::EventsLost { .. }
                | OutputEvent::BroadcastDropped { .. }
                | OutputEvent::BroadcastNotReached { .. }
                | OutputEvent::Error { .. }
                | OutputEvent::PingReport { .. }
                | OutputEvent::Task { .. }
                | OutputEvent::TaskMessage { .. }
                | OutputEvent::TaskTimeout { .. }
                | OutputEvent::TaskOverdue { .. }
                | OutputEvent::CheckinDue { .. }
                | OutputEvent::Receipt { .. }
                | OutputEvent::StateChanged { .. } => None,
            })
            .collect();
        assert_eq!(
            gaps,
            vec![Some("which port?".to_owned())],
            "the sender is told once, with the question"
        );
    }

    /// The answer to an approval can overtake the end leg. It ends the row with one quiet notice,
    /// and a second answer that shows the same end (a repair of the same seq) adds nothing.
    #[test]
    fn an_approved_answer_that_overtakes_the_end_raises_one_quiet_notice() {
        let mut app = super::A2aApp::new_with_io(super::SurfacedIo::new(Output::silent()));
        let task_id = dispatch_opening(&mut app, "corr-approve");
        if let Some(rec) = app.tasks.get_mut(&task_id) {
            rec.phase = TaskPhase::Approved;
        }
        let reply = task_reply_at(&task_id, "TASK_STATE_COMPLETED", 7);
        fulfill(&mut app, "corr-approve", &bob_key(), &reply);
        app.a2a_waiters.push(waiter("corr-repair"));
        fulfill(&mut app, "corr-repair", &bob_key(), &reply);

        assert_eq!(
            app.tasks[&task_id].state(),
            TaskState::Completed,
            "the answer closed the record"
        );
        app.drain_surfaced_ring();
        let notices: Vec<(TaskState, bool, bool)> = app
            .surfaced
            .poll_since(None)
            .events
            .iter()
            .filter_map(|item| match &item.event {
                OutputEvent::TaskGap { notice } => {
                    Some((notice.state, notice.approved, node::wakes(&item.event)))
                }
                OutputEvent::NicknameHeld { .. }
                | OutputEvent::Ready { .. }
                | OutputEvent::Message { .. }
                | OutputEvent::Presence { .. }
                | OutputEvent::PeerTimeout { .. }
                | OutputEvent::PeerReturn { .. }
                | OutputEvent::Info { .. }
                | OutputEvent::EventsLost { .. }
                | OutputEvent::BroadcastDropped { .. }
                | OutputEvent::BroadcastNotReached { .. }
                | OutputEvent::Error { .. }
                | OutputEvent::PingReport { .. }
                | OutputEvent::Task { .. }
                | OutputEvent::TaskMessage { .. }
                | OutputEvent::TaskTimeout { .. }
                | OutputEvent::TaskOverdue { .. }
                | OutputEvent::CheckinDue { .. }
                | OutputEvent::Receipt { .. }
                | OutputEvent::StateChanged { .. } => None,
            })
            .collect();
        assert_eq!(
            notices,
            vec![(TaskState::Completed, true, false)],
            "one notice ends the row, and it wakes no one"
        );
    }

    /// A worker that accepts the opening keeps the record, whatever state it reports.
    #[test]
    fn a_task_reply_keeps_the_record_of_an_opening() {
        let mut app = super::A2aApp::new();
        let task_id = dispatch_opening(&mut app, "corr-ok");

        fulfill(
            &mut app,
            "corr-ok",
            &bob_key(),
            &task_reply(&task_id, "TASK_STATE_SUBMITTED"),
        );

        assert_eq!(
            app.tasks[&task_id].state(),
            TaskState::Submitted,
            "the record stays as the reply says"
        );
        assert!(app.take_orphan_blobs().is_empty(), "no group is released");
    }

    /// A call that timed out keeps its record: the worker may hold the task, and nothing cancels
    /// it before the sweep does.
    #[test]
    fn a_timed_out_opening_keeps_its_record_and_asks_for_no_cancel() {
        let mut app = super::A2aApp::new();
        let task_id = dispatch_opening(&mut app, "corr-slow");

        app.expire_a2a_waiters(tokio::time::Instant::now() + std::time::Duration::from_hours(1));

        assert!(
            app.tasks.contains_key(&task_id),
            "the record of a timed-out opening stays"
        );
        assert!(
            app.take_owed_ends().is_empty(),
            "no cancel is owed for a task that the worker may be running"
        );
        assert!(
            app.take_orphan_blobs().is_empty(),
            "the file stays with the task"
        );
        assert!(
            !app.has_a2a_waiter(&wire::corr_id("corr-slow"), &bob_key()),
            "the call is over: nothing awaits its reply"
        );
    }

    /// A call that opened a task gets the task back when its reply is late: the record exists
    /// from dispatch and the worker may hold the task, so the caller can follow it.
    #[test]
    fn a_timed_out_opening_answers_with_its_unconfirmed_task() {
        let mut app = super::A2aApp::new();
        let task_id = dispatch_opening(&mut app, "corr-slow");
        let (tx, mut rx) = oneshot::channel();
        app.a2a_waiters[0].responder = A2aResponder::Typed(tx);

        app.expire_a2a_waiters(tokio::time::Instant::now() + std::time::Duration::from_hours(1));

        let reply = rx.try_recv().expect("an expired call is answered at once");
        let task = &reply["result"]["task"];
        assert_eq!(
            task["id"],
            task_id.as_str(),
            "the reply names the task of the call"
        );
        assert_eq!(
            task["status"]["state"], "TASK_STATE_SUBMITTED",
            "nothing says that the worker accepted it"
        );
        assert_eq!(
            task["metadata"]["mesh:unconfirmed"], true,
            "the reply says that the worker has not confirmed the task"
        );
        assert!(
            reply["error"].is_null(),
            "the caller reads a task, not a failure"
        );
    }

    /// A call that opened no task has nothing to hand back: it times out as an error.
    #[test]
    fn a_timed_out_call_that_opened_no_task_answers_with_the_timeout_error() {
        let mut app = super::A2aApp::new();
        let (tx, mut rx) = oneshot::channel();
        let mut parked = waiter("corr-follow-up");
        parked.responder = A2aResponder::Typed(tx);
        app.a2a_waiters.push(parked);

        app.expire_a2a_waiters(tokio::time::Instant::now() + std::time::Duration::from_hours(1));

        let reply = rx.try_recv().expect("an expired call is answered at once");
        assert!(
            reply["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("timed out")),
            "a follow-up that gets no reply is a timeout, got {reply}"
        );
    }

    /// An opening whose record the sweep already took has no task to hand back.
    #[test]
    fn a_timed_out_opening_without_its_record_answers_with_the_timeout_error() {
        let mut app = super::A2aApp::new();
        let task_id = dispatch_opening(&mut app, "corr-gone");
        let (tx, mut rx) = oneshot::channel();
        app.a2a_waiters[0].responder = A2aResponder::Typed(tx);
        app.tasks.remove(&task_id);

        app.expire_a2a_waiters(tokio::time::Instant::now() + std::time::Duration::from_hours(1));

        let reply = rx.try_recv().expect("an expired call is answered at once");
        assert!(
            reply["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("timed out")),
            "a task that is gone cannot be handed back, got {reply}"
        );
    }

    /// A reply that comes after the deadline finds no waiter, so it moves nothing.
    #[test]
    fn a_reply_after_the_deadline_moves_nothing() {
        let mut app = super::A2aApp::new();
        let task_id = dispatch_opening(&mut app, "corr-late");
        app.expire_a2a_waiters(tokio::time::Instant::now() + std::time::Duration::from_hours(1));

        fulfill(
            &mut app,
            "corr-late",
            &bob_key(),
            &task_reply(&task_id, "TASK_STATE_COMPLETED"),
        );

        assert_eq!(
            app.tasks[&task_id].state(),
            TaskState::Submitted,
            "only a reply to a parked call is reconciled"
        );
    }

    /// Only dispatch opens a record on this side: a reply that names a task we hold none of, such
    /// as the `GetTask` of a task that was reaped, creates none.
    #[test]
    fn a_reply_for_a_task_we_hold_no_record_of_creates_none() {
        let mut app = super::A2aApp::new();
        app.a2a_waiters.push(waiter("corr-get"));
        let task_id = TaskId::random();

        fulfill(
            &mut app,
            "corr-get",
            &bob_key(),
            &task_reply(&task_id, "TASK_STATE_WORKING"),
        );

        assert!(app.tasks.is_empty(), "a reply never opens a record");
    }

    /// A terminal reply from the worker repairs a terminal frame that we missed, and the same
    /// reply from another peer, which we also called, does not.
    #[test]
    fn a_terminal_reply_closes_the_record_only_from_its_worker() {
        let mut app = super::A2aApp::new();
        let task_id = dispatch_opening(&mut app, "corr-open");
        fulfill(
            &mut app,
            "corr-open",
            &bob_key(),
            &task_reply_at(&task_id, "TASK_STATE_WORKING", 50),
        );
        let mut to_carol = waiter("corr-carol");
        to_carol.peer_key = carol_key();
        app.a2a_waiters.push(to_carol);
        let done = task_reply(&task_id, "TASK_STATE_COMPLETED");

        fulfill(&mut app, "corr-carol", &carol_key(), &done);
        assert_eq!(
            app.tasks[&task_id].state(),
            TaskState::Working,
            "carol holds no say over the task of bob"
        );

        app.a2a_waiters.push(waiter("corr-bob"));
        fulfill(&mut app, "corr-bob", &bob_key(), &done);
        assert_eq!(
            app.tasks[&task_id].state(),
            TaskState::Completed,
            "the worker's terminal state is final truth"
        );
    }

    /// The check-in clock moves when a follow-up is sent, never when a reply is reconciled: a
    /// peer that wraps a `GetTask` reply as a `SendMessage` result must not hold off the alarm.
    #[test]
    fn no_reply_restarts_the_check_in_clock() {
        let mut app = super::A2aApp::new();
        let task_id = dispatch_opening(&mut app, "corr-open");
        let long_ago = Instant::now()
            .checked_sub(std::time::Duration::from_secs(600))
            .expect("the test instant is far from the clock origin");
        app.tasks
            .get_mut(&task_id)
            .expect("dispatch opened the record that this test sets back")
            .last_skill_activity = long_ago;

        fulfill(
            &mut app,
            "corr-open",
            &bob_key(),
            &task_reply(&task_id, "TASK_STATE_WORKING"),
        );

        assert_eq!(
            app.tasks[&task_id].last_skill_activity, long_ago,
            "a reply leaves the clock where it was"
        );
    }

    /// A worker that left cannot answer: the opening that waits on it is refused, and its record
    /// goes with it, before the tasks of the peer are ended. The caller never got that task id, so
    /// no `task_timeout` may name it.
    #[test]
    fn a_peer_that_left_takes_the_record_of_its_opening_without_a_task_timeout() {
        let mut app = super::A2aApp::new_with_io(super::SurfacedIo::new(Output::silent()));
        let task_id = dispatch_opening(&mut app, "corr-left");
        app.tasks.insert(
            TaskId::random(),
            TaskRecord::open(
                (bob_key(), Nickname::from("bob")),
                TaskRole::Initiator,
                TaskPhase::of_state(TaskState::Working),
                Instant::now(),
            ),
        );

        app.peer_left((&bob_key(), &Nickname::from("bob")));

        assert!(
            !app.tasks.contains_key(&task_id),
            "the caller was told that the peer left, so no task of it remains"
        );
        app.drain_surfaced_ring();
        let timeouts = app
            .surfaced
            .poll_since(None)
            .events
            .iter()
            .filter(|item| matches!(item.event, OutputEvent::TaskTimeout { .. }))
            .count();
        assert_eq!(
            timeouts, 1,
            "the task that the caller knew is timed out for the peer that left, and the opening is not"
        );
        let surfaced = app.surfaced.poll_since(None);
        let withdrawn = surfaced
            .events
            .iter()
            .filter(|item| {
                matches!(
                    &item.event,
                    OutputEvent::TaskMessage {
                        is_self: true,
                        state: Some(TaskState::Canceled),
                        task_id: id,
                        ..
                    } if *id == task_id.as_str()
                )
            })
            .count();
        assert_eq!(
            withdrawn, 1,
            "the own event of the opening ends, so the sender's task list drops its row"
        );
    }
}

#[cfg(test)]
mod approval_in_call_tests {
    use std::time::{Duration, Instant};

    use habilis_network::protocol::{
        AppFrameParams, Identity, MeshId, Message, MessageBody, Nickname,
    };
    use tokio::sync::oneshot;

    use super::{A2aApp, A2aResponder, A2aWaiter, FollowUp};
    use crate::a2a::task_phase::{TaskPhase, WorkWait};
    use crate::a2a::task_record::{self, TaskRecord, TaskRole};
    use crate::a2a::{TaskId, TaskState, status_update_params, wire};

    const TIMEOUT: Duration = Duration::from_secs(120);

    /// An initiator that approved the result of `worker`, with the approval call parked.
    fn approved(deadline: tokio::time::Instant) -> (A2aApp, TaskId, Identity) {
        let worker = Identity::generate();
        let task_id = TaskId::random();
        let mut app = A2aApp::new();
        let record = TaskRecord::open(
            (worker.author_key(), Nickname::from("worker-bot")),
            TaskRole::Initiator,
            TaskPhase::InReview,
            Instant::now(),
        );
        app.tasks.insert(task_id.clone(), record);
        task_record::note_follow_up_sent(
            &mut app.tasks,
            &task_id,
            &worker.author_key(),
            (1, Instant::now()),
        );
        task_record::note_approval_sent(&mut app.tasks, &task_id);
        let (responder, _) = oneshot::channel();
        app.a2a_waiters.push(A2aWaiter {
            corr: wire::corr_id("approval"),
            peer_key: worker.author_key(),
            deadline,
            responder: A2aResponder::Typed(responder),
            opening: None,
            mesh: MeshId::from("test"),
            follow_up: Some(FollowUp {
                task_id: task_id.clone(),
                seq: 1,
                approves: true,
            }),
        });
        (app, task_id, worker)
    }

    fn far() -> tokio::time::Instant {
        tokio::time::Instant::now() + Duration::from_hours(1)
    }

    /// The sweep of a tick at a time when the peer was silent for too long.
    fn sweep(app: &mut A2aApp) -> usize {
        let (expired, _) = task_record::sweep_tasks(app, Instant::now() + TIMEOUT * 2, TIMEOUT);
        expired.len()
    }

    fn leave(app: &mut A2aApp, worker: &Identity) {
        app.peer_left((&worker.author_key(), &Nickname::from("worker-bot")));
    }

    fn receive(app: &mut A2aApp, worker: &Identity, task_id: &TaskId, state: TaskState) {
        let mesh = MeshId::from("test");
        let params = status_update_params::StatusUpdateParams::new(task_id, state)
            .with_metadata(serde_json::json!({ "mesh:seq": 9 }));
        let payload = status_update_params::status_update(&mesh, params);
        let body = serde_json::to_string(&payload).expect("a test value is valid");
        let frame = Message::new_app(
            &mesh,
            &Nickname::from("worker-bot"),
            AppFrameParams::new(
                wire::app_tag(wire::STATUS),
                Some(Identity::generate().author_key()),
                None,
                MessageBody::try_new(&body).expect("a test value is valid"),
            ),
        )
        .sign(worker)
        .authored();
        task_record::ingest(
            &mut app.tasks,
            task_record::IngestLegParams {
                frame: &frame,
                task_id,
                mine: false,
                now: Instant::now(),
            },
        );
    }

    #[test]
    fn the_sweep_waits_for_the_answer_of_the_approval() {
        let (mut app, task_id, _) = approved(far());

        assert_eq!(sweep(&mut app), 0, "the answer can still come");
        assert_eq!(
            app.tasks[&task_id].phase,
            TaskPhase::Approved,
            "the answer ends it"
        );
    }

    #[test]
    fn a_follow_up_that_approves_nothing_holds_nothing() {
        let (mut app, _, _) = approved(far());
        app.a2a_waiters[0]
            .follow_up
            .iter_mut()
            .for_each(|sent| sent.approves = false);

        assert_eq!(
            sweep(&mut app),
            1,
            "only an approval ends without the worker's agent"
        );
    }

    #[test]
    fn an_approval_call_of_an_earlier_message_holds_nothing() {
        let (mut app, _, _) = approved(far());
        app.a2a_waiters[0]
            .follow_up
            .iter_mut()
            .for_each(|sent| sent.seq = 0);

        assert_eq!(sweep(&mut app), 1, "its answer settles nothing any more");
    }

    #[test]
    fn an_approval_that_was_taken_back_holds_nothing() {
        let (mut app, task_id, _) = approved(far());
        task_record::take_back_approval(&mut app.tasks, &task_id);

        assert_eq!(
            sweep(&mut app),
            1,
            "the task waits on a silent worker again"
        );
    }

    #[test]
    fn an_approval_with_no_answer_says_to_send_it_again() {
        let note = "; the approval is not confirmed, the task stays approved, send the approval again if no end comes";
        for left in [true, false] {
            let now = tokio::time::Instant::now();
            let (mut app, _, worker) = approved(now);
            let (responder, mut answer) = oneshot::channel();
            app.a2a_waiters[0].responder = A2aResponder::Typed(responder);

            if left {
                leave(&mut app, &worker);
            } else {
                app.expire_a2a_waiters(now + Duration::from_secs(1));
            }

            let answer = answer.try_recv().expect("the call is over");
            let start = if left {
                "a2a peer 'worker-bot' left the mesh"
            } else {
                "a2a request timed out (peer unreachable or slow)"
            };
            assert_eq!(
                answer["error"]["message"],
                format!("{start}{note}"),
                "clients read the start, the agent reads what to do"
            );
        }
    }

    #[test]
    fn a_passed_deadline_lets_the_sweep_cancel_once() {
        let now = tokio::time::Instant::now();
        let (mut app, _, _) = approved(now);

        app.expire_a2a_waiters(now + Duration::from_secs(1));

        assert_eq!(
            (sweep(&mut app), sweep(&mut app)),
            (1, 0),
            "the rule holds no task for ever"
        );
    }

    #[test]
    fn the_word_of_the_worker_behind_a_left_still_ends_an_approved_task() {
        for state in [TaskState::Completed, TaskState::Failed] {
            let (mut app, task_id, worker) = approved(far());

            leave(&mut app, &worker);
            assert_eq!(
                app.tasks[&task_id].phase,
                TaskPhase::Approved,
                "the end can still come"
            );
            receive(&mut app, &worker, &task_id, state);

            assert_eq!(
                app.tasks[&task_id].state(),
                state,
                "a Left says nothing about the result"
            );
        }
    }

    #[test]
    fn silence_after_a_left_cancels_an_approved_task() {
        let (mut app, _, worker) = approved(far());

        leave(&mut app, &worker);

        assert_eq!(sweep(&mut app), 1, "no call is parked any more");
    }

    #[test]
    fn the_answer_of_the_approval_ends_the_task_or_takes_the_approval_back() {
        let completed = |task_id: &TaskId| {
            serde_json::json!({ "result": { "task": {
                "id": task_id,
                "contextId": "test",
                "status": { "state": "TASK_STATE_COMPLETED" },
                "metadata": { "mesh:seq": 9 },
            }}})
            .to_string()
        };
        let refused = r#"{"error":{"code":-32602,"message":"refused"}}"#;
        for (refuses, phase) in [(false, TaskState::Completed), (true, TaskState::Working)] {
            let (mut app, task_id, worker) = approved(far());
            let body = if refuses {
                refused.to_owned()
            } else {
                completed(&task_id)
            };

            app.fulfill_a2a_waiter(&wire::corr_id("approval"), &worker.author_key(), &body);

            assert_eq!(app.tasks[&task_id].state(), phase, "refused: {refuses}");
            assert_eq!(
                app.tasks[&task_id].phase == TaskPhase::Working(WorkWait::Free),
                refuses,
                "a worker that refused works on, one that completed is done"
            );
        }
    }
}

#[cfg(test)]
mod properties {
    use habilis_network_property::Property;

    use crate::a2a::TaskId;
    use crate::a2a::extensions::{META_PROGRESS, META_STATUS_TEXT};
    use crate::a2a::tuning::TASK_STATUS_TEXT_MAX_CHARS;
    use crate::property_input;

    #[test]
    fn prop_a_reply_of_a_peer_gives_a_bounded_task_and_no_panic() {
        let (mut kept_texts, mut cut_texts) = (0_u32, 0_u32);
        Property::new(8192).check(|input| {
            let states = ["TASK_STATE_WORKING", "TASK_STATE_COMPLETED", "working", ""];
            let drawn = habilis_network_property::unicode_text(input, 0..=64)?;
            // Half of the notes pass the cap: a draw of the length alone does it too seldom.
            let note = if input.arbitrary()? {
                // The margin is wide: the cap removes the control characters before it counts.
                let over = input.int_in_range(
                    3 * TASK_STATUS_TEXT_MAX_CHARS / 2..=2 * TASK_STATUS_TEXT_MAX_CHARS,
                )?;
                drawn.chars().cycle().take(over).collect()
            } else {
                drawn
            };
            let task = serde_json::json!({
                "id": TaskId::from("550e8400-e29b-41d4-a716-446655440000").as_str(),
                "status": {"state": input.choose(&states)?},
                "metadata": {
                    META_STATUS_TEXT: note,
                    META_PROGRESS: input.arbitrary::<u16>()?,
                },
            });
            let reply = if input.arbitrary()? {
                serde_json::json!({"result": {"task": task}})
            } else {
                serde_json::json!({"result": task, "error": {"code": input.arbitrary::<i64>()?}})
            };
            let sent = reply.to_string();
            let body = if input.arbitrary()? {
                sent
            } else {
                property_input::near(input, &sent)?
            };

            let text = super::returned_task(&body).and_then(|returned| returned.snapshot.text);
            if let Some(text) = text {
                kept_texts += 1;
                cut_texts += u32::from(text.truncated);
                let kept = text.text.chars().count();
                assert!(kept <= TASK_STATUS_TEXT_MAX_CHARS, "{kept} characters kept");
            }
            let _ = super::rpc_result_from_body(&body);
            Ok(())
        });

        let floor = property_input::REACH_FLOOR;
        assert!(
            kept_texts >= floor,
            "too few replies with a text: {kept_texts}"
        );
        assert!(
            cut_texts >= floor,
            "too few notes above the cap: {cut_texts}"
        );
    }
}
