//! The daemon-side **task** state machine + its two timers, over the A2A
//! lifecycle.
//!
//! A task is a directed, multi-leg conversation whose wire form is pure A2A:
//! a `message/send` with `mesh:seq` 1 opens it — the initiator mints the id and
//! the worker returns the `Task` — then `TaskStatusUpdate`s and mid-task `message/send`s
//! advance it, a `TaskArtifactUpdate` returns the result, and the **worker's**
//! `completed` status closes it (after the initiator's approval message). The
//! daemon owns only the *coarse* lifecycle — state advance, the per-task idle
//! debounce, and the per-task keepalive — while the agent owns the
//! *content*.
//!
//! The machine is **distributed** with no consensus: each party derives
//! state from the legs it has seen, so the rules are deliberately
//! conservative — **monotonic** advance (a leg that would move backward is
//! ignored), **idempotent** (a duplicate leg is a no-op), and a terminal
//! record is frozen. Local triggers (the timeout) *broadcast* a terminal
//! `canceled` status so the other side converges.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};

use habilis_network::embed::{EventLoopState, HandlerCtx};
use habilis_network::ops::Delivered;
use habilis_network::ops::blob::ContentId;
use habilis_network::protocol::messages::Authored;
use habilis_network::protocol::{AuthorKey, Message, MessageKind, Nickname, UnixSecs};

use super::extensions::{META_PREV_RESULT, META_SEQ};
use super::seq_ledger::{SeqLedger, SeqVerdict};
use super::status_update_params::{BeatExtras, Progress};
use super::{META_REASON, TaskId, TaskState, Waiting, status_update_params, wire};
use crate::a2a::a2a_app::A2aApp;
use crate::a2a::approval_verdict::ApprovedResult;
use crate::a2a::result_chain::{ResultChain, ResultGap};
use crate::a2a::task_phase::{PhaseLeg, TaskEnd, TaskPhase};
use crate::a2a::tuning::{
    task_checkin_secs, task_keepalive_secs, task_skill_silence_max_secs, task_timeout_secs,
};
#[cfg(test)]
use crate::a2a::two_members;
use crate::a2a::{app_clock, broadcast_params, tuning};
use crate::emission;
use crate::output_event::{CheckinNotice, GapNotice, LegNews, OverdueNotice};

/// My part in a task: did I open it (client side), or receive the offer
/// (the worker — the task's A2A server)?
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum TaskRole {
    Initiator,
    Receiver,
}

impl TaskRole {
    fn opposite(self) -> Self {
        match self {
            TaskRole::Initiator => TaskRole::Receiver,
            TaskRole::Receiver => TaskRole::Initiator,
        }
    }
}

/// Where a task stands on the worker's result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Review {
    /// No result waits: the task is at work, or parked on a question.
    Clear,
    /// A result arrived and waits on the initiator's review.
    Awaiting,
    /// The initiator approved the result, so the worker's daemon completes the task: the end that
    /// follows is the one this node asked for. Only the initiator holds it. The answer to the
    /// approving call already shows the end on our builds, and this keeps that answer from reading
    /// as a lost end; it also keeps quiet the `completed` leg that overtakes the answer or comes
    /// without one, and the end of a worker on another build that completes by hand.
    Approved,
}

/// One in-flight task this node is a party to.
#[derive(Debug)]
pub(crate) struct TaskRecord {
    /// The other party's key. It is the identity: a nickname is a label that two live keys can
    /// share, so a leg is judged by its key.
    pub peer_key: AuthorKey,
    /// The other party's name when the record opened, to show.
    pub peer: Nickname,
    pub role: TaskRole,
    /// Where the task stands, as the legs seen so far moved it through
    /// [`TaskPhase::after`]. An ended phase freezes the record.
    pub phase: TaskPhase,
    /// When the record opened: the order in which the timers visit the tasks.
    pub opened: Instant,
    /// Local-clock instant of the last leg (inbound or our own, **including**
    /// the daemon's own keepalive) — the terminal GC reads this, never the wire
    /// `ts` (which can skew).
    pub last_activity: Instant,
    /// Local-clock instant of our own last leg or beat. The keepalive cadence
    /// reads this: on `last_activity` the peer's beats kept ours quiet.
    pub last_sent: Instant,
    /// Local-clock instant of the last leg or beat **from the counterparty**.
    /// The idle sweep reads this, not `last_activity`: both sides beat, so on
    /// the shared clock our own beats would keep a task alive after the peer
    /// daemon died.
    pub last_peer_activity: Instant,
    /// When the worker's agent last sent a leg that is news, not a beat: the leg that arrived on
    /// the sender's record, the own leg on the worker's. Unlike `last_skill_activity`, the
    /// sender's follow-ups leave it alone, so the worker's beat and the sender's alarm state how
    /// long the worker has really been silent after a nudge restarted the alarm clock.
    pub last_worker_leg: Instant,
    /// The check-in clock: the local-clock instant of the last leg an agent sent, on either side.
    /// Beats never touch it, and neither does a `GetTask` snapshot, so it measures how long both
    /// agents have left the task alone. It times the reminder and the alarm, and a forgotten task
    /// stops being beaten.
    pub last_skill_activity: Instant,
    /// The wall clock of `last_skill_activity`, for the task list file. An `Instant` stops while
    /// the machine sleeps and the wall clock does not, so a time derived from one fixed pairing
    /// of the two drifts back by every sleep.
    pub last_skill_unix: UnixSecs,
    /// The progress of the last check-in the record took in. The quarter wake compares against
    /// it, so a beat never moves it.
    pub last_progress: Option<Progress>,
    /// The progress to show and to replay on a beat. A check-in sets it, and a beat of the
    /// worker repairs it on the sender's record, where a lost check-in would leave it behind.
    pub shown_progress: Option<Progress>,
    /// The seq of the observation that set `shown_progress`, a check-in or a beat. A later
    /// observation takes it over only with a higher seq, so a beat that a relay delivers late
    /// cannot show an older progress.
    pub shown_seq: u64,
    /// What the worker said last, capped: the text of a check-in or a question, and on an ended
    /// task the text of the end. An end with no text leaves none, so that an older check-in does
    /// not read as its reason.
    pub status_text: Option<String>,
    /// Whether the cap cut `status_text`.
    pub status_truncated: bool,
    /// The initiator's one-line name for the task, as the brief carried it.
    pub label: Option<String>,
    /// The brief or follow-up the worker has not answered yet, so a reminder can repeat it.
    /// Cleared by any leg the worker sends.
    pub unanswered: Option<Unanswered>,
    /// When this node last raised a reminder (worker) or an alarm (sender), so
    /// one task raises one per interval. Any check-in activity clears it.
    pub last_notice: Option<Instant>,
    /// How many alarms this sender raised since the worker's agent last sent a leg. Unlike
    /// `last_notice`, the sender's own follow-ups leave it alone, so the nudges they answer stay
    /// counted. Bounded: one saturating `u32` per record.
    pub overdue_alarms: u32,
    /// The last beat of the worker, for the alarm line.
    pub peer_beat: Option<PeerBeat>,
    /// The `mesh:seq` counters of the task, for the legs of both parties.
    pub seqs: SeqLedger,
    /// When this node asked the worker about a leg that a beat showed and that never arrived.
    /// One ask is in flight per task: the reply clears it, and one whose reply never came
    /// (refused, timed out, or lost) lapses after one call timeout, so a later beat asks again.
    pub asked_at: Option<Instant>,
}

/// What the worker's last beat said about its agent, and when it arrived.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PeerBeat {
    pub checkin_age_secs: Option<u64>,
    pub at: Instant,
    /// The wire second the beat was sent, so a beat that a relay delivers late cannot replace a
    /// newer one and shrink the stated age.
    pub sent_at: UnixSecs,
}

impl TaskRecord {
    /// A record of a task that has just begun, in `phase`, with every clock at `now`.
    pub(crate) fn open(
        (peer_key, peer): (AuthorKey, Nickname),
        role: TaskRole,
        phase: TaskPhase,
        now: Instant,
    ) -> Self {
        Self {
            peer_key,
            peer,
            role,
            phase,
            opened: now,
            last_activity: now,
            last_sent: now,
            last_peer_activity: now,
            last_worker_leg: now,
            last_skill_activity: now,
            last_skill_unix: UnixSecs::now(),
            last_progress: None,
            shown_progress: None,
            shown_seq: 0,
            status_text: None,
            status_truncated: false,
            label: None,
            unanswered: None,
            last_notice: None,
            overdue_alarms: 0,
            peer_beat: None,
            seqs: SeqLedger::default(),
            asked_at: None,
        }
    }

    /// End the task as `end`. Stamping `last_activity` starts the freeze window the GC waits
    /// for, so a late leg is still recognized as a duplicate and not as an unknown task.
    pub(crate) fn close(&mut self, end: TaskEnd, now: Instant) {
        self.phase = self.phase.end(end);
        self.last_activity = now;
        self.set_status_text(None);
    }

    fn set_status_text(&mut self, capped: Option<&status_update_params::CappedText>) {
        self.status_text = capped.map(|capped| capped.text.clone());
        self.status_truncated = capped.is_some_and(|capped| capped.truncated);
    }

    /// The text of the end that this node sends again. The wire has no field for a cut text, so
    /// the text itself says it.
    fn end_note(&self) -> Option<String> {
        let text = self.status_text.as_ref()?;
        Some(if self.status_truncated {
            format!("{text}\n[the rest of this text was cut]")
        } else {
            text.clone()
        })
    }

    /// Whether the content of the result `seq` of the worker is not here. Only the initiator gets
    /// results.
    fn misses_result(&self, seq: Option<u64>) -> bool {
        self.role == TaskRole::Initiator && self.seqs.misses_result(seq)
    }

    /// Whether a beat that states `beat_seq` left after a result that shows a lost one, which the
    /// agent does not know of. The wait for the beat gives a slow result time to arrive.
    fn misses_untold_result(&self, beat_seq: Option<u64>) -> bool {
        let results = self.seqs.results();
        let left_after = beat_seq.is_some_and(|seq| seq >= results.newest());
        !self.phase.is_ended() && left_after && results.untold_gap().is_some()
    }

    /// Whether the agent still wants a result of the task that is over: the worker ended its own task,
    /// so the content is the work that the end speaks of. A canceled task wants none, and a worker
    /// waits for no result.
    fn wants_result_after_end(&self) -> bool {
        self.role == TaskRole::Initiator
            && matches!(self.phase, TaskPhase::Ended(end) if end != TaskEnd::Canceled)
    }

    /// Whether the task waits on the review of the result `seq` of the peer.
    fn has_in_review(&self, seq: u64) -> bool {
        self.phase == TaskPhase::InReview && self.seqs.results().newest() == seq
    }

    /// What a reaped record keeps of its end. Only an end that this node owes is sent again, so the
    /// text of another one goes.
    fn owed_end(&self) -> OwedEnd {
        OwedEnd {
            note: self.end_note().filter(|_| owes_end(self)),
            last_result: self.seqs.own_result(),
        }
    }

    /// The A2A state of the task, as the wire shows it.
    pub(crate) fn state(&self) -> TaskState {
        self.phase.state()
    }

    /// End the task as canceled by this node without a leg of its own to carry it (the peer
    /// left). The end takes the next seq, as the cancel of the sweep does, so that an end sent
    /// again later is no repeat of a seq that the peer may already hold.
    pub(crate) fn cancel_without_leg(&mut self, now: Instant) {
        self.close(TaskEnd::Canceled, now);
        self.seqs.apply_next();
    }

    /// What the beat of this record adds. Only the worker states an age, a progress and a seq: the
    /// sender's silence is not a check-in, a progress the sender holds is a copy of the worker's,
    /// and the sender's beat has no seq. The seq is that of the state held, so a leg in flight
    /// shows no seq yet.
    pub(crate) fn beat_extras(&self, now: Instant) -> BeatExtras {
        let from_worker = self.role == TaskRole::Receiver;
        let applied = self.seqs.applied();
        BeatExtras {
            progress: if from_worker {
                self.shown_progress
            } else {
                None
            },
            checkin_age_secs: from_worker
                .then(|| now.duration_since(self.last_worker_leg).as_secs()),
            seq: from_worker.then_some(applied),
        }
    }

    /// The state that the record holds, with the seq of the own leg that brought it.
    pub(crate) fn held(&self) -> (TaskState, u64) {
        (self.state(), self.seqs.applied())
    }

    /// Both parties beat every live task, whoever holds the ball: a human
    /// deciding, a reviewer reading, and a long build all look like silence,
    /// and each lost tasks at ~4 min. A beat proves the daemon is up, and the
    /// engine's orphan watch quits the daemon when its agent session dies. The
    /// silence cap covers the one case that watch cannot see: a live session
    /// whose agent forgot the task.
    fn should_keepalive(&self, now: Instant, cadence: Duration) -> bool {
        !self.phase.is_ended()
            && now.duration_since(self.last_sent) >= cadence
            && !self.skill_silence_exceeded(now)
    }

    fn skill_silence_exceeded(&self, now: Instant) -> bool {
        now.duration_since(self.last_skill_activity)
            > Duration::from_secs(task_skill_silence_max_secs())
    }
}

/// What one applied leg *is*, reduced from its wire form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LegKind {
    /// The task-creating `message/send` (`mesh:seq` 1) — the initiator minted the id and opened
    /// its record at dispatch; the worker opens its own when the message arrives.
    Offer,
    /// A mid-task `message/send` carrying a `taskId` (the initiator's answer /
    /// approval / change request, applied from the RPC path).
    Text,
    /// A status transition to `state` (never a beat).
    Status(TaskState),
    /// The worker's result — parks the task in review.
    Artifact,
    /// A liveness beat (keepalive / progress plumbing).
    Beat,
}

/// The fields of an applied leg the state machine needs.
pub(crate) struct LegInfo<'source> {
    pub task_id: &'source TaskId,
    /// The other party's key (inbound: the author; outbound: the `to`).
    pub peer_key: &'source AuthorKey,
    /// The other party's name. Only an `Offer` reads it, to open the record.
    pub peer: Option<&'source Nickname>,
    pub kind: LegKind,
    /// `true` if we sent this leg (outbound echo), `false` if it arrived.
    pub mine: bool,
    /// Whether the leg is news, as [`Applied::news`] says. A leg that is not news changes
    /// neither the state nor a clock.
    pub news: bool,
    /// Whom a check-in says the worker waits on; nobody for any other leg.
    pub wait: Waiting,
}

/// The value cluster [`ingest`] needs beyond its `tasks` registry handle.
#[derive(Clone, Copy)]
pub(crate) struct IngestLegParams<'caller> {
    pub(crate) frame: &'caller Authored,
    pub(crate) task_id: &'caller TaskId,
    pub(crate) mine: bool,
    pub(crate) now: Instant,
}

/// Feed one **validated logical** task frame into the registry, from the broadcast
/// (`mine = true`) or the receive (`mine = false`) path, with no reaped task listed. A frame that
/// is not a directed app frame belongs to no task and is a no-op.
///
/// On the `mine` path the caller must hand us the plaintext twin of the leg, not the wire frame:
/// the wire body is sealed to the addressee, and a status leg reads its state out of the body.
pub(crate) fn ingest(
    tasks: &mut HashMap<TaskId, TaskRecord>,
    params: IngestLegParams<'_>,
) -> Applied {
    let IngestLegParams {
        frame,
        task_id,
        mine,
        now,
    } = params;
    let MessageKind::App { to: Some(to), .. } = &frame.kind else {
        return Applied::NONE;
    };
    let author = frame.key();
    let leg = Leg {
        task_id,
        peer_key: if mine { to } else { &author },
        peer: None,
        source: LegSource::Frame(frame),
        mine,
        now,
    };
    apply_leg(tasks, &ClosedTasks::new(0), leg)
}

/// Take the own result that `approved` names, when the record did not take it before.
pub(crate) fn take_proven_result(
    tasks: &mut HashMap<TaskId, TaskRecord>,
    task_id: &TaskId,
    approved: ApprovedResult,
) {
    let Some(rec) = tasks.get(task_id) else {
        return;
    };
    let Some(seq) = rec.seqs.proven_result(approved) else {
        return;
    };
    let peer_key = rec.peer_key;
    let leg = Leg {
        task_id,
        peer_key: &peer_key,
        peer: None,
        source: LegSource::ProvenResult { seq },
        mine: true,
        now: Instant::now(),
    };
    apply_leg(tasks, &ClosedTasks::new(0), leg);
}

/// A leg of one task, as the state machine takes it in.
pub(crate) struct Leg<'caller> {
    pub task_id: &'caller TaskId,
    /// The other party's key: the author of a leg that arrived, the addressee of one we sent.
    pub peer_key: &'caller AuthorKey,
    /// The other party's name, which a brief records.
    pub peer: Option<&'caller Nickname>,
    pub source: LegSource<'caller>,
    /// `true` if we sent the leg (the echo of our own), `false` if it arrived.
    pub mine: bool,
    pub now: Instant,
}

/// Where a leg comes from.
pub(crate) enum LegSource<'caller> {
    /// A status or artifact frame.
    Frame(&'caller Authored),
    /// A message of the RPC path, by its `mesh:seq`: a brief when it opens the task, else a
    /// follow-up.
    Message { seq: u64, opens_task: bool },
    /// An own result that an approval names, whose frame is gone.
    ProvenResult { seq: u64 },
}

/// What a beat of the peer asks of this node, for the layer that sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LegAction {
    /// The beat of the worker shows a leg that never arrived, and this node has not asked the
    /// worker about that seq yet: ask for the task.
    Ask,
    /// The beat reached a task that this node ended by its own leg, which the peer never got: send
    /// the end again.
    Resend,
    /// The agent hears that a result is missing: a beat came after a result that names it, or too
    /// many are missing to wait for the beat.
    TellMissingResult(ResultGap),
}

/// What a received leg turned out to be, for the layer that surfaces it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Applied {
    /// Whether the leg is news: its `mesh:seq` is above the highest that the record took in from
    /// the peer, and its task is still open. A leg that is not news is dropped whole: it stays off
    /// the surface, and it moves no state and no clock.
    pub news: bool,
    /// What the leg is news of beyond its state: a check-in's move, or an end that this node
    /// asked for.
    pub leg_news: LegNews,
    /// What this node does before the leg reaches the agent, if there is anything to do.
    pub action: Option<LegAction>,
}

impl Applied {
    /// A leg that belongs to no task, or to a task of another peer.
    const NONE: Self = Self {
        news: false,
        leg_news: LegNews::Quiet,
        action: None,
    };
}

/// What the state machine reads out of a leg.
struct Facts {
    kind: LegKind,
    /// The `mesh:seq` that the sender stamped. A leg without one cannot be placed in the
    /// sequence. A beat repeats the seq of the last leg of its worker, and takes no place in the
    /// sequence.
    seq: Option<u64>,
    /// The result before this leg, on a result or an end whose worker names it.
    previous: Option<u64>,
    /// The note of a status leg, which is what the worker said last: a check-in's text, or the
    /// question it asked.
    text: Option<status_update_params::CappedText>,
    checkin: Option<CheckinFields>,
    beat: Option<(PeerBeat, Option<Progress>)>,
}

/// Read a frame. `None` for a frame that is no task leg, one whose payload does not parse, and
/// a beat that proves nothing now.
fn facts_of_frame(frame: &Authored, mine: bool, now: Instant) -> Option<Facts> {
    let MessageKind::App { tag, .. } = &frame.kind else {
        return None;
    };
    let mut facts = Facts {
        kind: LegKind::Artifact,
        seq: None,
        previous: None,
        text: None,
        checkin: None,
        beat: None,
    };
    match tag.as_str() {
        wire::STATUS => {
            let payload = status_update_params::status_payload(frame).ok()?;
            if status_update_params::is_beat(&payload) {
                // A beat older than one idle timeout proves nothing about the peer now.
                if !mine && is_stale(frame) {
                    return None;
                }
                facts.kind = LegKind::Beat;
                facts.seq = status_update_params::status_seq(&payload);
                facts.beat = Some((
                    PeerBeat {
                        checkin_age_secs: status_update_params::beat_checkin_age(&payload),
                        at: now,
                        sent_at: frame.timestamp,
                    },
                    status_update_params::leg_progress(&payload),
                ));
            } else {
                if payload.status.state == TaskState::Working {
                    facts.checkin = Some(CheckinFields {
                        waiting: status_update_params::status_waiting(&payload),
                        progress: status_update_params::leg_progress(&payload),
                    });
                }
                facts.text = status_update_params::status_text(&payload);
                facts.seq = status_update_params::status_seq(&payload);
                facts.previous = status_update_params::previous_result(
                    payload.metadata.as_ref(),
                    &payload.task_id,
                );
                facts.kind = LegKind::Status(payload.status.state);
            }
        }
        wire::ARTIFACT => {
            if let Ok(payload) = status_update_params::artifact_payload(frame) {
                facts.seq = status_update_params::artifact_seq(&payload);
                facts.previous = status_update_params::previous_result(
                    payload.metadata.as_ref(),
                    &payload.task_id,
                );
            }
        }
        _ => return None,
    }
    Some(facts)
}

/// The phase leg that an own status or result frame carries; `None` for any other frame.
pub(crate) fn own_phase_leg(frame: &Authored) -> Option<PhaseLeg> {
    let facts = facts_of_frame(frame, true, app_clock::now())?;
    let wait = facts
        .checkin
        .as_ref()
        .map_or(Waiting::Nobody, |checkin| checkin.waiting);
    Some(phase_leg(facts.kind, wait))
}

/// The seq of an own frame that carries a result; `None` for any other frame.
pub(crate) fn own_result_seq(frame: &Authored) -> Option<u64> {
    facts_of_frame(frame, true, app_clock::now())
        .filter(|facts| facts.kind == LegKind::Artifact)?
        .seq
}

/// The phase leg of a worker's status leg in `state`, waiting on `wait`.
pub(crate) fn status_phase_leg(state: TaskState, wait: Waiting) -> PhaseLeg {
    phase_leg(LegKind::Status(state), wait)
}

fn facts_of_message(seq: u64, opens_task: bool) -> Facts {
    let kind = if opens_task {
        LegKind::Offer
    } else {
        LegKind::Text
    };
    facts_with_seq(kind, seq)
}

fn facts_with_seq(kind: LegKind, seq: u64) -> Facts {
    Facts {
        kind,
        seq: Some(seq),
        previous: None,
        text: None,
        checkin: None,
        beat: None,
    }
}

/// Apply one leg to the registry: the one place that decides whether a leg is news, for a frame
/// and for a message of the RPC path alike, whoever sent it. A leg of the peer is news only when
/// its `mesh:seq` is above the highest that the record took in: a replay, and a leg that arrives
/// behind a newer one, are dropped whole, and so is a leg with no seq. A result that arrives behind a
/// newer leg is news for its content alone, because no other leg has it: it moves nothing. A beat takes no part in the
/// sequence. A task that closed (or that the sweep reaped) has no news, and neither has a task
/// that we hold no record of: the initiator opened its record at dispatch. A leg that is not news
/// moves no state and no clock.
pub(crate) fn apply_leg(
    tasks: &mut HashMap<TaskId, TaskRecord>,
    closed: &ClosedTasks,
    leg: Leg<'_>,
) -> Applied {
    let Leg {
        task_id,
        peer_key,
        peer,
        source,
        mine,
        now,
    } = leg;
    let facts = match source {
        LegSource::Frame(frame) => match facts_of_frame(frame, mine, now) {
            Some(facts) => facts,
            None => return Applied::NONE,
        },
        LegSource::Message { seq, opens_task } => facts_of_message(seq, opens_task),
        LegSource::ProvenResult { seq } => facts_with_seq(LegKind::Artifact, seq),
    };
    // A reaped task is over: a leg of it, an opening included, must not mint a record again.
    // Any non-terminal leg of the peer on it (a beat or an active check-in) still shows that the
    // peer never got its end.
    if !tasks.contains_key(task_id)
        && let Some(reaped) = closed.get(task_id)
    {
        let non_terminal = !matches!(facts.kind, LegKind::Status(state) if state.is_terminal());
        let resend = non_terminal && !mine && reaped.owes_end() && reaped.peer_key == *peer_key;
        return Applied {
            action: resend.then_some(LegAction::Resend),
            ..Applied::NONE
        };
    }
    let mut seqs = tasks.get(task_id).map_or_default(|rec| rec.seqs);
    let verdict = seqs.judge(facts.seq);
    // Read before the leg moves the phase: a check-in that parks is news only when it starts a park.
    let parked_before = tasks
        .get(task_id)
        .is_some_and(|rec| rec.phase == TaskPhase::Parked);
    let wait = facts
        .checkin
        .as_ref()
        .map_or(Waiting::Nobody, |checkin| checkin.waiting);
    // Read before the leg closes the record, which clears the review: the worker's `completed` on
    // a result this node approved is the end it asked for.
    let approved_end = !mine
        && facts.kind == LegKind::Status(TaskState::Completed)
        && tasks
            .get(task_id)
            .is_some_and(|rec| rec.phase == TaskPhase::Approved && rec.peer_key == *peer_key);
    let fresh = mine || facts.kind == LegKind::Beat || verdict != SeqVerdict::Replay;
    // A newer leg, or a snapshot, came before this result. It moves no phase then, and it is news,
    // because it is the only copy of the content.
    let late_result = !mine
        && !fresh
        && facts.kind == LegKind::Artifact
        && tasks
            .get(task_id)
            .is_some_and(|rec| rec.misses_result(facts.seq));
    // Counted before the phase moves, so that a result with no place moves nothing.
    let (is_news, untold) = if fresh || late_result {
        count_leg(&mut seqs, &facts, mine)
    } else {
        (false, None)
    };
    let reach = apply(
        tasks,
        &LegInfo {
            task_id,
            peer_key,
            peer,
            kind: facts.kind,
            mine,
            news: fresh && is_news,
            wait,
        },
        now,
    );
    // A leg of another peer changes nothing, and neither does any leg of a task that was over
    // before it: only the leg that closes a task still moves its record. A leg that the state
    // machine does not accept is no news and takes no seq in.
    let non_terminal = !matches!(facts.kind, LegKind::Status(state) if state.is_terminal());
    if reach == Reach::Finished
        && late_result
        && let Some(applied) = result_after_end(tasks, (task_id, peer_key), &facts)
    {
        return applied;
    }
    if reach == Reach::Finished && non_terminal && !mine {
        let resend = tasks
            .get(task_id)
            .is_some_and(|rec| owes_end(rec) && rec.peer_key == *peer_key);
        return Applied {
            action: resend.then_some(LegAction::Resend),
            ..Applied::NONE
        };
    }
    if matches!(reach, Reach::Foreign | Reach::Finished | Reach::Ignored) {
        return Applied::NONE;
    }
    if reach == Reach::Live
        && let Some(record) = tasks.get_mut(task_id)
    {
        if !mine {
            log_result(task_id, record.seqs.results(), &facts, is_news);
        }
        record.seqs = seqs;
    }
    let from_peer_beat = facts.kind == LegKind::Beat && !mine;
    let checkin = record_frame_facts(tasks, task_id, &facts, (mine, fresh, parked_before));
    let finished = closed.get(task_id).is_some();
    let older_result = facts.seq.filter(|seq| {
        let rec = tasks.get(task_id);
        late_result && is_news && !rec.is_some_and(|rec| rec.has_in_review(*seq))
    });
    // A lost leg comes first: the answer to the ask can show a newer result that is missing.
    let beaten = tasks.get_mut(task_id).filter(|_| from_peer_beat);
    let beat = beaten.and_then(|rec| beat_action(rec, facts.seq, now));
    let action = untold.map(LegAction::TellMissingResult).or(beat);
    Applied {
        news: is_news && !finished && reach != Reach::Unknown,
        leg_news: if finished {
            LegNews::Quiet
        } else if approved_end {
            LegNews::Expected
        } else if let Some(seq) = older_result {
            LegNews::OlderResult {
                seq,
                missing: missing_result(tasks, task_id),
            }
        } else {
            checkin
        },
        action,
    }
}

/// Count the seq of a leg on the side that sent it. A beat takes none. Says whether the leg is news
/// still, and which gap the agent must hear of before it.
fn count_leg(seqs: &mut SeqLedger, facts: &Facts, mine: bool) -> (bool, Option<ResultGap>) {
    let Some(seq) = facts.seq else {
        return (true, None);
    };
    match facts.kind {
        LegKind::Artifact if mine => seqs.apply_with_result(seq, seq),
        LegKind::Artifact => return seqs.take_in_result(seq, facts.previous),
        LegKind::Beat => {}
        LegKind::Offer | LegKind::Text | LegKind::Status(_) if mine => {
            seqs.apply_with_result(seq, facts.previous.unwrap_or_default());
        }
        LegKind::Status(state) if state.is_terminal() => {
            seqs.take_in_end(seq, facts.previous);
        }
        LegKind::Offer | LegKind::Text | LegKind::Status(_) => seqs.take_in(seq),
    }
    (true, None)
}

/// Log a result of the peer that is dropped, and one whose name is wrong. `before` is the chain that
/// it arrived at. Only a leg that the record accepts comes here: any other one is not worth a line.
fn log_result(task_id: &TaskId, before: ResultChain, facts: &Facts, is_news: bool) {
    let missed = facts.seq.filter(|seq| !before.holds(*seq));
    let Some(seq) = missed.filter(|_| facts.kind == LegKind::Artifact) else {
        return;
    };
    if let Some(named) = facts.previous.filter(|named| !before.fits(seq, *named)) {
        tracing::warn!(
            target: "agent_gossip::a2a",
            %task_id,
            seq,
            named,
            "a result names one before it, but this node knows of a later one"
        );
    }
    if !is_news {
        tracing::warn!(
            target: "agent_gossip::a2a",
            %task_id,
            seq,
            "a late result was dropped: too many results of the task are missing"
        );
    }
}

/// What a beat of the peer that states `beat_seq` asks of this node.
fn beat_action(rec: &mut TaskRecord, beat_seq: Option<u64>, now: Instant) -> Option<LegAction> {
    if asks_for_repair(rec, beat_seq, now) {
        return Some(LegAction::Ask);
    }
    if !rec.misses_untold_result(beat_seq) {
        return None;
    }
    rec.seqs.tell_results().map(LegAction::TellMissingResult)
}

/// The first result of `task_id` that has not arrived. The line of a late result names it, but does not
/// say what to ask for: it can still be on its way. So it does not count as the sign.
fn missing_result(tasks: &HashMap<TaskId, TaskRecord>, task_id: &TaskId) -> Option<u64> {
    let results = tasks.get(task_id)?.seqs.results();
    results.gap().map(|gap| gap.missing)
}

/// Take in a result that arrives behind the end of its task. The frozen record keeps its phase and
/// its clocks, and only the chain of the results moves.
fn result_after_end(
    tasks: &mut HashMap<TaskId, TaskRecord>,
    (task_id, peer_key): (&TaskId, &AuthorKey),
    facts: &Facts,
) -> Option<Applied> {
    let seq = facts.seq?;
    let record = tasks
        .get_mut(task_id)
        .filter(|rec| rec.wants_result_after_end() && rec.peer_key == *peer_key)?;
    let before = record.seqs.results();
    let (is_news, untold) = record.seqs.take_in_result(seq, facts.previous);
    log_result(task_id, before, facts, is_news);
    let leg_news = if is_news {
        let missing = missing_result(tasks, task_id);
        LegNews::OlderResult { seq, missing }
    } else {
        LegNews::Quiet
    };
    Some(Applied {
        news: is_news,
        leg_news,
        action: untold.map(LegAction::TellMissingResult),
    })
}

/// Whether a beat that repeats the seq `beat_seq` shows a leg that this node never took in, on a
/// task that is open, with no ask about it in flight. It marks the ask, so a task has one ask in
/// flight and a worker that beats fast costs one question at a time.
fn asks_for_repair(rec: &mut TaskRecord, beat_seq: Option<u64>, now: Instant) -> bool {
    let call_timeout = Duration::from_secs(tuning::CALL_TIMEOUT_SECS);
    let in_flight = rec
        .asked_at
        .is_some_and(|at| now.duration_since(at) < call_timeout);
    let shows_missing = rec.seqs.judge(beat_seq) != SeqVerdict::Replay;
    if in_flight || !shows_missing || rec.role != TaskRole::Initiator || rec.phase.is_ended() {
        return false;
    }
    rec.asked_at = Some(now);
    true
}

/// Forget that this node asked about `task_id`, because the ask never left: the next beat that
/// shows the missing leg asks again.
pub(crate) fn forget_ask(tasks: &mut HashMap<TaskId, TaskRecord>, task_id: &TaskId) {
    if let Some(rec) = tasks.get_mut(task_id) {
        rec.asked_at = None;
    }
}

/// Whether this node ended the task by a leg of its own, which a peer that still beats never got.
fn owes_end(rec: &TaskRecord) -> bool {
    matches!(rec.phase, TaskPhase::Ended(end) if end.owed_by(rec.role))
}

/// Whether `frame` ends its task.
pub(crate) fn is_end_leg(frame: &Authored) -> bool {
    facts_of_frame(frame, false, app_clock::now())
        .is_some_and(|facts| matches!(facts.kind, LegKind::Status(state) if state.is_terminal()))
}

/// Keep what a frame says beyond the state: the age of a beat and the progress it replays, and
/// the wait, the text and the progress of a check-in. Says what a check-in is news of.
fn record_frame_facts(
    tasks: &mut HashMap<TaskId, TaskRecord>,
    task_id: &TaskId,
    facts: &Facts,
    (mine, fresh, parked_before): (bool, bool, bool),
) -> LegNews {
    let Some(rec) = tasks.get_mut(task_id) else {
        return LegNews::Quiet;
    };
    // Only a beat from the other party says anything about its age, and a beat that a relay
    // delivers behind a newer one, or again, says nothing. The progress that the beat replays
    // follows the seq instead of the clock: the sender's record takes it when the seq is above
    // the one that set what it shows, which repairs a check-in that never arrived. The worker's
    // own record is the authority on its progress.
    if !mine && let Some((beat, progress)) = facts.beat {
        if rec.peer_beat.is_none_or(|held| held.sent_at < beat.sent_at) {
            rec.peer_beat = Some(beat);
        }
        if rec.role == TaskRole::Initiator
            && progress.is_some()
            && let Some(seq) = facts.seq.filter(|seq| *seq > rec.shown_seq)
        {
            rec.shown_progress = progress;
            rec.shown_seq = seq;
        }
    }
    // Every working leg restates whom the worker waits on, so a plain one clears it. A relay can
    // replay an old leg, so only a leg above the highest seq taken in updates it. A finished task
    // waits for nothing.
    let from_worker = mine == (rec.role == TaskRole::Receiver);
    let current = from_worker && fresh;
    let mut news = LegNews::Quiet;
    match facts.kind {
        // Only the leg that ended the task gets here with an ended record.
        LegKind::Status(_) if rec.phase.is_ended() => rec.set_status_text(facts.text.as_ref()),
        LegKind::Status(_) if current => {
            news = checkin_news(rec, facts.checkin.as_ref(), parked_before);
            if facts.text.is_some() {
                rec.set_status_text(facts.text.as_ref());
            }
            record_checkin(rec, facts.checkin.as_ref(), facts.seq);
        }
        LegKind::Offer | LegKind::Text | LegKind::Beat | LegKind::Status(_) | LegKind::Artifact => {
        }
    }
    news
}

/// What a current check-in is news of, read before the record takes it in. A park that is new is
/// news: it stops the initiator's alarm by the worker's word alone, so the initiator hears it once.
/// A check-in that restates the park is not.
fn checkin_news(rec: &TaskRecord, checkin: Option<&CheckinFields>, parked_before: bool) -> LegNews {
    let Some(checkin) = checkin else {
        return LegNews::Quiet;
    };
    if checkin.waiting == Waiting::Initiator && !parked_before {
        LegNews::Parked
    } else if quarter_changed(rec.last_progress, checkin.progress) {
        LegNews::QuarterMoved
    } else {
        LegNews::Quiet
    }
}

/// Keep the progress a check-in carries. Whom it waits on is the phase's, which the leg moved.
fn record_checkin(rec: &mut TaskRecord, checkin: Option<&CheckinFields>, seq: Option<u64>) {
    let Some(checkin) = checkin else {
        return;
    };
    if checkin.progress.is_some() {
        rec.last_progress = checkin.progress;
        // A beat that overtook this check-in may have shown a newer progress already.
        if let Some(seq) = seq.filter(|seq| *seq > rec.shown_seq) {
            rec.shown_progress = checkin.progress;
            rec.shown_seq = seq;
        }
    }
}

/// The check-in fields of a `working` status leg.
struct CheckinFields {
    waiting: Waiting,
    progress: Option<Progress>,
}

/// Whether a check-in puts the progress in another quarter than the one held. The first
/// progress after none does not count.
fn quarter_changed(held: Option<Progress>, new: Option<Progress>) -> bool {
    matches!(
        (held.map(Progress::quarter), new.map(Progress::quarter)),
        (Some(held), Some(new)) if held != new
    )
}

/// A beat older than one idle timeout proves nothing about the peer now. The
/// engine dedups by a bounded count, not by age, so a relay could re-inject an
/// old beat after the peer died. The bound is coarse on purpose, to tolerate
/// clock skew between hosts.
fn is_stale(frame: &Message) -> bool {
    match clock_skew(frame.timestamp) {
        Some(ClockSkew::Behind) => true,
        Some(ClockSkew::Ahead) => {
            warn_clock_ahead(&frame.author, frame.timestamp);
            true
        }
        None => false,
    }
}

/// The least time between two warnings that a clock runs ahead, so that a peer whose clock is off
/// does not write a line for every beat it sends.
const CLOCK_AHEAD_WARN_SECS: i64 = 300;

/// The second of the last warning that a clock runs ahead. One value for the whole process bounds
/// the warnings, whoever sends the beats.
static LAST_CLOCK_AHEAD_WARNING: AtomicI64 = AtomicI64::new(i64::MIN);

/// Warn that `author`'s clock, which stamped a beat at `sent_at`, runs ahead of ours: the beat was
/// ignored. At most one warning in [`CLOCK_AHEAD_WARN_SECS`], with the skew it saw.
fn warn_clock_ahead(author: &Nickname, sent_at: UnixSecs) {
    let now = UnixSecs::now();
    let last = LAST_CLOCK_AHEAD_WARNING.load(Ordering::Relaxed);
    if now.as_secs().saturating_sub(last) < CLOCK_AHEAD_WARN_SECS {
        return;
    }
    let claimed = LAST_CLOCK_AHEAD_WARNING.compare_exchange(
        last,
        now.as_secs(),
        Ordering::Relaxed,
        Ordering::Relaxed,
    );
    if claimed.is_ok() {
        let ahead = sent_at.since(now);
        tracing::warn!(
            target: "agent_gossip::a2a",
            %author,
            ahead_secs = ahead.as_secs(),
            "a beat from a clock that is ahead of ours by more than the tolerance was ignored: \
             the clocks of the two hosts differ"
        );
    }
}

/// How far a sender's clock is off ours, when it is off by more than the tolerance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClockSkew {
    /// What was sent is older than one idle timeout.
    Behind,
    /// What was sent is ahead of our clock by more than [`SKEW_FLOOR_SECS`] or one idle timeout,
    /// whichever is larger.
    Ahead,
}

/// The least that a clock may run ahead of ours before what it sends is ignored, whatever the idle
/// timeout: a host a minute off is healthy, and a low `--task-timeout-secs` must not turn it away.
const SKEW_FLOOR_SECS: u64 = 120;

/// Whether something sent at `sent_at` is older than one idle timeout, so that a relay could be
/// replaying it, or ahead of our clock, so that it would pin the order of what comes after it.
pub(crate) fn clock_skew(sent_at: UnixSecs) -> Option<ClockSkew> {
    #[cfg(test)]
    let now = UnixSecs::now() + two_members::frame_age();
    #[cfg(not(test))]
    let now = UnixSecs::now();
    skew_between(sent_at, now, task_timeout_secs())
}

/// [`clock_skew`] for a given `now` and idle timeout `timeout_secs`.
fn skew_between(sent_at: UnixSecs, now: UnixSecs, timeout_secs: u64) -> Option<ClockSkew> {
    if now.since(sent_at).as_secs() > timeout_secs {
        Some(ClockSkew::Behind)
    } else if sent_at.since(now).as_secs() > timeout_secs.max(SKEW_FLOOR_SECS) {
        Some(ClockSkew::Ahead)
    } else {
        None
    }
}

/// Whether the check-in clock runs: only while the worker holds the ball. A
/// question or an artifact waiting on the sender stops it, and so does a park: the worker owes
/// nothing until the initiator's next leg.
fn clock_runs(rec: &TaskRecord) -> bool {
    rec.phase.clock_runs()
}

/// How long the worker's agent has gone without a check-in, as the alarm clock counts it: from
/// the last leg of either agent, so a follow-up of the sender restarts it.
fn checkin_age(rec: &TaskRecord, now: Instant) -> Duration {
    with_beat_age(rec, now, now.duration_since(rec.last_skill_activity))
}

/// How long the worker's agent has really been silent, for the line of the alarm: a follow-up of
/// the sender does not shorten it.
fn worker_silence(rec: &TaskRecord, now: Instant) -> Duration {
    with_beat_age(rec, now, now.duration_since(rec.last_worker_leg))
}

/// The smaller of the `local` age and the age in the worker's last beat, so one lost silent
/// check-in raises no false alarm.
fn with_beat_age(rec: &TaskRecord, now: Instant, local: Duration) -> Duration {
    let stated = rec.peer_beat.and_then(|beat| {
        beat.checkin_age_secs
            .map(|age| Duration::from_secs(age).saturating_add(now.duration_since(beat.at)))
    });
    stated.map_or(local, |stated| stated.min(local))
}

/// Whether `text` holds nothing but whitespace.
fn is_blank(text: &str) -> bool {
    text.trim().is_empty()
}

/// The brief or follow-up that the worker has not answered, as a reminder repeats it.
///
/// The text is peer-controlled and bound for the worker's agent, so it loses its control
/// characters except the newline and is capped at `TASK_UNANSWERED_TEXT_MAX_CHARS`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Unanswered {
    pub text: String,
    /// Whether the cap cut the text.
    pub truncated: bool,
    /// Whether the message carries a file, which the reminder does not repeat.
    pub has_file: bool,
    /// Whether the message is the opening brief, which the worker never picked up, and not a
    /// follow-up.
    pub brief: bool,
}

impl Unanswered {
    pub(crate) fn of(message: &super::Message, brief: bool) -> Self {
        let lines: Vec<&str> = message
            .parts
            .iter()
            .filter_map(|part| part.text.as_deref())
            .collect();
        let capped = status_update_params::capped_text(
            &lines.join("\n"),
            tuning::TASK_UNANSWERED_TEXT_MAX_CHARS,
        );
        let (text, truncated) =
            capped.map_or_else(Default::default, |capped| (capped.text, capped.truncated));
        let has_file = message
            .parts
            .iter()
            .any(|part| part.raw.is_some() || part.url.is_some());
        Self {
            text,
            truncated,
            has_file,
            brief,
        }
    }
}

/// The alarms and reminders that fall due at `now`, each marked so the next
/// one waits a full interval. The alarm is the sender's, from 2·X after the
/// last activity; the reminder is the worker's, from X. A worker whose beats
/// carry no check-in age counts the silence it sees itself.
pub(crate) fn due_checkins(
    tasks: &mut HashMap<TaskId, TaskRecord>,
    interval: Duration,
    now: Instant,
) -> (Vec<OverdueNotice>, Vec<CheckinNotice>) {
    let mut overdue = Vec::new();
    let mut reminders = Vec::new();
    for (task_id, rec) in in_opening_order(tasks) {
        if !clock_runs(rec)
            || rec
                .last_notice
                .is_some_and(|at| now.duration_since(at) < interval)
        {
            continue;
        }
        match rec.role {
            TaskRole::Initiator => {
                let age = checkin_age(rec, now);
                if age >= interval.saturating_mul(2) {
                    rec.last_notice = Some(now);
                    rec.overdue_alarms = rec.overdue_alarms.saturating_add(1);
                    let not_picked_up = rec.phase == TaskPhase::Offered;
                    let label = rec.label.clone();
                    let waiting = rec.phase.waiting();
                    overdue.push(OverdueNotice {
                        task_id: task_id.clone(),
                        peer: rec.peer.clone(),
                        label,
                        age_secs: worker_silence(rec, now).as_secs(),
                        waiting,
                        not_picked_up,
                        alarm: rec.overdue_alarms,
                    });
                }
            }
            TaskRole::Receiver => {
                if now.duration_since(rec.last_skill_activity) >= interval {
                    rec.last_notice = Some(now);
                    let unanswered = rec.unanswered.as_ref();
                    let text: Option<String> = unanswered
                        .map(|unanswered| unanswered.text.clone())
                        .filter(|text| !is_blank(text));
                    let truncated = unanswered.is_some_and(|unanswered| unanswered.truncated);
                    let has_file = unanswered.is_some_and(|unanswered| unanswered.has_file);
                    let brief = unanswered.is_some_and(|unanswered| unanswered.brief);
                    reminders.push(CheckinNotice {
                        task_id: task_id.clone(),
                        peer: rec.peer.clone(),
                        text,
                        truncated,
                        has_file,
                        brief,
                    });
                }
            }
        }
    }
    (overdue, reminders)
}

/// Raise the alarms and reminders that are due, on the tick.
pub(crate) fn tick_checkins(app: &mut A2aApp) {
    let (overdue, reminders) = due_checkins(
        &mut app.tasks,
        Duration::from_secs(task_checkin_secs()),
        app_clock::now(),
    );
    for notice in &overdue {
        app.output.task_overdue(notice);
    }
    for notice in &reminders {
        app.output.checkin_due(notice);
    }
}

/// What an end says beside its state and its seq.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OwedEnd {
    /// The text of the end, so that the peer still learns the reason. It has at most
    /// `TASK_STATUS_TEXT_MAX_CHARS` characters, and the mark of a cut text after them.
    pub note: Option<String>,
    /// The seq of the last result of this node, and 0 for none.
    pub last_result: u64,
}

/// What a reaped task keeps: enough to answer its own peer's `GetTask`, not
/// the full record.
pub(crate) struct ClosedTask {
    pub peer_key: AuthorKey,
    pub peer: Nickname,
    pub role: TaskRole,
    pub end: TaskEnd,
    /// The seq of the last leg that this node sent in the task, so that its snapshot still
    /// tells a peer how far the task got, and an end that it sends again keeps its place.
    pub seq: u64,
    /// The rest of the end. It goes when `ClosedTasks` drops the task.
    pub owed: OwedEnd,
}

impl ClosedTask {
    pub(crate) fn state(&self) -> TaskState {
        TaskPhase::Ended(self.end).state()
    }

    fn owes_end(&self) -> bool {
        self.end.owed_by(self.role)
    }
}

/// The reaped tasks, oldest dropped first once `cap` is reached. A map, because
/// `BoundedFifoSet` keeps only ids and does not say what it evicted.
pub(crate) struct ClosedTasks {
    cap: usize,
    order: VecDeque<TaskId>,
    by_id: HashMap<TaskId, ClosedTask>,
}

impl ClosedTasks {
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            cap,
            order: VecDeque::new(),
            by_id: HashMap::new(),
        }
    }

    pub(crate) fn insert(&mut self, task_id: TaskId, closed: ClosedTask) {
        if self.by_id.insert(task_id.clone(), closed).is_none() {
            self.order.push_back(task_id);
        }
        while self.order.len() > self.cap {
            if let Some(oldest) = self.order.pop_front() {
                self.by_id.remove(&oldest);
            }
        }
    }

    pub(crate) fn get(&self, task_id: &TaskId) -> Option<&ClosedTask> {
        self.by_id.get(task_id)
    }
}

/// Whether the registry has room for one more task offered by a peer.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Admission {
    Ok,
    /// That peer already holds its allowance of live tasks with us.
    PeerAtCap,
    /// The registry is full across every peer.
    RegistryFull,
}

/// May `peer` open one more task with us?
///
/// A task offer is the only registry entry a remote peer mints directly, so
/// this is where `tasks` is kept bounded — the discipline every other
/// registry already follows (`register_a2a_waiter`, `register_poll_waiter`).
/// The per-peer quota is the load-bearing one: a global cap alone would let a
/// single flooder fill the registry and lock every honest peer out, which
/// turns a leak into a denial of service. The global cap is the memory
/// backstop behind it, since nothing stops an attacker minting fresh
/// identities.
pub(crate) fn admit_new_task(
    tasks: &HashMap<TaskId, TaskRecord>,
    peer_key: &AuthorKey,
) -> Admission {
    if tasks.len() >= tuning::TASKS_CAP {
        return Admission::RegistryFull;
    }
    let live_with_peer = tasks
        .values()
        .filter(|rec| rec.peer_key == *peer_key && !rec.phase.is_ended())
        .count();
    if live_with_peer >= tuning::TASKS_PER_PEER_CAP {
        return Admission::PeerAtCap;
    }
    Admission::Ok
}

/// What the worker's `Task` says about its task: the part of it that a record takes in.
pub(crate) struct Snapshot {
    pub(crate) state: TaskState,
    /// The seq of the last leg of the worker, `mesh:seq` of the task. A snapshot without one says
    /// nothing about how far the worker got, and is not taken in.
    pub(crate) seq: Option<u64>,
    pub(crate) progress: Option<Progress>,
    /// What the worker said last, which is the question when it asked one.
    pub(crate) text: Option<status_update_params::CappedText>,
    pub(crate) waiting: Waiting,
    pub(crate) review: bool,
    /// The last result of the worker, on a task that is over.
    pub(crate) last_result: Option<u64>,
}

/// The value cluster [`reconcile_initiator`] needs beyond its `tasks` registry handle.
pub(crate) struct ReconcileParams<'caller> {
    pub(crate) task_id: &'caller TaskId,
    pub(crate) peer_key: &'caller AuthorKey,
    pub(crate) snapshot: Snapshot,
    pub(crate) now: Instant,
    /// Whether the snapshot answers this node's latest leg of the task, so it shows the worker
    /// after that leg: such a snapshot may move the phase with no new leg of the worker.
    pub(crate) answers_latest: bool,
}

/// Reconcile the **initiator**-side record of a task with the authoritative `Task` that its worker
/// returned over RPC (`SendMessage` or `GetTask`). The record exists from dispatch, so a reply
/// never creates one: a task that this node holds no record of is left alone. A terminal record is
/// frozen.
///
/// A snapshot whose seq is above the highest that the record took in says that legs were lost on
/// the way, and the snapshot stands for them: the record takes in its state, progress, text and
/// flags, and counts the seq as taken in, so the legs that come later are judged against it. One
/// path serves every lost leg. No check-in clock moves: the snapshot is not an agent's leg.
///
/// Returns the event for a sender that must answer when the snapshot moved the task into
/// `input-required`, since the question that put it there is the one leg that cannot be repaired
/// without the agent reading it again, and for an end, so that the task list of the sender ends the
/// row: the end leg that comes after the snapshot is a replay, kept off the surface. An end that an
/// approval asked for is marked `approved`, and wakes no one.
pub(crate) fn reconcile_initiator(
    tasks: &mut HashMap<TaskId, TaskRecord>,
    params: ReconcileParams<'_>,
) -> Option<GapNotice> {
    let ReconcileParams {
        task_id,
        peer_key,
        snapshot,
        now,
        answers_latest,
    } = params;
    let rec = tasks.get_mut(task_id)?;
    // Only from the task's own worker. The caller has already proved this response answers a call
    // we made to `peer_key`, but that says nothing about *which* task the answer may name: any
    // peer we call once could otherwise return a Task id belonging to a different peer and drive
    // it terminal, or keep refreshing it past the reaper. The record's own counterparty is the
    // authority.
    if rec.peer_key != *peer_key || rec.role != TaskRole::Initiator || rec.phase.is_ended() {
        return None;
    }
    // A reply shows that the worker is alive, and it moves the reaper's clocks and no other.
    rec.last_activity = now;
    rec.last_peer_activity = now;
    // Any reply ends the ask in flight, whether or not it carries news: the next beat that shows
    // a missing leg asks again.
    rec.asked_at = None;
    // A snapshot that names no phase says nothing coherent about the task: it is not taken in,
    // and its seq is not either, so the legs that come after it are still judged as new.
    let Some(phase) = TaskPhase::parse_wire(snapshot.state, snapshot.review, snapshot.waiting)
    else {
        tracing::debug!(
            target: "agent_gossip::a2a",
            %task_id,
            state = snapshot.state.friendly_name(),
            review = snapshot.review,
            waiting = snapshot.waiting.as_str(),
            "a worker's snapshot names no phase and is not taken in"
        );
        return None;
    };
    // A message of this node moves the worker's phase without a leg of the worker, so the answer
    // to this node's latest leg shows a phase that the seq alone cannot tell is new: one that
    // crossed a leg of the worker on the way, and only the worker's word can settle it. It is
    // taken in quietly, since no leg of the worker was lost.
    if answers_latest && snapshot.seq == Some(rec.seqs.taken_in()) {
        rec.phase = rec.phase.after_answer(phase);
        return None;
    }
    let SeqVerdict::New(seq) = rec.seqs.judge(snapshot.seq) else {
        return None;
    };
    // Refused whole, as a snapshot that names no phase is: its seq stays open for the real leg, so
    // the next beat with that seq asks again. A correct worker sends no such snapshot: its record
    // leaves the offer in the same step that gives it a seq to state.
    let phase = rec.phase.after_lost_legs(phase)?;
    if phase == TaskPhase::InReview {
        rec.seqs.miss_result(seq);
    } else if phase.is_ended() {
        rec.seqs.take_in_end(seq, snapshot.last_result);
    } else {
        rec.seqs.take_in(seq);
    }
    // The answer to an approval shows the end that the approval asked for: no leg was lost, and the
    // agent already knows. Read before the end clears the review.
    let approved_end =
        phase == TaskPhase::Ended(TaskEnd::Completed) && rec.phase == TaskPhase::Approved;
    // A park stops this node's alarm by the worker's word alone, so a lost one is heard once too.
    let starts_park = phase == TaskPhase::Parked && rec.phase != TaskPhase::Parked;
    if let TaskPhase::Ended(end) = phase {
        rec.close(end, now);
    } else {
        rec.phase = phase;
    }
    if snapshot.text.is_some() {
        rec.set_status_text(snapshot.text.as_ref());
    }
    if snapshot.progress.is_some() && seq > rec.shown_seq {
        rec.shown_progress = snapshot.progress;
        rec.shown_seq = seq;
    }
    // An alarm raised for a wait that the worker had already ended is no longer this node's.
    if !rec.phase.clock_runs() {
        rec.overdue_alarms = 0;
    }
    let asks = snapshot.state == TaskState::InputRequired;
    (asks || starts_park || snapshot.state.is_terminal())
        .then(|| gap_notice(task_id, rec, &snapshot, approved_end))
}

/// The notice that the result `gap.missing` of `task_id` has not arrived.
pub(crate) fn missing_result_notice(
    tasks: &HashMap<TaskId, TaskRecord>,
    task_id: &TaskId,
    gap: ResultGap,
) -> Option<GapNotice> {
    let rec = tasks.get(task_id)?;
    Some(GapNotice {
        task_id: task_id.clone(),
        peer: rec.peer.clone(),
        label: rec.label.clone(),
        state: rec.state(),
        text: None,
        truncated: false,
        review: rec.phase == TaskPhase::InReview,
        // The result that did arrive is owed a review, so the agent must see this notice.
        waiting: Waiting::Nobody,
        approved: false,
        missing_result: Some(gap.missing),
        after_result: Some(gap.after),
    })
}

/// The notice for a snapshot that moved the task where a lost leg would have: into a question, a
/// park, or its end. A snapshot in review carries no text: what the worker said last is then an older
/// check-in, and the result that parked the task is the leg that was lost.
fn gap_notice(
    task_id: &TaskId,
    rec: &TaskRecord,
    snapshot: &Snapshot,
    approved: bool,
) -> GapNotice {
    let in_review = rec.phase == TaskPhase::InReview;
    let capped = snapshot.text.as_ref().filter(|_| !in_review);
    let text = capped.map(|capped| capped.text.clone());
    let truncated = capped.is_some_and(|capped| capped.truncated);
    let results = rec.seqs.results();
    let gap = results.gap().filter(|_| in_review);
    let (missing_result, after_result) = gap.map(|gap| (gap.missing, gap.after)).unzip();
    GapNotice {
        task_id: task_id.clone(),
        peer: rec.peer.clone(),
        label: rec.label.clone(),
        state: snapshot.state,
        text,
        truncated,
        review: in_review,
        waiting: rec.phase.waiting(),
        approved,
        missing_result,
        after_result,
    }
}

/// Record the cancel that this node sends now, at the call, whether or not the leg reaches the
/// peer: a cancel is the decision of the canceller, not a copy of a state of the peer. The seq of
/// the leg counts as applied with it, because a canceled record owes its end, and the end that is
/// sent again keeps the seq of the leg that the peer missed: a seq that the peer holds is dropped.
pub(crate) fn record_own_cancel(
    tasks: &mut HashMap<TaskId, TaskRecord>,
    task_id: &TaskId,
    now: Instant,
) {
    let Some(peer_key) = tasks.get(task_id).map(|rec| rec.peer_key) else {
        return;
    };
    apply(
        tasks,
        &LegInfo {
            task_id,
            peer_key: &peer_key,
            peer: None,
            kind: LegKind::Status(TaskState::Canceled),
            mine: true,
            news: true,
            wait: Waiting::Nobody,
        },
        now,
    );
    if let Some(rec) = tasks.get_mut(task_id) {
        rec.seqs.apply_sent();
    }
}

/// Record a follow-up we just sent into a task we opened, with the `mesh:seq` it carried. It
/// hands the task back to the worker at dispatch, not on the reply, so a lost reply or request
/// leaves no record parked on us with the check-in clock stopped. The seq is consumed here and
/// nowhere before, so a follow-up that was never sent leaves the counter where it was.
pub(crate) fn note_follow_up_sent(
    tasks: &mut HashMap<TaskId, TaskRecord>,
    task_id: &TaskId,
    peer_key: &AuthorKey,
    (seq, now): (u64, Instant),
) {
    let Some(rec) = tasks.get_mut(task_id).filter(|rec| {
        rec.role == TaskRole::Initiator && rec.peer_key == *peer_key && !rec.phase.is_ended()
    }) else {
        return;
    };
    rec.seqs.apply(seq);
    apply(
        tasks,
        &LegInfo {
            task_id,
            peer_key,
            peer: None,
            kind: LegKind::Text,
            mine: true,
            news: true,
            wait: Waiting::Nobody,
        },
        now,
    );
}

/// Record that the follow-up just sent approved the result in review: the worker's daemon completes
/// the task on it, so the `completed` that follows is the end this node asked for. The follow-up
/// itself went through [`note_follow_up_sent`], which handed the task back to the worker and keeps
/// the clock running: an approval that is lost raises the alarm like any unanswered leg.
pub(crate) fn note_approval_sent(tasks: &mut HashMap<TaskId, TaskRecord>, task_id: &TaskId) {
    if let Some(rec) = tasks
        .get_mut(task_id)
        .filter(|rec| rec.role == TaskRole::Initiator)
    {
        rec.phase = rec.phase.approve();
    }
}

/// Take back the approval that the worker refused: the task works again, so the end that comes is
/// news, and a second approval is refused here until a result is in review again.
pub(crate) fn take_back_approval(tasks: &mut HashMap<TaskId, TaskRecord>, task_id: &TaskId) {
    if let Some(rec) = tasks
        .get_mut(task_id)
        .filter(|rec| rec.role == TaskRole::Initiator)
    {
        rec.phase = rec.phase.withdraw_approval();
    }
}

/// The seq that the next leg of `task_id` takes, when we hold the task. Nothing is consumed until
/// [`take_seq`], so a leg that fails before it leaves leaves the counter where it was.
pub(crate) fn next_seq(tasks: &HashMap<TaskId, TaskRecord>, task_id: &TaskId) -> Option<u64> {
    tasks.get(task_id)?.seqs.next()
}

/// Count `seq` as sent: the leg that carries it is about to leave.
pub(crate) fn take_seq(tasks: &mut HashMap<TaskId, TaskRecord>, task_id: &TaskId, seq: u64) {
    if let Some(rec) = tasks.get_mut(task_id) {
        rec.seqs.send(seq);
    }
}

/// Give `seq` back when its leg failed before it left, unless a later leg took a higher one.
pub(crate) fn give_back_seq(tasks: &mut HashMap<TaskId, TaskRecord>, task_id: &TaskId, seq: u64) {
    if let Some(rec) = tasks.get_mut(task_id) {
        rec.seqs.give_back(seq);
    }
}

/// Give the initiator-side record the task label its worker echoed in `GetTask`,
/// unless it already holds one. A snapshot from another peer changes nothing.
pub(crate) fn set_label(
    tasks: &mut HashMap<TaskId, TaskRecord>,
    task_id: &TaskId,
    peer_key: &AuthorKey,
    label: Option<String>,
) {
    if let Some(rec) = tasks.get_mut(task_id)
        && rec.role == TaskRole::Initiator
        && rec.peer_key == *peer_key
        && rec.label.is_none()
    {
        rec.label = label;
    }
}

/// Apply one task leg to the registry, advancing the coarse machine.
/// Monotonic + idempotent + terminal-frozen.
pub(crate) fn apply(
    tasks: &mut HashMap<TaskId, TaskRecord>,
    leg: &LegInfo<'_>,
    now: Instant,
) -> Reach {
    // A terminal record is immutable — late/duplicate legs are ignored.
    if tasks
        .get(leg.task_id)
        .is_some_and(|rec| rec.phase.is_ended())
    {
        return Reach::Finished;
    }

    if matches!(leg.kind, LegKind::Offer)
        && let Some(peer) = leg.peer
    {
        // The opening leg mints the record; a duplicate offer just touches it.
        tasks.entry(leg.task_id.clone()).or_insert_with(|| {
            TaskRecord::open(
                (*leg.peer_key, peer.clone()),
                TaskRole::Receiver,
                TaskPhase::Offered,
                now,
            )
        });
    }

    let Some(rec) = tasks.get_mut(leg.task_id) else {
        // A non-offer leg for a task we never saw open — drop it (out of
        // order, or a task that began before our join horizon).
        return Reach::Unknown;
    };

    // Only the task's own counterparty may drive it. The frame is
    // signature-verified upstream, but a signature is not a party: `advance`
    // *derives* the sender from our own role, so without this an unchecked leg
    // is attributed to the counterparty by construction and any mesh member
    // could close, park, or beat a task they are not in.
    if rec.peer_key != *leg.peer_key {
        return Reach::Foreign;
    }

    // A leg that is not news must not move the state either: a question replayed after its
    // answer, a follow-up replayed behind a newer question, or a check-in delayed behind its
    // own artifact would otherwise undo what a later leg decided. A beat is liveness only.
    if !leg.mine && !leg.news && leg.kind != LegKind::Beat {
        return Reach::Live;
    }
    let accepted = advance(rec, leg);
    // Any leg of the peer shows that the peer is alive, accepted or not.
    rec.last_activity = now;
    if leg.mine {
        rec.last_sent = now;
    } else {
        rec.last_peer_activity = now;
    }
    if !accepted {
        return Reach::Ignored;
    }
    if rec.phase.is_ended() {
        rec.set_status_text(None);
    }
    if leg.kind != LegKind::Beat && leg.news {
        rec.last_skill_activity = now;
        rec.last_skill_unix = UnixSecs::now();
        rec.last_notice = None;
        if leg.mine && rec.role == TaskRole::Receiver {
            rec.unanswered = None;
        }
        if leg.mine == (rec.role == TaskRole::Receiver) {
            rec.last_worker_leg = now;
            rec.overdue_alarms = 0;
        }
    }
    Reach::Live
}

/// Where a leg landed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reach {
    /// The task is open, and the leg came from its counterparty.
    Live,
    /// The task is over, so its record is frozen.
    Finished,
    /// The leg came from a peer that is not the task's counterparty.
    Foreign,
    /// We hold no record of the task.
    Unknown,
    /// The leg came from the counterparty, but the state machine has no transition for it in the
    /// state of the task. It shows that the peer is alive and is nothing else.
    Ignored,
}

/// The per-leg coarse transition (state + review + ball). Says whether the leg is one that the
/// state machine accepts in the state of the record: only an accepted leg is news, and only an
/// accepted leg moves the check-in clock. An illegal, out-of-order or misdirected leg is ignored
/// (the conservative, no-consensus rule). Direction matters: only the worker advances into
/// `working` / `input-required` / `rejected` / `failed` **and closes the task with `completed`**
/// (native A2A — the server drives its own task to terminal); the initiator only sends messages
/// (answers / approval / change requests). `canceled` is open to both (and to the daemon's own
/// timeout).
fn advance(rec: &mut TaskRecord, leg: &LegInfo<'_>) -> bool {
    let sender = if leg.mine {
        rec.role
    } else {
        rec.role.opposite()
    };
    let Some(next) = rec.phase.after(phase_leg(leg.kind, leg.wait), sender) else {
        return false;
    };
    rec.phase = next;
    true
}

/// The leg as the phase machine reads it. A cancel carries no delivery: the canceller's own path
/// marks it unconfirmed after.
fn phase_leg(kind: LegKind, wait: Waiting) -> PhaseLeg {
    match kind {
        LegKind::Offer | LegKind::Beat => PhaseLeg::Touch,
        LegKind::Text => PhaseLeg::Message,
        LegKind::Artifact => PhaseLeg::Result,
        LegKind::Status(TaskState::Working) => PhaseLeg::Checkin(wait),
        LegKind::Status(TaskState::InputRequired) => PhaseLeg::Question,
        LegKind::Status(TaskState::Completed) => PhaseLeg::End(TaskEnd::Completed),
        LegKind::Status(TaskState::Failed) => PhaseLeg::End(TaskEnd::Failed),
        LegKind::Status(TaskState::Rejected) => PhaseLeg::End(TaskEnd::Rejected),
        LegKind::Status(TaskState::Canceled) => PhaseLeg::End(TaskEnd::Canceled),
        LegKind::Status(
            TaskState::Submitted | TaskState::AuthRequired | TaskState::Unspecified,
        ) => PhaseLeg::Unsent,
    }
}

/// An end that this node sends again.
#[derive(Debug, PartialEq, Eq)]
struct EndLeg {
    task_id: TaskId,
    peer_key: AuthorKey,
    state: TaskState,
    /// The seq of the leg that ended the task.
    seq: u64,
    end: OwedEnd,
}

impl EndLeg {
    fn metadata(&self) -> serde_json::Value {
        serde_json::json!({
            META_SEQ: self.seq,
            META_PREV_RESULT: self.end.last_result,
        })
    }
}

/// The ends that this node owes now: 1 for each task that a beat showed unfinished at the peer. A
/// task that this node no longer holds, or did not end by a leg of its own, owes nothing.
fn owed_end_legs(
    tasks: &HashMap<TaskId, TaskRecord>,
    closed: &ClosedTasks,
    owed: &[(TaskId, AuthorKey)],
) -> Vec<EndLeg> {
    owed.iter()
        .filter_map(|(task_id, peer_key)| {
            let from_record = tasks.get(task_id).filter(|rec| owes_end(rec)).map(|rec| {
                let (state, seq) = rec.held();
                (state, seq, rec.owed_end())
            });
            let reaped = closed.get(task_id).filter(|reaped| reaped.owes_end());
            let from_reaped: Option<(TaskState, u64, OwedEnd)> =
                reaped.map(|reaped| (reaped.state(), reaped.seq, reaped.owed.clone()));
            let (state, seq, end) = from_record.or(from_reaped)?;
            Some(EndLeg {
                task_id: task_id.clone(),
                peer_key: *peer_key,
                state,
                seq,
                end,
            })
        })
        .collect()
}

/// Build, sign, and start delivering a directed status frame without awaiting `Delivered::Pending`
/// inline on the event loop (which would freeze the loop and deadlock `state.send_started`).
/// The frame id, which a receipt names, and the outcome; `None` when the send did not start.
async fn deliver_status(
    state: &EventLoopState,
    context: &HandlerCtx<'_>,
    peer_key: &AuthorKey,
    update: &super::TaskStatusUpdate,
) -> Option<(String, Delivered)> {
    let body = status_update_params::payload_body(update).ok()?;
    let body = broadcast_params::seal_directed(state, peer_key, &body).ok()?;
    let kind = MessageKind::App {
        tag: wire::app_tag(wire::STATUS),
        to: Some(*peer_key),
        corr: None,
    };
    let message =
        Message::new_frame(context.mesh, context.author, kind, body).sign(state.identity());
    let bytes = message.serialize().ok()?;
    let delivered = habilis_network::ops::deliver(&message, bytes, state, context.sender)
        .await
        .ok()?;
    Some((message.id.as_str().to_owned(), delivered))
}

/// Send the ends that the app owes now, without waiting for the task sweep. The receive path calls
/// it after each frame that owed one.
pub(crate) async fn send_owed_ends(
    state: &EventLoopState,
    app: &mut A2aApp,
    context: &HandlerCtx<'_>,
) {
    let owed = app.take_owed_ends();
    let legs = owed_end_legs(&app.tasks, &app.closed_tasks, &owed);
    for leg in &legs {
        let (task_id, peer_key) = (&leg.task_id, &leg.peer_key);
        let update = status_update_params::status_update(
            context.mesh,
            status_update_params::StatusUpdateParams {
                task_id,
                state: leg.state,
                note: leg.end.note.as_deref(),
                metadata: Some(leg.metadata()),
            },
        );
        if leg.state == TaskState::Canceled {
            let sent_at = app_clock::now();
            if let Some(sent) = deliver_status(state, context, peer_key, &update).await {
                app.note_sent_ref(&sent.0, peer_key);
                app.unconfirmed_cancels.note_resent(task_id, sent, sent_at);
            }
        } else {
            let _ = broadcast_status(state, context, peer_key, &update).await;
        }
    }
}

/// Tell the peer that the sweep canceled the task. It is a new leg, so it takes the next seq.
async fn send_timeout_cancel(
    state: &EventLoopState,
    app: &mut A2aApp,
    context: &HandlerCtx<'_>,
    (task_id, peer_key): (&TaskId, &AuthorKey),
) {
    let mut metadata = serde_json::json!({});
    metadata[META_REASON] = "timeout".into();
    if let Some(rec) = app.tasks.get_mut(task_id) {
        rec.seqs.apply_next();
        metadata[META_SEQ] = rec.seqs.applied().into();
    }
    let update = status_update_params::status_update(
        context.mesh,
        status_update_params::StatusUpdateParams::new(task_id, TaskState::Canceled)
            .with_metadata(metadata),
    );
    let sent = deliver_status(state, context, peer_key, &update).await;
    let first_leg = sent.map(|(leg, _)| leg);
    if let Some(leg) = &first_leg {
        app.note_sent_ref(leg, peer_key);
    }
    app.unconfirmed_cancels
        .add(task_id.clone(), *peer_key, first_leg);
}

/// Sweep the registry for tasks idle past the debounce timeout, then
/// **garbage-collect** records that have been terminal longer than the
/// timeout. Each eviction freezes the record, emits a `task_timeout` event,
/// and broadcasts a terminal `canceled` status (with the timeout reason in
/// metadata) so the peer converges; the GC pass keeps `state.tasks` bounded
/// (a terminal record older than the timeout is past the dedup window — no
/// further leg for that task will arrive, so it is safe to drop). The task
/// analogue of the engine's own lifecycle silence sweep.
pub(crate) async fn tick_task_sweep(
    state: &mut EventLoopState,
    app: &mut A2aApp,
    context: &HandlerCtx<'_>,
    out: &emission::Output,
) {
    let now = app_clock::now();
    let timeout = Duration::from_secs(task_timeout_secs());
    // Before the reap, which forgets what is missing.
    let wait = timeout.min(Duration::from_secs(task_keepalive_secs()));
    for gap in results_missing_after_end(&mut app.tasks, now, wait) {
        out.task_gap(&gap);
    }
    let (expired, reaped) = sweep_tasks(app, now, timeout);

    for (task_id, peer_key) in &expired {
        out.task_timeout(task_id, emission::TaskGoneReason::Timeout);
        tracing::debug!(%task_id, peer = %peer_key, "task evicted (idle-debounce timeout)");
        send_timeout_cancel(state, app, context, (task_id, peer_key)).await;
    }
    let (tasks, closed) = (&app.tasks, &app.closed_tasks);
    app.unconfirmed_cancels
        .retain_known(|task_id| tasks.contains_key(task_id) || closed.get(task_id).is_some());

    // A reaped task's offloaded blobs go with it — unlink their spool files
    // (the review window has long closed).
    let orphans = app.take_orphan_blobs();
    if let Some(server) = app.blob_server.as_ref() {
        for task_id in &reaped {
            server
                .evict_content(&ContentId::new(task_id.as_str()))
                .await;
        }
        for group in &orphans {
            server.evict_content(group).await;
        }
    }
    // Logged after the eviction, so a reader of this line knows the blobs are gone.
    for task_id in &reaped {
        tracing::info!(target: "agent_gossip::a2a", %task_id, "task reaped");
    }
}

/// The notices for each task that its worker ended more than `wait` ago, with a result that has not
/// arrived. The end can overtake its result, and no beat follows an end, so a time limit stands for
/// the beat. A canceled task wants no result.
fn results_missing_after_end(
    tasks: &mut HashMap<TaskId, TaskRecord>,
    now: Instant,
    wait: Duration,
) -> Vec<GapNotice> {
    let due: Vec<TaskId> = in_opening_order(tasks)
        .into_iter()
        .filter(|(_, rec)| {
            rec.wants_result_after_end() && now.duration_since(rec.last_activity) >= wait
        })
        .map(|(task_id, _)| task_id.clone())
        .collect();
    due.iter()
        .filter_map(|task_id| {
            let gap = tasks.get_mut(task_id)?.seqs.tell_results()?;
            missing_result_notice(tasks, task_id, gap)
        })
        .collect()
}

/// The registry part of a tick: the legs that have their verdict enter the records, then the sweep
/// passes over each task that nothing holds.
pub(crate) fn sweep_tasks(
    app: &mut A2aApp,
    now: Instant,
    timeout: Duration,
) -> (Vec<(TaskId, AuthorKey)>, Vec<TaskId>) {
    app.drain_delivered_legs();
    let held = app.held_from_sweep();
    sweep_registry(&mut app.tasks, &mut app.closed_tasks, now, (timeout, &held))
}

/// The registry half of [`tick_task_sweep`]: cancel what has gone idle, then
/// drop terminal records past the dedup window. Returns the cancelled tasks
/// (with the peer each must be told about) and the ids that were reaped.
///
/// Split out from the IO so the ordering rule it encodes is testable: a record
/// cancelled *in this pass* must survive it. Both passes read one `now`, and
/// the GC's own justification — a terminal record older than the timeout is
/// past the dedup window, so no further leg for it can arrive — is only true
/// for a record that has actually *been* terminal that long. Cancelling
/// restamps `last_activity`, which is what starts that clock; without it the
/// GC matched every task the expiry pass had just cancelled, and the freeze
/// window was zero. A task could then reach `canceled`, fire `task_timeout`,
/// and be minted live again by the next `GetTask` — while the worker's own
/// `a2a artifact` for it failed as an unknown task instead of surfacing the
/// cancel.
pub(crate) fn sweep_registry(
    tasks: &mut HashMap<TaskId, TaskRecord>,
    closed: &mut ClosedTasks,
    now: Instant,
    (timeout, held): (Duration, &HashSet<TaskId>),
) -> (Vec<(TaskId, AuthorKey)>, Vec<TaskId>) {
    let mut expired = Vec::new();
    for (task_id, rec) in in_opening_order(tasks) {
        let peer_silent = now.duration_since(rec.last_peer_activity) > timeout;
        if !rec.phase.is_ended() && !held.contains(task_id) && peer_silent {
            rec.close(TaskEnd::Canceled, now);
            expired.push((task_id.clone(), rec.peer_key));
        }
    }

    // GC: drop terminal records past the dedup window so the registry stays
    // bounded over a long-lived daemon-side task churn (the analogue of the
    // heartbeat sweep pruning `quiet_since`).
    let mut reaped = Vec::new();
    for (task_id, rec) in in_opening_order(tasks) {
        if let TaskPhase::Ended(end) = rec.phase
            && now.duration_since(rec.last_activity) > timeout
        {
            closed.insert(
                task_id.clone(),
                ClosedTask {
                    peer_key: rec.peer_key,
                    peer: rec.peer.clone(),
                    role: rec.role,
                    end,
                    seq: rec.seqs.applied(),
                    owed: rec.owed_end(),
                },
            );
            reaped.push(task_id.clone());
        }
    }
    for task_id in &reaped {
        tasks.remove(task_id);
    }
    (expired, reaped)
}

/// The tasks in the order they opened. The order of the map is random per process, so what one
/// tick raises for several tasks would come out in another order in each run.
fn in_opening_order(tasks: &mut HashMap<TaskId, TaskRecord>) -> Vec<(&TaskId, &mut TaskRecord)> {
    let mut rows: Vec<(&TaskId, &mut TaskRecord)> = tasks.iter_mut().collect();
    rows.sort_by(|(left_id, left), (right_id, right)| {
        let opened = left.opened.cmp(&right.opened);
        opened.then_with(|| left_id.as_str().cmp(right_id.as_str()))
    });
    rows
}

/// Terminally cancel every non-terminal task whose counterparty broadcast a
/// graceful `Left` — its next leg can never arrive, so waiting out the idle
/// debounce only delays the inevitable. No wire broadcast, unlike the sweep's
/// eviction: task records are strictly per-pair (third-party relays never
/// insert), and the only other holder just left. Freezing the record also
/// stops [`tick_task_keepalive`] (`should_keepalive` gates on non-terminal),
/// and the frozen record ages into [`tick_task_sweep`]'s GC as usual.
///
/// An approved task stays: the worker ends it by its own word, which can come behind the `Left`.
/// The set differs from the one of the sweep: after a `Left` no approval call is parked.
pub(crate) fn fail_tasks_for_departed_peer(
    tasks: &mut HashMap<TaskId, TaskRecord>,
    (peer_key, ending): (&AuthorKey, &HashSet<TaskId>),
    out: &emission::Output,
) {
    let now = app_clock::now();
    for (task_id, rec) in in_opening_order(tasks) {
        let outlives_the_left = ending.contains(task_id) || rec.phase == TaskPhase::Approved;
        if rec.peer_key == *peer_key && !rec.phase.is_ended() && !outlives_the_left {
            rec.cancel_without_leg(now);
            out.task_timeout(task_id, emission::TaskGoneReason::PeerLeft);
            tracing::debug!(%task_id, peer = %peer_key, "task canceled (peer left)");
        }
    }
}

/// Emit a beat (keepalive) status for every live task we have gone quiet on
/// past the keepalive cadence. The task analogue of the engine's own lifecycle
/// keepalive tick. See [`TaskRecord::should_keepalive`].
pub(crate) async fn tick_task_keepalive(
    state: &mut EventLoopState,
    app: &mut A2aApp,
    context: &HandlerCtx<'_>,
) {
    /// `(task_id, peer, state, what the beat adds)` for one keepalive-due task.
    type KeepaliveDue = (TaskId, AuthorKey, TaskState, BeatExtras);

    let now = app_clock::now();
    let cadence = Duration::from_secs(task_keepalive_secs());
    let mut quiet = in_opening_order(&mut app.tasks);
    quiet.retain(|(_, rec)| rec.should_keepalive(now, cadence));
    let due: Vec<KeepaliveDue> = quiet
        .into_iter()
        .map(|(task_id, rec)| {
            let extras = rec.beat_extras(now);
            (task_id.clone(), rec.peer_key, rec.state(), extras)
        })
        .collect();

    for (task_id, peer_key, task_state, extras) in due {
        let update = status_update_params::status_update(
            context.mesh,
            status_update_params::StatusUpdateParams::new(&task_id, task_state)
                .with_metadata(status_update_params::beat_metadata_with_extras(extras)),
        );
        let sent = broadcast_status(state, context, &peer_key, &update).await;
        if sent && let Some(rec) = app.tasks.get_mut(&task_id) {
            let sent_at = app_clock::now();
            rec.last_activity = sent_at;
            rec.last_sent = sent_at;
        }
    }
}

/// Build, sign, and fire-and-forget a daemon-originated status frame (the
/// keepalive beat and the timeout cancel). A serialize error is swallowed
/// like any other plumbing broadcast — the payloads are small literals.
/// Returns whether the send started, so a beat that could not start is not
/// counted as sent and retries on the next tick instead of a full cadence
/// later. A send that starts and then fails costs one cadence.
async fn broadcast_status(
    state: &EventLoopState,
    context: &HandlerCtx<'_>,
    peer_key: &AuthorKey,
    update: &super::TaskStatusUpdate,
) -> bool {
    let Ok(body) = status_update_params::payload_body(update) else {
        return false;
    };
    // Directed status frames are sealed to the peer like every other directed
    // frame (the receive path always unseals a directed body). If the peer's key
    // isn't known yet, skip this beat/cancel — it is fire-and-forget plumbing and
    // a later one retries.
    let Ok(body) = broadcast_params::seal_directed(state, peer_key, &body) else {
        return false;
    };
    let kind = MessageKind::App {
        tag: wire::app_tag(wire::STATUS),
        to: Some(*peer_key),
        corr: None,
    };
    let message =
        Message::new_frame(context.mesh, context.author, kind, body).sign(state.identity());
    let Ok(bytes) = message.serialize() else {
        return false;
    };
    // Through `deliver`, not `sender.broadcast`: the frame is directed, so
    // it takes unicast to `peer` like every other directed frame. Straight
    // onto gossip it would flood `author`/`to` in the clear on a timer, and
    // every bystander would run `lifecycle::observe` on a beat meant for
    // one peer — waking a parked bell off someone else's task. In the
    // background because this runs from `on_tick`, inline on the event loop:
    // a cold `deliver` dials there and stops the whole node for the dial and
    // path-select budgets, once per due task.
    habilis_network::ops::deliver_in_background(&message, bytes, state, context.sender).await
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{LazyLock, Mutex};
    use std::time::{Duration, Instant};

    use habilis_network::protocol::messages::Authored;
    use habilis_network::protocol::{
        AuthorKey, Identity, Message, MessageKind, Nickname, UnixSecs,
    };

    use super::{
        IngestLegParams, LegInfo, LegKind, Reach, Review, TaskRecord, TaskRole, TaskState,
        Unanswered, apply,
    };
    use crate::a2a::result_chain::ResultGap;
    use crate::a2a::seq_ledger::SeqLedger;
    use crate::a2a::status_update_params::Progress;
    use crate::a2a::task_phase::{TaskEnd, TaskPhase, WorkWait};
    use crate::a2a::tuning::{TASK_STATUS_TEXT_MAX_CHARS, TASK_UNANSWERED_TEXT_MAX_CHARS};
    use crate::a2a::{
        TaskId, Waiting, extensions, rpc_error, status_update_params, task_record, tuning, wire,
    };
    use crate::output_event::LegNews;

    fn tid() -> TaskId {
        TaskId::from("550e8400-e29b-41d4-a716-446655440000")
    }

    /// The identity of the test peer called `name`. A name is a label: the identity is the peer.
    fn identity_of(name: &str) -> &'static Identity {
        static IDENTITIES: LazyLock<Mutex<HashMap<String, &'static Identity>>> =
            LazyLock::new(|| Mutex::new(HashMap::new()));
        let mut identities = IDENTITIES
            .lock()
            .expect("a panic in another test poisons this table, and that test fails first");
        identities
            .entry(name.to_owned())
            .or_insert_with(|| Box::leak(Box::new(Identity::generate())))
    }

    fn peer_key(name: &str) -> AuthorKey {
        identity_of(name).author_key()
    }

    /// `frame` as the receiver of the peer called `name` sees it: signed by that peer.
    fn authored_by(name: &str, frame: &Message) -> Authored {
        frame.clone().sign(identity_of(name)).authored()
    }

    /// Every live task is beaten once quiet past the cadence — on either side,
    /// whoever holds the ball, however long the agent has been silent, so an
    /// accept question, a review, or a long build does not lose the task.
    #[test]
    fn keepalive_covers_every_live_task_past_the_cadence() {
        let cadence = Duration::from_secs(30);
        let now = Instant::now();
        let quiet = now
            .checked_sub(2 * cadence)
            .expect("the test instant is far from the clock origin");

        // I initiated it and the worker holds the ball.
        let mut tasks = HashMap::new();
        open_as_initiator(&mut tasks, quiet);
        let rec = tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier");
        assert_eq!(
            rec.phase.ball(),
            TaskRole::Receiver,
            "the ball passes to the receiver"
        );
        assert!(
            rec.should_keepalive(now, cadence),
            "the side without the ball beats too"
        );

        // Silent for an hour: still beaten.
        let hour_ago = now
            .checked_sub(Duration::from_hours(1))
            .expect("the test instant is far from the clock origin");
        rec.last_sent = hour_ago;
        assert!(
            rec.should_keepalive(now, cadence),
            "a silent agent does not stop the beat"
        );

        // Within the cadence ⇒ not due yet.
        rec.last_sent = now;
        assert!(
            !rec.should_keepalive(now, cadence),
            "a finished task is not kept alive"
        );

        // A terminal task is never beaten.
        rec.last_sent = quiet;
        rec.phase = TaskPhase::of_state(TaskState::Canceled);
        assert!(
            !rec.should_keepalive(now, cadence),
            "a stalled task is not kept alive"
        );
    }

    /// The peer's beat must not stand in for ours. The cadence once read the
    /// clock that inbound legs refresh too, so whichever side beat first kept
    /// the other side quiet, and that side's peer then reaped the task.
    #[test]
    fn a_peer_beat_does_not_suppress_our_beat() {
        let cadence = Duration::from_secs(30);
        let now = Instant::now();
        let mut tasks = HashMap::new();
        open_as_initiator(
            &mut tasks,
            now.checked_sub(2 * cadence)
                .expect("the test instant is far from the clock origin"),
        );
        apply(&mut tasks, &leg(LegKind::Beat, false), now);
        assert!(
            tasks[&tid()].should_keepalive(now, cadence),
            "a working task is kept alive at the cadence"
        );
    }

    /// A task no agent has touched for the silence cap stops being beaten, so
    /// the peer reaps it. Without the cap, a task forgotten after a `/clear`
    /// was beaten for as long as both daemons ran, and 64 of them filled the
    /// per-peer quota.
    #[test]
    fn a_forgotten_task_stops_beating_after_the_silence_cap() {
        let cadence = Duration::from_secs(30);
        let now = Instant::now();
        let day_ago = now
            .checked_sub(Duration::from_hours(25))
            .expect("the test instant is far from the clock origin");
        let mut tasks = HashMap::new();
        open_as_initiator(&mut tasks, day_ago);
        // Only the daemons have spoken since: the peer's beat, and ours.
        apply(&mut tasks, &leg(LegKind::Beat, false), now);
        tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier")
            .last_sent = day_ago;
        assert!(
            !tasks[&tid()].should_keepalive(now, cadence),
            "a quiet task past the cadence is not kept alive"
        );
    }

    /// The silence cap still ends a task that nobody has touched for a day.
    #[test]
    fn a_task_left_alone_past_the_silence_cap_is_reaped() {
        let timeout = Duration::from_mins(2);
        let now = Instant::now();
        let day_ago = now
            .checked_sub(Duration::from_hours(25))
            .expect("the test instant is far from the clock origin");
        let mut tasks = HashMap::new();
        apply(&mut tasks, &leg(LegKind::Offer, false), day_ago);

        let (expired, _) =
            super::sweep_registry(&mut tasks, &mut closed(), now, (timeout, &HashSet::new()));
        assert_eq!(expired.len(), 1, "the one expired task is reported");
    }

    /// A beat is only evidence while it is fresh. The engine dedups by a
    /// bounded count, not by age, so a relay that re-injects an old beat after
    /// the peer died must not keep the task alive.
    #[test]
    fn a_stale_beat_does_not_refresh_the_peer_clock() {
        use habilis_network::protocol::{AppFrameParams, MeshId, Message, MessageBody};

        let mesh = MeshId::from("test");
        let now = Instant::now();
        let mut tasks = HashMap::new();
        open_as_initiator(&mut tasks, now);
        let peer_clock = tasks[&tid()].last_peer_activity;

        let payload = status_update_params::status_update(
            &mesh,
            status_update_params::StatusUpdateParams::new(&tid(), TaskState::Working)
                .with_metadata(status_update_params::beat_metadata(None)),
        );
        let mut beat = Message::new_app(
            &mesh,
            &Nickname::from("calm-otter"),
            AppFrameParams::new(
                wire::app_tag(wire::STATUS),
                Some(peer_key("worker-bot")),
                None,
                MessageBody::try_new(
                    &serde_json::to_string(&payload).expect("a test value serializes to JSON"),
                )
                .expect("a test value serializes to JSON"),
            ),
        );
        beat.timestamp = beat.timestamp - Duration::from_hours(1);

        let later = now
            .checked_add(Duration::from_mins(1))
            .expect("the test instant cannot overflow");
        super::ingest(
            &mut tasks,
            IngestLegParams {
                frame: &authored_by("calm-otter", &beat),
                task_id: &tid(),
                mine: false,
                now: later,
            },
        );
        assert_eq!(
            tasks[&tid()].last_peer_activity,
            peer_clock,
            "a stale beat is a replayed frame, so it must not make the peer look alive again"
        );
    }

    fn closed() -> super::ClosedTasks {
        super::ClosedTasks::new(8)
    }

    /// An inbound status frame for `tid()`; a beat when `beat` is true.
    fn status_leg(beat: bool) -> Message {
        status_frame(
            TaskState::Working,
            beat.then(|| status_update_params::beat_metadata(None)),
        )
    }

    /// The seq of the next test leg. A leg built after another carries a higher one, as the legs
    /// of one worker do, and a test that wants another order names the seq itself.
    fn next_test_seq() -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    /// A text of the worker that the cap did not cut.
    fn capped(text: &str) -> status_update_params::CappedText {
        status_update_params::CappedText {
            text: text.to_owned(),
            truncated: false,
        }
    }

    /// What the worker's task says when it is in `state` after `seq` legs, with nothing else set.
    fn snapshot_at(state: TaskState, seq: u64) -> super::Snapshot {
        super::Snapshot {
            state,
            seq: Some(seq),
            progress: None,
            text: None,
            waiting: Waiting::Nobody,
            review: false,
            last_result: None,
        }
    }

    /// `metadata` with the next test seq on it, unless it is a beat, which takes none, or it
    /// names a seq already.
    fn stamped(metadata: Option<serde_json::Value>) -> serde_json::Value {
        let mut metadata = metadata.unwrap_or_else(|| serde_json::json!({}));
        if metadata.get("mesh:beat").is_none() && metadata.get("mesh:seq").is_none() {
            metadata["mesh:seq"] = next_test_seq().into();
        }
        metadata
    }

    /// An inbound status frame for `tid()` in `state`, carrying `metadata` and the next seq.
    fn status_frame(state: TaskState, metadata: Option<serde_json::Value>) -> Message {
        raw_status_frame(state, Some(stamped(metadata)))
    }

    /// An inbound status frame for `tid()` in `state` with exactly `metadata`: no seq is added.
    fn raw_status_frame(state: TaskState, metadata: Option<serde_json::Value>) -> Message {
        use habilis_network::protocol::{AppFrameParams, MeshId, Message, MessageBody};

        let mesh = MeshId::from("test");
        let payload = status_update_params::status_update(
            &mesh,
            status_update_params::StatusUpdateParams {
                task_id: &tid(),
                state,
                note: None,
                metadata,
            },
        );
        Message::new_app(
            &mesh,
            &Nickname::from("calm-otter"),
            AppFrameParams::new(
                wire::app_tag(wire::STATUS),
                Some(peer_key("worker-bot")),
                None,
                MessageBody::try_new(
                    &serde_json::to_string(&payload).expect("a test value serializes to JSON"),
                )
                .expect("a test value serializes to JSON"),
            ),
        )
    }

    /// A task we opened (initiator) whose worker reported `working`.
    fn working_task_we_opened(now: Instant) -> HashMap<TaskId, TaskRecord> {
        let mut tasks = HashMap::new();
        open_as_initiator(&mut tasks, now);
        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::Working), false),
            now,
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "the task is working after the leg"
        );
        tasks
    }

    /// The check-in interval of the tests, X.
    const CHECKIN: Duration = Duration::from_mins(5);
    const JUST_BEFORE_X: Duration = Duration::from_secs(299);
    const JUST_BEFORE_TWO_X: Duration = Duration::from_secs(599);

    /// A check-in leg from the worker: the note, a percentage, and whom it waits on.
    fn checkin_leg(text: &str, percent: &str, waiting: Waiting) -> Message {
        checkin_leg_between(("calm-otter", "worker-bot"), text, percent, waiting)
    }

    /// A check-in leg from `author` to `to`, as [`checkin_leg`] builds one.
    fn checkin_leg_between(
        (author, to): (&str, &str),
        text: &str,
        percent: &str,
        waiting: Waiting,
    ) -> Message {
        use habilis_network::protocol::{AppFrameParams, MeshId, MessageBody};

        let mesh = MeshId::from("test");
        let progress: Progress = percent.parse().expect("the test passes a valid percentage");
        let payload = status_update_params::status_update(
            &mesh,
            status_update_params::StatusUpdateParams {
                task_id: &tid(),
                state: TaskState::Working,
                note: Some(text),
                metadata: Some(status_update_params::status_metadata(
                    waiting,
                    Some(progress),
                    next_test_seq(),
                )),
            },
        );
        Message::new_app(
            &mesh,
            &Nickname::from(author),
            AppFrameParams::new(
                wire::app_tag(wire::STATUS),
                Some(peer_key(to)),
                None,
                MessageBody::try_new(
                    &serde_json::to_string(&payload).expect("a test value serializes to JSON"),
                )
                .expect("a test value serializes to JSON"),
            ),
        )
    }

    /// A worker's record of a task it serves: offered by the peer at `at`.
    fn task_we_serve(at: Instant) -> HashMap<TaskId, TaskRecord> {
        let mut tasks = HashMap::new();
        apply(&mut tasks, &leg(LegKind::Offer, false), at);
        tasks
    }

    fn progress_of(percent: u8) -> Progress {
        Progress::try_from(percent).expect("the test passes a percentage")
    }

    fn later(at: Instant, by: Duration) -> Instant {
        at.checked_add(by)
            .expect("the test instant cannot overflow")
    }

    /// The reminder is due X after the last activity, then every X.
    #[test]
    fn the_reminder_fires_at_x_and_then_every_x() {
        let start = Instant::now();
        let mut tasks = task_we_serve(start);
        let due = |registry: &mut HashMap<TaskId, TaskRecord>, after: Duration| {
            super::due_checkins(registry, CHECKIN, later(start, after))
                .1
                .len()
        };
        assert_eq!(due(&mut tasks, JUST_BEFORE_X), 0, "nothing is due before X");
        assert_eq!(
            due(&mut tasks, CHECKIN),
            1,
            "X after the last activity the worker owes a check-in"
        );
        assert_eq!(
            due(&mut tasks, CHECKIN + Duration::from_secs(1)),
            0,
            "one reminder per interval"
        );
        assert_eq!(due(&mut tasks, CHECKIN * 2), 1, "then again every X");
    }

    /// The alarm is due 2·X after the last activity, then every X.
    #[test]
    fn the_alarm_fires_at_two_x_and_then_every_x() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        let overdue = |registry: &mut HashMap<TaskId, TaskRecord>, after: Duration| {
            super::due_checkins(registry, CHECKIN, later(start, after))
                .0
                .len()
        };
        assert_eq!(
            overdue(&mut tasks, CHECKIN),
            0,
            "X is a reminder, not an alarm"
        );
        assert_eq!(
            overdue(&mut tasks, JUST_BEFORE_TWO_X),
            0,
            "nothing is overdue before 2·X"
        );
        assert_eq!(
            overdue(&mut tasks, CHECKIN * 2),
            1,
            "the alarm is due at 2·X"
        );
        assert_eq!(
            overdue(&mut tasks, CHECKIN * 2 + Duration::from_secs(1)),
            0,
            "one alarm per interval"
        );
        assert_eq!(overdue(&mut tasks, CHECKIN * 3), 1, "then again every X");
    }

    /// A beat carries the worker's check-in age for the alarm line, and proves only that the
    /// daemon lives.
    #[test]
    fn a_beat_with_a_check_in_age_does_not_restart_the_clock() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        let beat = status_frame(
            TaskState::Working,
            Some(status_update_params::beat_metadata_with_extras(
                status_update_params::BeatExtras {
                    checkin_age_secs: Some(30),
                    ..Default::default()
                },
            )),
        );
        ingest_inbound(&mut tasks, &beat);
        assert_eq!(
            tasks[&tid()].last_skill_activity,
            start,
            "a beat proves the daemon lives, not the agent"
        );
    }

    /// The smaller of the two ages counts, so one lost silent check-in raises no alarm.
    #[test]
    fn the_smaller_age_wins() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        let at = later(start, CHECKIN * 3);
        tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier")
            .peer_beat = Some(super::PeerBeat {
            checkin_age_secs: Some(10),
            at,
            sent_at: UnixSecs::now(),
        });
        assert!(
            super::due_checkins(&mut tasks, CHECKIN, at).0.is_empty(),
            "the worker says it checked in 10 s ago, though we saw nothing for 3·X"
        );
        let much_later = later(at, CHECKIN * 2);
        assert_eq!(
            super::due_checkins(&mut tasks, CHECKIN, much_later).0.len(),
            1,
            "the age in the beat grows with the time since it arrived"
        );
    }

    /// The clock runs only while the worker holds the ball, and a follow-up restarts it.
    #[test]
    fn the_clock_pauses_with_the_ball_on_the_sender_and_restarts_on_a_follow_up() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::InputRequired), false),
            start,
        );
        let waiting = later(start, CHECKIN * 10);
        assert!(
            super::due_checkins(&mut tasks, CHECKIN, waiting)
                .0
                .is_empty(),
            "a question waiting on the sender is no silence of the worker"
        );
        apply(&mut tasks, &leg(LegKind::Text, true), waiting);
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "the answer resumes it"
        );
        assert!(
            super::due_checkins(&mut tasks, CHECKIN, later(waiting, JUST_BEFORE_TWO_X))
                .0
                .is_empty(),
            "the follow-up restarted the clock"
        );
        assert_eq!(
            super::due_checkins(&mut tasks, CHECKIN, later(waiting, CHECKIN * 2))
                .0
                .len(),
            1,
            "2·X after the follow-up the worker is overdue"
        );
    }

    /// A park stops the initiator's alarm: the worker owes nothing until the initiator's next
    /// leg. The check-in that parks is news of a park once, a check-in that restates it is not,
    /// and the initiator's follow-up ends the park and restarts the clock.
    #[test]
    fn a_park_stops_the_alarm_until_the_initiators_next_leg() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        assert_eq!(
            receive(
                &mut tasks,
                &checkin_leg("standing by", "10", Waiting::Initiator)
            )
            .leg_news,
            LegNews::Parked,
            "the check-in that parks the task is news of a park"
        );
        assert_eq!(
            receive(
                &mut tasks,
                &checkin_leg("still standing by", "10", Waiting::Initiator)
            )
            .leg_news,
            LegNews::Quiet,
            "a check-in that restates the park is no news"
        );
        let parked = later(start, CHECKIN * 10);
        assert!(
            super::due_checkins(&mut tasks, CHECKIN, parked)
                .0
                .is_empty(),
            "a parked task raises no alarm"
        );
        apply(&mut tasks, &leg(LegKind::Text, true), parked);
        assert_eq!(
            tasks[&tid()].phase.waiting(),
            Waiting::Nobody,
            "the initiator's leg ends the park"
        );
        assert_eq!(
            super::due_checkins(&mut tasks, CHECKIN, later(parked, CHECKIN * 2))
                .0
                .len(),
            1,
            "2·X after the follow-up the worker is overdue again"
        );
    }

    /// A park stops the worker's reminder too, and the initiator's next leg puts the worker back
    /// on the clock. The park goes through the worker's own leg, the path that its daemon runs.
    #[test]
    fn a_park_stops_the_reminder_until_the_initiators_next_leg() {
        let start = Instant::now();
        let mut tasks = task_we_serve(start);
        // The worker parks through its own check-in, as its daemon takes in the leg it sent.
        let own = checkin_leg_between(
            ("worker-bot", "calm-otter"),
            "standing by",
            "0",
            Waiting::Initiator,
        );
        super::ingest(
            &mut tasks,
            IngestLegParams {
                frame: &authored_by("worker-bot", &own),
                task_id: &tid(),
                mine: true,
                now: start,
            },
        );
        assert_eq!(
            tasks[&tid()].phase.waiting(),
            Waiting::Initiator,
            "the worker's own check-in parks its record"
        );
        let parked = later(start, CHECKIN * 10);
        assert!(
            super::due_checkins(&mut tasks, CHECKIN, parked)
                .1
                .is_empty(),
            "a parked worker owes no check-in"
        );
        apply(&mut tasks, &leg(LegKind::Text, false), parked);
        assert_eq!(
            tasks[&tid()].phase.waiting(),
            Waiting::Nobody,
            "the initiator's leg ends the park"
        );
        assert_eq!(
            super::due_checkins(&mut tasks, CHECKIN, later(parked, CHECKIN))
                .1
                .len(),
            1,
            "X after the initiator's leg the worker owes a check-in again"
        );
    }

    /// An approval hands the task back to the worker, whose daemon completes it: the `completed`
    /// that follows is the end the initiator asked for. An approval that is lost leaves the task
    /// working with the clock running, so it raises the alarm and is no silent hang.
    #[test]
    fn an_approved_end_is_expected_and_a_lost_approval_raises_the_alarm() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        if let Some(rec) = tasks.get_mut(&tid()) {
            rec.phase = TaskPhase::InReview;
        }
        super::note_follow_up_sent(&mut tasks, &tid(), &peer_key("calm-otter"), (2, start));
        super::note_approval_sent(&mut tasks, &tid());
        assert_eq!(
            (tasks[&tid()].state(), tasks[&tid()].phase.review()),
            (TaskState::Working, Review::Approved),
            "the approval hands the task back to the worker and is remembered"
        );
        assert_eq!(
            super::due_checkins(&mut tasks, CHECKIN, later(start, CHECKIN * 2))
                .0
                .len(),
            1,
            "an approval with no end after it is overdue at 2·X"
        );
        let end = status_frame(
            TaskState::Completed,
            Some(serde_json::json!({ "mesh:seq": next_test_seq() })),
        );
        assert_eq!(
            receive(&mut tasks, &end).leg_news,
            LegNews::Expected,
            "the end after the approval is the one this node asked for"
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Completed,
            "the end closes it"
        );
    }

    /// A follow-up after an approval asks for changes: the end that comes after it is news again,
    /// not the one the approval asked for.
    #[test]
    fn a_follow_up_after_an_approval_makes_the_end_news_again() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        if let Some(rec) = tasks.get_mut(&tid()) {
            rec.phase = TaskPhase::InReview;
        }
        super::note_follow_up_sent(&mut tasks, &tid(), &peer_key("calm-otter"), (2, start));
        super::note_approval_sent(&mut tasks, &tid());
        super::note_follow_up_sent(&mut tasks, &tid(), &peer_key("calm-otter"), (3, start));
        assert_eq!(
            tasks[&tid()].phase,
            TaskPhase::Working(WorkWait::Free),
            "the change request hands the task back to the worker"
        );
        let end = status_frame(
            TaskState::Completed,
            Some(serde_json::json!({ "mesh:seq": next_test_seq() })),
        );
        assert_ne!(
            receive(&mut tasks, &end).leg_news,
            LegNews::Expected,
            "the end answers the change request, and its agent hears it"
        );
    }

    /// The answer to an approval shows the task completed: that is the end the approval asked for,
    /// not a lost one, so its notice is marked approved, to end the row with no wake. The same end
    /// without an approval is a lost leg, and its agent must hear it.
    #[test]
    fn an_approved_end_in_the_answer_is_a_quiet_gap_and_an_unapproved_one_wakes() {
        let start = Instant::now();
        let reconcile = |review: Review| {
            let mut tasks = working_task_we_opened(start);
            if let Some(rec) = tasks.get_mut(&tid())
                && review == Review::Approved
            {
                rec.phase = TaskPhase::Approved;
            }
            let gap = super::reconcile_initiator(
                &mut tasks,
                super::ReconcileParams {
                    task_id: &tid(),
                    peer_key: &peer_key("calm-otter"),
                    snapshot: snapshot_at(TaskState::Completed, 9),
                    now: start,
                    answers_latest: false,
                },
            );
            (gap.map(|notice| notice.approved), tasks[&tid()].state())
        };
        assert_eq!(
            reconcile(Review::Approved),
            (Some(true), TaskState::Completed),
            "the approving call reads the end it asked for: a notice that ends the row, marked approved"
        );
        assert_eq!(
            reconcile(Review::Clear),
            (Some(false), TaskState::Completed),
            "an end nobody asked for is news that a leg was lost"
        );
    }

    /// A follow-up of this node that crossed the worker's result: the worker took the follow-up
    /// after the result and works again, with no new leg, so the seq alone cannot tell. The answer
    /// to the follow-up is this node's latest leg and settles it; an older answer does not.
    #[test]
    fn the_answer_to_the_latest_follow_up_settles_a_phase_that_crossed_it() {
        let start = Instant::now();
        // (the record's phase, the snapshot's wait, whether it answers the latest leg, the phase
        // after): only a move to working is the worker's word on this node's message, and this
        // node's approval is its own.
        for (before, waiting, answers_latest, after) in [
            (
                TaskPhase::InReview,
                Waiting::Nobody,
                true,
                TaskPhase::Working(WorkWait::Free),
            ),
            (
                TaskPhase::InReview,
                Waiting::Nobody,
                false,
                TaskPhase::InReview,
            ),
            (
                TaskPhase::Approved,
                Waiting::Nobody,
                true,
                TaskPhase::Approved,
            ),
            (
                TaskPhase::InReview,
                Waiting::Initiator,
                true,
                TaskPhase::InReview,
            ),
        ] {
            let mut tasks = working_task_we_opened(start);
            if let Some(rec) = tasks.get_mut(&tid()) {
                rec.phase = before;
                rec.seqs = SeqLedger::at((0, 0), 4);
            }
            let notice = super::reconcile_initiator(
                &mut tasks,
                super::ReconcileParams {
                    task_id: &tid(),
                    peer_key: &peer_key("calm-otter"),
                    snapshot: super::Snapshot {
                        waiting,
                        ..snapshot_at(TaskState::Working, 4)
                    },
                    now: start,
                    answers_latest,
                },
            );
            assert!(notice.is_none(), "no leg of the worker was lost");
            assert_eq!(
                tasks[&tid()].phase,
                after,
                "only the worker's move to working settles it ({before:?}, {waiting:?}, {answers_latest})"
            );
        }
    }

    /// A park that only a reply showed stops this node's alarm by the worker's word, so it is
    /// heard once, as a park leg would be, and says that nothing is owed.
    #[test]
    fn a_park_that_only_a_reply_showed_raises_one_notice() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        let peer_seq = tasks[&tid()].seqs.taken_in();
        let parked = super::Snapshot {
            waiting: Waiting::Initiator,
            ..snapshot_at(TaskState::Working, peer_seq + 1)
        };
        let notice = super::reconcile_initiator(
            &mut tasks,
            super::ReconcileParams {
                task_id: &tid(),
                peer_key: &peer_key("calm-otter"),
                snapshot: parked,
                now: start,
                answers_latest: false,
            },
        );
        assert_eq!(
            tasks[&tid()].phase,
            TaskPhase::Parked,
            "the park is taken in"
        );
        assert_eq!(
            notice.map(|notice| notice.waiting),
            Some(Waiting::Initiator),
            "and heard once, as a park"
        );
    }

    /// A snapshot whose state, review and wait name no phase is not taken in: the record and the
    /// seq stay, so the legs that follow are still news, and the reply still shows the worker alive.
    #[test]
    fn a_snapshot_that_names_no_phase_is_not_taken_in() {
        let start = Instant::now();
        let later = start + Duration::from_secs(5);
        for (state, review, waiting) in [
            (TaskState::Working, true, Waiting::Nobody),
            (TaskState::InputRequired, false, Waiting::User),
            (TaskState::AuthRequired, false, Waiting::Nobody),
            (TaskState::Unspecified, false, Waiting::Nobody),
        ] {
            let mut tasks = working_task_we_opened(start);
            let peer_seq = tasks[&tid()].seqs.taken_in();
            let notice = super::reconcile_initiator(
                &mut tasks,
                super::ReconcileParams {
                    task_id: &tid(),
                    peer_key: &peer_key("calm-otter"),
                    snapshot: super::Snapshot {
                        waiting,
                        review,
                        ..snapshot_at(state, 9)
                    },
                    now: later,
                    answers_latest: false,
                },
            );
            let rec = &tasks[&tid()];
            assert!(notice.is_none(), "{state:?} {review} {waiting:?}");
            assert_eq!(
                (rec.phase, rec.seqs.taken_in()),
                (TaskPhase::Working(WorkWait::Free), peer_seq),
                "the record and its seq stay: {state:?} {review} {waiting:?}"
            );
            assert_eq!(
                rec.last_peer_activity, later,
                "the reply shows the worker alive"
            );
        }
    }

    /// No leg leads back to an offer, so a snapshot that names one is refused whole once the task
    /// has started: the phase and the seq stay, and the reply still shows the worker alive.
    #[test]
    fn a_snapshot_takes_no_started_task_back_to_its_offer() {
        let start = Instant::now();
        let later = start + Duration::from_secs(5);
        for phase in [
            TaskPhase::Working(WorkWait::Free),
            TaskPhase::Working(WorkWait::OnUser),
            TaskPhase::Parked,
            TaskPhase::Asked,
            TaskPhase::InReview,
            TaskPhase::Approved,
        ] {
            let mut tasks = working_task_we_opened(start);
            let peer_seq = {
                let rec = tasks
                    .get_mut(&tid())
                    .expect("the test inserted this task earlier");
                rec.phase = phase;
                rec.asked_at = Some(start);
                rec.seqs.taken_in()
            };
            let notice = super::reconcile_initiator(
                &mut tasks,
                super::ReconcileParams {
                    task_id: &tid(),
                    peer_key: &peer_key("calm-otter"),
                    snapshot: snapshot_at(TaskState::Submitted, 9),
                    now: later,
                    answers_latest: false,
                },
            );
            let rec = &tasks[&tid()];
            assert_eq!(
                (rec.phase, rec.seqs.taken_in()),
                (phase, peer_seq),
                "the alarm would say that nobody took the task up"
            );
            assert!(notice.is_none(), "a refused snapshot is no news");
            assert_eq!(rec.asked_at, None, "the next beat can ask again");
            assert_eq!(
                rec.last_peer_activity, later,
                "the reply shows the worker alive"
            );
        }
    }

    /// The answer to an approval overtook the end leg. The notice it raised is the one terminal
    /// event: the end leg that comes after, with the same seq, is a replay that the node keeps off
    /// the surface, so the row ends exactly once.
    #[test]
    fn the_end_leg_after_an_approved_answer_is_a_replay() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        if let Some(rec) = tasks.get_mut(&tid()) {
            rec.phase = TaskPhase::Approved;
        }
        let notice = super::reconcile_initiator(
            &mut tasks,
            super::ReconcileParams {
                task_id: &tid(),
                peer_key: &peer_key("calm-otter"),
                snapshot: snapshot_at(TaskState::Completed, 9),
                now: start,
                answers_latest: false,
            },
        );
        assert_eq!(
            notice.map(|notice| (notice.state, notice.approved)),
            Some((TaskState::Completed, true)),
            "the answer ends the row, quietly"
        );
        let end = status_frame(
            TaskState::Completed,
            Some(serde_json::json!({ "mesh:seq": 9 })),
        );
        assert!(
            !receive(&mut tasks, &end).news,
            "the overtaken end leg is a replay, so the row does not end twice"
        );
    }

    /// An approval is only for a task that this node opened: the worker's record takes no mark.
    #[test]
    fn an_approval_is_marked_only_on_the_initiators_open_record() {
        let start = Instant::now();
        let mut tasks = task_we_serve(start);
        super::note_approval_sent(&mut tasks, &tid());
        assert_eq!(
            tasks[&tid()].phase.review(),
            Review::Clear,
            "the worker's record is not the initiator's"
        );
        let mut opened = working_task_we_opened(start);
        apply(
            &mut opened,
            &leg(LegKind::Status(TaskState::Completed), false),
            start,
        );
        super::note_approval_sent(&mut opened, &tid());
        assert_eq!(
            opened[&tid()].phase.review(),
            Review::Clear,
            "a finished task takes no approval"
        );
    }

    /// A check-in resets both timers, so the alarm needs 2·X of silence again.
    #[test]
    fn a_check_in_resets_the_timers() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        assert_eq!(
            super::due_checkins(&mut tasks, CHECKIN, later(start, CHECKIN * 2))
                .0
                .len(),
            1,
            "the alarm fired"
        );
        let checked_in = later(start, CHECKIN * 2 + Duration::from_secs(5));
        super::ingest(
            &mut tasks,
            IngestLegParams {
                frame: &authored_by(
                    "calm-otter",
                    &checkin_leg("built it", "50", Waiting::Nobody),
                ),
                task_id: &tid(),
                mine: false,
                now: checked_in,
            },
        );
        assert!(
            super::due_checkins(&mut tasks, CHECKIN, later(checked_in, CHECKIN))
                .0
                .is_empty(),
            "a fresh check-in clears the alarm"
        );
        assert_eq!(
            super::due_checkins(&mut tasks, CHECKIN, later(checked_in, CHECKIN * 2))
                .0
                .len(),
            1,
            "2·X of silence after it raises the next alarm"
        );
    }

    /// The numbers of the alarms due at `at`.
    fn alarms_at(tasks: &mut HashMap<TaskId, TaskRecord>, at: Instant) -> Vec<u32> {
        super::due_checkins(tasks, CHECKIN, at)
            .0
            .iter()
            .map(|notice| notice.alarm)
            .collect()
    }

    /// The initiator's agent answers each alarm with a follow-up, as it is asked to. The worker
    /// stays silent, so the follow-ups restart the clock but not the count: three alarms ask to
    /// act, the third is the last nudge, and the later ones are only shown. A leg of the worker's
    /// agent starts the count again.
    #[test]
    fn the_alarm_count_survives_the_initiators_follow_ups_and_resets_on_the_workers_leg() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        let mut at = start;
        let mut raised = Vec::new();
        for _ in 0..4 {
            at = later(at, CHECKIN * 2);
            let overdue = super::due_checkins(&mut tasks, CHECKIN, at).0;
            for notice in overdue {
                raised.push((
                    notice.alarm,
                    notice.asks_to_act(),
                    notice.last_nudge(),
                    notice.age_secs,
                ));
            }
            at = later(at, Duration::from_secs(5));
            assert_eq!(
                apply(&mut tasks, &leg(LegKind::Text, true), at),
                Reach::Live,
                "the follow-up is taken in"
            );
        }
        assert_eq!(
            raised,
            [
                (1, true, false, 600),
                (2, true, false, 1205),
                (3, true, true, 1810),
                (4, false, false, 2415)
            ],
            "one alarm per 2·X after each follow-up, the first three asking to act, each stating \
             the whole silence of the worker and not the time since the follow-up"
        );
        assert_eq!(
            alarms_at(&mut tasks, later(at, CHECKIN * 2)),
            [5],
            "a silent worker keeps being shown"
        );
        let checked_in = later(at, CHECKIN * 3);
        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::Working), false),
            checked_in,
        );
        let overdue = super::due_checkins(&mut tasks, CHECKIN, later(checked_in, CHECKIN * 2)).0;
        let restarted: Vec<(u32, u64)> = overdue
            .iter()
            .map(|notice| (notice.alarm, notice.age_secs))
            .collect();
        assert_eq!(
            restarted,
            [(1, 600)],
            "the worker's check-in starts the count and the silence again"
        );
    }

    /// A worker that never picked the task up can still be nudged: the initiator's follow-up on a
    /// submitted task is taken in on both sides and leaves it submitted, and the worker is still
    /// reminded. `tests/task_overdue.rs` proves that the reminder repeats the follow-up.
    #[test]
    fn a_follow_up_on_a_submitted_task_is_taken_in_on_both_sides() {
        let start = Instant::now();
        let mut ours = HashMap::new();
        open_as_initiator(&mut ours, start);
        assert_eq!(
            alarms_at(&mut ours, later(start, CHECKIN * 2)),
            [1],
            "a brief nobody accepted is overdue at 2·X"
        );
        let nudged = later(start, CHECKIN * 2 + Duration::from_secs(5));
        assert_eq!(
            apply(&mut ours, &leg(LegKind::Text, true), nudged),
            Reach::Live,
            "the initiator may send into a task the worker has not accepted"
        );
        assert_eq!(
            ours[&tid()].state(),
            TaskState::Submitted,
            "it is still not picked up"
        );
        let overdue = super::due_checkins(&mut ours, CHECKIN, later(nudged, CHECKIN * 2)).0;
        let raised: Vec<(u32, bool)> = overdue
            .iter()
            .map(|notice| (notice.alarm, notice.not_picked_up))
            .collect();
        assert_eq!(
            raised,
            [(2, true)],
            "the follow-up is no leg of the worker, so the count goes on"
        );

        let mut theirs = task_we_serve(start);
        assert_eq!(
            apply(&mut theirs, &leg(LegKind::Text, false), nudged),
            Reach::Live,
            "the worker takes the follow-up in before it accepts"
        );
        assert_eq!(
            theirs[&tid()].state(),
            TaskState::Submitted,
            "a message accepts nothing"
        );
        let reminders = super::due_checkins(&mut theirs, CHECKIN, later(nudged, CHECKIN)).1;
        assert_eq!(
            reminders.len(),
            1,
            "the worker is still reminded, from the follow-up on"
        );
        assert_eq!(
            theirs[&tid()]
                .beat_extras(later(nudged, CHECKIN))
                .checkin_age_secs,
            Some(905),
            "the worker's beat counts its agent's silence from the brief, through the follow-up"
        );
    }

    /// A relay can deliver a leg again. The replay is told by its id, surfaced or not,
    /// and only the first copy moves the clock.
    #[test]
    fn a_replayed_leg_does_not_move_the_clock_on_the_push_path() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        let frame = checkin_leg("built it", "50", Waiting::Nobody);
        let first = later(start, Duration::from_secs(10));
        let replay = later(start, Duration::from_secs(100));
        for now in [first, replay] {
            super::ingest(
                &mut tasks,
                IngestLegParams {
                    frame: &authored_by("calm-otter", &frame),
                    task_id: &tid(),
                    mine: false,
                    now,
                },
            );
        }
        assert_eq!(
            tasks[&tid()].last_skill_activity,
            first,
            "the replay left the clock where the first copy set it"
        );
    }

    /// The RPC path of a follow-up reads the same sequence.
    #[test]
    fn a_replayed_follow_up_does_not_move_the_clock_on_the_rpc_path() {
        let start = Instant::now();
        let mut tasks = task_we_serve(start);
        let mut moved = Vec::new();
        for after in [10, 100] {
            let now = later(start, Duration::from_secs(after));
            receive_follow_up(&mut tasks, 1, now);
            moved.push(tasks[&tid()].last_skill_activity);
        }
        assert_eq!(
            moved[1], moved[0],
            "the second copy of the follow-up is a replay"
        );
    }

    /// A beat of the worker that repeats `percent` and the seq `seq` of its last leg.
    fn beat_with_progress(percent: u8, seq: u64) -> Message {
        let metadata =
            status_update_params::beat_metadata_with_extras(status_update_params::BeatExtras {
                progress: Some(progress_of(percent)),
                seq: Some(seq),
                ..Default::default()
            });
        status_frame(TaskState::Working, Some(metadata))
    }

    /// A beat of the worker carries the progress of its last check-in. When the beat overtakes
    /// that check-in, the sender shows the progress at once, and the check-in still wakes it
    /// when it arrives, because the beat does not touch what the wake compares against.
    #[test]
    fn a_beat_that_overtakes_its_check_in_does_not_eat_the_wake() {
        let mut tasks = working_task_we_opened(Instant::now());
        receive(&mut tasks, &checkin_leg("started", "10", Waiting::Nobody));
        let beat = beat_with_progress(80, 1_000);
        receive(&mut tasks, &beat);
        assert_eq!(
            tasks[&tid()].shown_progress,
            Some(progress_of(80)),
            "the beat repairs what the sender shows"
        );
        assert_eq!(
            tasks[&tid()].last_progress,
            Some(progress_of(10)),
            "the beat leaves the check-in base alone"
        );
        assert!(
            receive(
                &mut tasks,
                &checkin_leg("nearly there", "80", Waiting::Nobody)
            )
            .leg_news
                == LegNews::QuarterMoved,
            "the check-in that the beat overtook still wakes the sender"
        );
    }

    /// The worker's own record is the authority on its progress, and a beat that a relay
    /// delivers behind a newer one says nothing about it.
    #[test]
    fn only_a_current_beat_on_the_senders_record_sets_the_shown_progress() {
        let sent = UnixSecs::now();
        let beat = |percent: u8, seq: u64, at: UnixSecs| {
            let mut frame = beat_with_progress(percent, seq);
            frame.timestamp = at;
            frame
        };
        let start = Instant::now();
        let mut worker = task_we_serve(start);
        ingest_at(&mut worker, &beat(70, 3, sent), start);
        assert_eq!(
            worker[&tid()].shown_progress,
            None,
            "the worker does not take its progress from the sender's beat"
        );

        let mut sender = working_task_we_opened(start);
        ingest_at(
            &mut sender,
            &beat(60, 4, sent + Duration::from_secs(10)),
            start,
        );
        ingest_at(&mut sender, &beat(20, 3, sent), start);
        assert_eq!(
            sender[&tid()].shown_progress,
            Some(progress_of(60)),
            "a beat sent before the one already taken is not news"
        );
    }

    /// A question that a relay replays after its answer must not park the task again: the sender
    /// would stop the clock and never raise the alarm.
    #[test]
    fn a_replayed_question_does_not_park_a_task_that_was_answered() {
        let start = Instant::now();
        let mut tasks = HashMap::new();
        open_as_initiator(&mut tasks, start);
        receive(&mut tasks, &status_leg(false));
        let question = status_frame(TaskState::InputRequired, None);
        assert!(
            receive(&mut tasks, &question).news,
            "a question seen for the first time is worth surfacing"
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::InputRequired,
            "the worker waits for the answer"
        );
        super::note_follow_up_sent(
            &mut tasks,
            &tid(),
            &peer_key("calm-otter"),
            (2, later(start, Duration::from_secs(10))),
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "the answer resumes it"
        );
        assert!(
            !receive(&mut tasks, &question).news,
            "the second copy of the question is a replay"
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "a replayed question must not park the task again"
        );
    }

    /// A follow-up that a relay replays behind a newer question must not resume a worker that
    /// still waits for the answer to that question.
    #[test]
    fn a_replayed_follow_up_does_not_resume_a_worker_that_asked() {
        let start = Instant::now();
        let mut tasks = task_we_serve(start);
        let message = |registry: &mut HashMap<TaskId, TaskRecord>, seq: u64| {
            receive_follow_up(registry, seq, later(start, Duration::from_secs(10)))
        };
        assert!(
            message(&mut tasks, 1).news,
            "a follow-up seen for the first time is worth surfacing"
        );
        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::InputRequired), true),
            later(start, Duration::from_secs(20)),
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::InputRequired,
            "the worker asked a question"
        );
        assert!(
            !message(&mut tasks, 1).news,
            "the second copy of the follow-up is a replay"
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::InputRequired,
            "a replayed follow-up is not the answer to the question"
        );
    }

    /// A check-in that a slow relay delivers behind the artifact that followed it is dropped
    /// whole: the later leg wins, and the late one neither surfaces nor moves the task.
    #[test]
    fn a_check_in_delayed_behind_its_artifact_is_dropped() {
        let start = Instant::now();
        let mut tasks = HashMap::new();
        open_as_initiator(&mut tasks, start);
        ingest_at(&mut tasks, &seq_leg(Waiting::Nobody, 1), start);
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "the worker accepted"
        );
        ingest_at(&mut tasks, &artifact_leg(3), start);
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::InputRequired,
            "the result parks the task for review"
        );
        assert!(
            tasks[&tid()].phase.review() == Review::Awaiting,
            "the task awaits the review"
        );
        assert!(
            !receive(&mut tasks, &seq_leg(Waiting::Nobody, 2)).news,
            "a check-in sent before the artifact is late, so it stays off the surface"
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::InputRequired,
            "a check-in sent before the artifact cannot end the review"
        );
        assert!(
            tasks[&tid()].phase.review() == Review::Awaiting,
            "the review stands"
        );
        ingest_at(&mut tasks, &seq_leg(Waiting::Nobody, 4), start);
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "a check-in sent after the artifact is the rework"
        );
    }

    /// An artifact that a later leg overtook has the only copy of its content, so the agent gets it 1
    /// time, marked as an older one. The later leg wins: the review it would have asked for never
    /// starts. A result that the worker sends after it applies like any other.
    #[test]
    fn an_artifact_delayed_behind_a_later_leg_reaches_the_agent_and_moves_nothing() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        ingest_at(&mut tasks, &seq_leg(Waiting::Nobody, 5), start);

        let late = receive(&mut tasks, &artifact_leg(4));

        assert!(late.news, "no other leg has the content");
        assert_eq!(
            late.leg_news,
            LegNews::OlderResult {
                seq: 4,
                missing: None
            },
            "the agent must not take it for the last word of the worker"
        );
        assert!(
            !receive(&mut tasks, &artifact_leg(4)).news,
            "the agent gets it 1 time"
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "the late artifact does not park the task for review"
        );
        assert!(
            tasks[&tid()].phase.review() != Review::Awaiting,
            "no review was asked for"
        );
        assert!(
            receive(&mut tasks, &artifact_leg(6)).news,
            "the second copy of the result is a new leg"
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::InputRequired,
            "the second copy of the result parks the task"
        );
    }

    /// The result `seq` of the worker, which names the result `previous` before it.
    fn result_after(previous: u64, seq: u64) -> Message {
        let mesh = habilis_network::protocol::MeshId::from("test");
        let update = status_update_params::artifact_update(&mesh, &tid(), "the result", seq);
        artifact_frame(&status_update_params::name_previous_result(
            update, previous,
        ))
    }

    /// Result 1 is lost and 2 names it. The agent hears of it at the next beat, 1 time, and not from
    /// a beat that left before result 2. Then result 1 closes the gap.
    #[test]
    fn a_lost_result_is_told_at_the_next_beat() {
        let mut tasks = working_task_we_opened(Instant::now());
        assert!(
            receive(&mut tasks, &result_after(1, 2)).news,
            "the result that arrived is news"
        );
        let gap = ResultGap {
            missing: 1,
            after: 0,
        };
        let mut beat = |seq| receive(&mut tasks, &beat_with_progress(10, seq)).action;
        assert_eq!(beat(1), None, "this beat left before result 2");
        assert_eq!(
            beat(2),
            Some(super::LegAction::TellMissingResult(gap)),
            "result 1 had its time to arrive"
        );
        let notice = super::missing_result_notice(&tasks, &tid(), gap)
            .expect("the record of the task is here");
        assert_eq!(
            (notice.missing_result, notice.after_result, notice.review),
            (Some(1), Some(0), true),
            "the agent must know what to ask for"
        );
        assert_eq!(
            receive(&mut tasks, &beat_with_progress(10, 2)).action,
            None,
            "the agent hears it 1 time"
        );
        assert_eq!(
            receive(&mut tasks, &result_after(0, 1)).leg_news,
            LegNews::OlderResult {
                seq: 1,
                missing: None
            },
            "the agent can take its question back"
        );
        let results = tasks[&tid()].seqs.results();
        assert_eq!(results.approvable(), Some(2), "both results are here");
    }

    /// 4 results wait above lost ones, and 1 more comes. The agent hears of the lost ones first. Any
    /// peer of the mesh can replay the frame, so a second copy must not reach the agent.
    #[test]
    fn a_result_at_a_full_chain_comes_1_time_and_after_its_sign() {
        let mut tasks = working_task_we_opened(Instant::now());
        for seq in [3, 5, 7, 9] {
            let applied = receive(&mut tasks, &result_after(seq - 1, seq));
            assert_eq!(
                (applied.news, applied.action),
                (true, None),
                "{seq} waits for the beat"
            );
        }
        let gap = ResultGap {
            missing: 2,
            after: 0,
        };
        let first = receive(&mut tasks, &result_after(10, 11));
        assert!(first.news, "the agent never got its content");
        assert_eq!(
            first.action,
            Some(super::LegAction::TellMissingResult(gap)),
            "the losses come before the content"
        );
        let second = receive(&mut tasks, &result_after(10, 11));
        assert_eq!(
            (second.news, second.action),
            (false, None),
            "the agent has it"
        );
        assert!(
            !receive(&mut tasks, &result_after(2, 3)).news,
            "the agent has the results behind the loss that was given up too"
        );

        let approvable =
            |held: &HashMap<TaskId, TaskRecord>| held[&tid()].seqs.results().approvable();
        assert_eq!(
            approvable(&tasks),
            None,
            "result 11 is no answer to the sign"
        );
        assert!(
            receive(&mut tasks, &result_after(11, 13)).news,
            "the answer"
        );
        assert_eq!(approvable(&tasks), Some(13), "it opens the approval");
    }

    /// The agent knows of 4 losses, and no result names 6. The sign covers it, so it is not shown.
    #[test]
    fn a_late_result_with_no_place_is_no_news() {
        let mut tasks = working_task_we_opened(Instant::now());
        for (named, seq) in [(3, 4), (7, 8), (11, 12), (15, 16)] {
            assert!(
                receive(&mut tasks, &result_after(named, seq)).news,
                "the content of {seq} came for the first time"
            );
        }
        assert!(
            receive(&mut tasks, &beat_with_progress(10, 16))
                .action
                .is_some(),
            "the agent hears of the losses"
        );
        let clocks = |held: &HashMap<TaskId, TaskRecord>| {
            let rec = &held[&tid()];
            (
                rec.phase,
                rec.last_activity,
                rec.last_peer_activity,
                rec.last_worker_leg,
            )
        };
        let before = clocks(&tasks);
        for copy in 1..=2 {
            let applied = receive(&mut tasks, &result_after(5, 6));
            assert_eq!(clocks(&tasks), before, "a dropped leg moves nothing");
            assert_eq!(
                applied,
                super::Applied::NONE,
                "copy {copy}: the sign covers its content"
            );
        }
    }

    /// The losses fill the chain, and result 6 finds no place. The sign that asks for it must reach the
    /// agent, on an open task and on one that its worker ended: the chain gives it 1 time.
    #[test]
    fn a_dropped_result_leaves_its_sign() {
        for is_ended in [false, true] {
            let mut tasks = working_task_we_opened(Instant::now());
            for (named, seq) in [(3, 4), (7, 8), (11, 12), (15, 16)] {
                receive(&mut tasks, &result_after(named, seq));
            }
            if is_ended {
                receive(&mut tasks, &end_after(TaskState::Completed, 16, 17));
            }
            let gap = ResultGap {
                missing: 3,
                after: 0,
            };
            let dropped = receive(&mut tasks, &result_after(5, 6));
            let only_the_sign = super::Applied {
                action: Some(super::LegAction::TellMissingResult(gap)),
                ..super::Applied::NONE
            };
            assert_eq!(
                dropped, only_the_sign,
                "nothing else tells the agent of the losses, ended: {is_ended}"
            );
            let again = receive(&mut tasks, &result_after(5, 6));
            assert_eq!(again, super::Applied::NONE, "1 sign covers all of them");
            let beat = receive(&mut tasks, &beat_with_progress(10, 16));
            let sweep = signs_after(&mut tasks, Duration::from_secs(60));
            assert!(
                beat.action.is_none() && sweep.is_empty(),
                "the agent would hear of 1 loss 2 times, ended: {is_ended}"
            );
        }
    }

    /// Results that only arrive in another order give no sign before the next beat.
    #[test]
    fn results_that_change_places_give_no_sign() {
        let mut tasks = working_task_we_opened(Instant::now());
        receive(&mut tasks, &result_after(1, 2));
        receive(&mut tasks, &result_after(0, 1));
        assert_eq!(
            receive(&mut tasks, &beat_with_progress(10, 2)).action,
            None,
            "nothing is missing"
        );
    }

    /// Take in a snapshot of the worker of `tid()` that shows a result in review at `seq`.
    fn snapshot_in_review(tasks: &mut HashMap<TaskId, TaskRecord>, seq: u64) {
        let snapshot = super::Snapshot {
            review: true,
            ..snapshot_at(TaskState::InputRequired, seq)
        };
        let notice = super::reconcile_initiator(
            tasks,
            super::ReconcileParams {
                task_id: &tid(),
                peer_key: &peer_key("calm-otter"),
                snapshot,
                now: Instant::now(),
                answers_latest: false,
            },
        );
        assert!(notice.is_some(), "the agent hears that a result was lost");
    }

    /// The reason of a failure must outlive the reap: the sender that missed the end gets it from
    /// the reaped record.
    #[test]
    fn the_end_of_a_reaped_task_keeps_its_text() {
        let start = Instant::now();
        let timeout = Duration::from_secs(1);
        let mut tasks = task_we_serve(start);
        let rec = tasks.get_mut(&tid()).expect("the offer opened the record");
        rec.close(TaskEnd::Failed, start);
        rec.set_status_text(Some(&capped("the disk is full")));
        let mut reaped = closed();
        super::sweep_registry(
            &mut tasks,
            &mut reaped,
            later(start, timeout * 2),
            (timeout, &HashSet::new()),
        );

        assert!(tasks.is_empty(), "the sweep reaped the task");
        assert_eq!(
            reaped
                .get(&tid())
                .and_then(|kept| kept.owed.note.as_deref()),
            Some("the disk is full"),
            "the end that is sent again has no reason"
        );
    }

    /// The end leg itself decides the text: the last check-in is no reason of an end.
    #[test]
    fn a_reaped_task_keeps_the_words_of_its_end_leg_and_not_of_the_check_in() {
        let start = Instant::now();
        let timeout = Duration::from_secs(1);
        let parties = ("worker-bot", "calm-otter");
        for note in [Some("the disk is full"), None] {
            let mut tasks = task_we_serve(start);
            let checkin = checkin_leg_between(parties, "builds the parser", "30", Waiting::Nobody);
            ingest_own_frame(&mut tasks, checkin);
            assert!(
                tasks[&tid()].status_text.is_some(),
                "the check-in left its text"
            );
            ingest_own_frame(&mut tasks, own_end_leg(note));
            let mut reaped = closed();
            super::sweep_registry(
                &mut tasks,
                &mut reaped,
                later(start, timeout * 90),
                (timeout, &HashSet::new()),
            );

            let kept = reaped.get(&tid()).expect("the sweep reaped the task");
            assert_eq!(
                kept.owed.note.as_deref(),
                note,
                "the peer would read other words than the leg had"
            );
        }
    }

    /// After the reap, the sender can learn of a lost result in 2 ways: from the end that this node
    /// sends again, and from the answer to a `GetTask`.
    #[test]
    fn a_reaped_task_still_names_its_last_result() {
        use habilis_network::protocol::MeshId;

        let start = Instant::now();
        let timeout = Duration::from_secs(1);
        let mut tasks = task_we_serve(start);
        ingest_own(&mut tasks, Some(TaskState::Working), 2);
        ingest_own(&mut tasks, None, 3);
        ingest_own(&mut tasks, Some(TaskState::Completed), 4);
        let mut reaped = closed();
        super::sweep_registry(
            &mut tasks,
            &mut reaped,
            later(start, timeout * 90),
            (timeout, &HashSet::new()),
        );

        let owed = [(tid(), peer_key("calm-otter"))];
        let legs = super::owed_end_legs(&tasks, &reaped, &owed);
        let sent_again: Vec<serde_json::Value> = legs.iter().map(super::EndLeg::metadata).collect();
        let named = serde_json::json!({ "mesh:seq": 4, "mesh:prev_result": 3 });
        assert_eq!(sent_again, [named], "the end after the reap hides result 3");

        let kept = reaped.get(&tid()).expect("the sweep reaped the task");
        let answer = rpc_error::reaped_task_object(&tid(), kept, &MeshId::from("test"));
        assert_eq!(
            answer["metadata"]["mesh:prev_result"], 3,
            "GetTask hides result 3"
        );
    }

    /// A sender that lost the end too learns of the result from `GetTask`. An open task names none: its
    /// next result or its end does.
    #[test]
    fn a_held_task_names_its_last_result_when_it_is_over() {
        use habilis_network::protocol::MeshId;

        let mut tasks = task_we_serve(Instant::now());
        ingest_own(&mut tasks, Some(TaskState::Working), 2);
        ingest_own(&mut tasks, None, 3);
        for (end, named) in [(None, None), (Some(TaskState::Completed), Some(3))] {
            if end.is_some() {
                ingest_own(&mut tasks, end, 4);
            }
            let answer = rpc_error::task_object(&tid(), &tasks[&tid()], &MeshId::from("test"));
            let shown = answer["metadata"]["mesh:prev_result"].as_u64();
            assert_eq!(shown, named, "GetTask after {end:?}");
        }
    }

    /// The end left while result 3 was on its way, so it names it. Then the send of the result failed,
    /// and nobody knows whether the end arrived. Each later sign of the end must name result 3 too, or a
    /// sender that lost both hears of no gap.
    #[test]
    fn each_copy_of_an_end_names_the_result_that_the_first_one_named() {
        use habilis_network::protocol::MeshId;

        let start = Instant::now();
        let timeout = Duration::from_secs(1);
        let mesh = MeshId::from("test");
        let named = |object: &serde_json::Value| object["metadata"]["mesh:prev_result"].as_u64();
        let sent_again = |tasks: &HashMap<TaskId, TaskRecord>, reaped: &super::ClosedTasks| {
            let owed = [(tid(), peer_key("calm-otter"))];
            let legs = super::owed_end_legs(tasks, reaped, &owed);
            let results: Vec<u64> = legs.iter().map(|leg| leg.end.last_result).collect();
            results
        };
        let mut tasks = task_we_serve(start);
        ingest_own(&mut tasks, Some(TaskState::Working), 2);
        ingest_own_frame(&mut tasks, end_after(TaskState::Completed, 3, 4));
        let mut reaped = closed();

        let held = rpc_error::task_object(&tid(), &tasks[&tid()], &mesh);
        assert_eq!(named(&held), Some(3), "GetTask hides result 3");
        assert_eq!(sent_again(&tasks, &reaped), [3], "the second copy hides it");

        super::sweep_registry(
            &mut tasks,
            &mut reaped,
            later(start, timeout * 90),
            (timeout, &HashSet::new()),
        );
        let kept = reaped.get(&tid()).expect("the sweep reaped the task");
        let kept = rpc_error::reaped_task_object(&tid(), kept, &mesh);
        assert_eq!(named(&kept), Some(3), "GetTask hides it after the reap");
        assert_eq!(sent_again(&tasks, &reaped), [3], "so does the late copy");
    }

    /// Only an end that this node sends again needs its text: the peer sent the other ones.
    #[test]
    fn a_reaped_task_keeps_no_text_of_an_end_that_the_peer_made() {
        let start = Instant::now();
        let timeout = Duration::from_secs(1);
        let mut tasks = working_task_we_opened(start);
        let rec = tasks.get_mut(&tid()).expect("the test opened the task");
        rec.close(TaskEnd::Failed, start);
        rec.set_status_text(Some(&capped("the disk is full")));
        let mut reaped = closed();
        super::sweep_registry(
            &mut tasks,
            &mut reaped,
            later(start, timeout * 2),
            (timeout, &HashSet::new()),
        );

        let kept = reaped.get(&tid()).expect("the sweep reaped the task");
        assert_eq!(
            kept.owed.note, None,
            "nobody reads it again, so it only costs memory"
        );
    }

    /// Past the cap the oldest task goes with its text, and then this node owes no end at all: no
    /// end goes out without the reason it had.
    #[test]
    fn a_forgotten_task_sends_no_end_in_place_of_one_with_no_text() {
        let mut reaped = super::ClosedTasks::new(1);
        let forgotten = TaskId::random();
        for task_id in [forgotten.clone(), tid()] {
            reaped.insert(
                task_id,
                super::ClosedTask {
                    peer_key: peer_key("calm-otter"),
                    peer: Nickname::from("calm-otter"),
                    role: TaskRole::Receiver,
                    end: TaskEnd::Failed,
                    seq: 8,
                    owed: super::OwedEnd {
                        note: Some("the disk is full".to_owned()),
                        last_result: 6,
                    },
                },
            );
        }
        let owed = [forgotten, tid()].map(|task_id| (task_id, peer_key("calm-otter")));
        let tasks = HashMap::new();

        let legs = super::owed_end_legs(&tasks, &reaped, &owed);
        let expected = super::EndLeg {
            task_id: tid(),
            peer_key: peer_key("calm-otter"),
            state: TaskState::Failed,
            seq: 8,
            end: super::OwedEnd {
                note: Some("the disk is full".to_owned()),
                last_result: 6,
            },
        };
        assert_eq!(legs, [expected], "the forgotten task sends nothing");
    }

    /// The end that this node owes when it has no text and no result.
    fn bare_end(state: TaskState, seq: u64) -> super::EndLeg {
        super::EndLeg {
            task_id: tid(),
            peer_key: peer_key("calm-otter"),
            state,
            seq,
            end: super::OwedEnd::default(),
        }
    }

    /// The end with `seq` of the worker, which names `last` as its last result.
    fn end_after(state: TaskState, last: u64, seq: u64) -> Message {
        let metadata = serde_json::json!({ "mesh:seq": seq, "mesh:prev_result": last });
        raw_status_frame(state, Some(metadata))
    }

    /// The notices of a sweep `wait` after the end of the task.
    fn signs_after(
        tasks: &mut HashMap<TaskId, TaskRecord>,
        wait: Duration,
    ) -> Vec<super::GapNotice> {
        let ended_at = tasks[&tid()].last_activity;
        super::results_missing_after_end(tasks, later(ended_at, wait), Duration::from_secs(30))
    }

    /// The end names result 1, which is lost. The agent hears it 1 time, after the wait, for each way
    /// in which a worker ends its task, and never for a cancel.
    #[test]
    fn an_end_with_a_lost_result_is_told_after_the_wait() {
        for (state, is_told) in ENDS {
            for by_snapshot in [false, true] {
                let mut tasks = working_task_we_opened(Instant::now());
                end_behind_result_1(&mut tasks, state, by_snapshot);
                let row = format!("{state:?}, snapshot {by_snapshot}");
                assert_eq!(tasks[&tid()].state(), state, "{row}");
                assert_told_after_the_wait(&mut tasks, is_told, &row);
            }
        }
    }

    /// The sender makes no result, so a name in its leg must not become a sign to the worker.
    #[test]
    fn a_worker_hears_of_no_missing_result() {
        let mut tasks = task_we_serve(Instant::now());
        let rec = tasks.get_mut(&tid()).expect("the offer opened the record");
        rec.close(TaskEnd::Completed, Instant::now());
        rec.seqs.take_in_end(2, Some(1));
        let signs = signs_after(&mut tasks, Duration::from_secs(60));
        assert!(
            signs.is_empty(),
            "its agent would ask for work that it does itself"
        );
    }

    /// The end has seq 2 and names result 1. The leg of the end brings it, or a snapshot shows it.
    fn end_behind_result_1(
        tasks: &mut HashMap<TaskId, TaskRecord>,
        state: TaskState,
        by_snapshot: bool,
    ) {
        if !by_snapshot {
            receive(tasks, &end_after(state, 1, 2));
            return;
        }
        let snapshot = super::Snapshot {
            last_result: Some(1),
            ..snapshot_at(state, 2)
        };
        take_snapshot(tasks, snapshot);
    }

    /// Each end, and whether the agent still wants the result that came before it.
    const ENDS: [(TaskState, bool); 4] = [
        (TaskState::Completed, true),
        (TaskState::Failed, true),
        (TaskState::Rejected, true),
        (TaskState::Canceled, false),
    ];

    fn assert_told_after_the_wait(
        tasks: &mut HashMap<TaskId, TaskRecord>,
        is_told: bool,
        row: &str,
    ) {
        let early = signs_after(tasks, Duration::from_secs(29));
        assert!(early.is_empty(), "the result can still arrive: {row}");
        let told = signs_after(tasks, Duration::from_secs(30));
        let missing: Vec<Option<u64>> = told.iter().map(|gap| gap.missing_result).collect();
        let expected = is_told.then_some(Some(1));
        assert_eq!(missing, Vec::from_iter(expected), "{row}");
        let again = signs_after(tasks, Duration::from_secs(31));
        assert!(again.is_empty(), "the agent hears it 1 time: {row}");
    }

    /// The result that the end overtook reaches the agent 1 time, before the sign or after it. A
    /// canceled task and another peer give nothing.
    #[test]
    fn a_result_behind_its_end_reaches_the_agent() {
        for (state, is_news) in ENDS {
            for wait in [Duration::ZERO, Duration::from_secs(30)] {
                let mut tasks = working_task_we_opened(Instant::now());
                receive(&mut tasks, &end_after(state, 1, 2));
                signs_after(&mut tasks, wait);
                let foreign = result_of_a_stranger(&mut tasks);
                assert!(!foreign.news, "a stranger has no result in this task");
                let late = receive(&mut tasks, &result_after(0, 1));
                assert_eq!(late.news, is_news, "{state:?}, a sweep after {wait:?}");
                assert_eq!(tasks[&tid()].state(), state, "the end stays");
                let second = receive(&mut tasks, &result_after(0, 1));
                assert!(!second.news, "the agent gets it 1 time");
                let signs = signs_after(&mut tasks, Duration::from_secs(60));
                assert!(signs.is_empty(), "nothing is missing: {state:?}");
            }
        }
    }

    fn result_of_a_stranger(tasks: &mut HashMap<TaskId, TaskRecord>) -> super::Applied {
        super::apply_leg(
            tasks,
            &closed(),
            super::Leg {
                task_id: &tid(),
                peer_key: &peer_key("some-stranger"),
                peer: None,
                source: super::LegSource::Frame(&authored_by("some-stranger", &result_after(0, 1))),
                mine: false,
                now: Instant::now(),
            },
        )
    }

    /// The limit of the late result: the reaped record holds no chain, so nothing tells a late result
    /// from a replay.
    #[test]
    fn a_result_behind_its_end_is_dropped_after_the_reap() {
        let mut tasks = working_task_we_opened(Instant::now());
        receive(&mut tasks, &end_after(TaskState::Completed, 1, 2));
        let ended_at = tasks[&tid()].last_activity;
        let second = Duration::from_secs(1);
        let mut reaped = closed();
        super::sweep_registry(
            &mut tasks,
            &mut reaped,
            later(ended_at, second * 2),
            (second, &HashSet::new()),
        );
        let late = receive_with(&mut tasks, &reaped, &tid(), &result_after(0, 1));
        assert!(!late.news, "a reaped task has no place for it");
    }

    fn take_snapshot(tasks: &mut HashMap<TaskId, TaskRecord>, snapshot: super::Snapshot) {
        let notice = super::reconcile_initiator(
            tasks,
            super::ReconcileParams {
                task_id: &tid(),
                peer_key: &peer_key("calm-otter"),
                snapshot,
                now: Instant::now(),
                answers_latest: false,
            },
        );
        assert!(notice.is_some(), "the agent hears of the end");
    }

    /// The initiator sends no result, so one from it is nothing that this node waits for.
    #[test]
    fn a_result_behind_a_newer_leg_is_no_news_to_the_worker() {
        let now = Instant::now();
        let mut tasks = task_we_serve(now);
        receive_follow_up(&mut tasks, 9, now);
        assert!(
            !receive(&mut tasks, &artifact_leg(4)).news,
            "the agent of the worker would read it as work"
        );
    }

    /// Only the result itself fills the gap: another leg with its seq brings no content.
    #[test]
    fn a_check_in_with_the_seq_of_the_missing_result_is_no_news() {
        let mut tasks = working_task_we_opened(Instant::now());
        snapshot_in_review(&mut tasks, 7);

        let applied = receive(&mut tasks, &seq_leg(Waiting::Nobody, 7));

        assert!(!applied.news, "the agent would see a replay");
        assert!(
            tasks[&tid()].seqs.misses_result(Some(7)),
            "the result is still missing"
        );
    }

    /// The answer of the worker can overtake a large result. The snapshot moves the task into
    /// review with no result, so the leg that carries it is still the only copy that the agent gets.
    #[test]
    fn each_result_that_a_snapshot_overtook_is_news_once() {
        let mut tasks = working_task_we_opened(Instant::now());
        snapshot_in_review(&mut tasks, 7);

        assert!(
            !receive(&mut tasks, &seq_leg(Waiting::Nobody, 7)).news,
            "only a result can be the missing result"
        );
        assert_eq!(
            receive(&mut tasks, &artifact_leg(6)).leg_news,
            LegNews::OlderResult {
                seq: 6,
                missing: Some(7)
            },
            "an older result is not the one in review"
        );
        assert!(
            receive(&mut tasks, &artifact_leg(7)).news,
            "the agent never got this result"
        );
        assert_eq!(
            tasks[&tid()].phase,
            TaskPhase::InReview,
            "the result is the one that the task already waits on"
        );
        assert!(
            !receive(&mut tasks, &artifact_leg(7)).news,
            "the second copy is a replay"
        );
    }

    /// The agent asked for the result again, and the first copy arrives after that. It shows the
    /// result, and the task stays with the worker, which works on the follow-up.
    #[test]
    fn a_missing_result_that_arrives_after_the_follow_up_moves_no_phase() {
        let now = Instant::now();
        let mut tasks = working_task_we_opened(now);
        snapshot_in_review(&mut tasks, 7);
        super::note_follow_up_sent(&mut tasks, &tid(), &peer_key("calm-otter"), (2, now));

        assert!(
            receive(&mut tasks, &artifact_leg(7)).news,
            "the agent never got this result"
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "the worker has the follow-up to answer"
        );
    }

    /// A bystander cannot hand in the missing result of another worker.
    #[test]
    fn a_missing_result_is_taken_only_from_its_worker() {
        let now = Instant::now();
        let mut tasks = working_task_we_opened(now);
        snapshot_in_review(&mut tasks, 7);
        let forged = super::Leg {
            task_id: &tid(),
            peer_key: &peer_key("bystander"),
            peer: None,
            source: super::LegSource::Frame(&authored_by("bystander", &artifact_leg(7))),
            mine: false,
            now,
        };
        assert!(
            !super::apply_leg(&mut tasks, &closed(), forged).news,
            "a stranger speaks for no worker"
        );
        assert!(
            receive(&mut tasks, &artifact_leg(7)).news,
            "the forged leg did not use up the place of the real one"
        );
    }

    /// An end that no leg of the worker carried has no words of the worker. The text of the last
    /// check-in would read as the reason of the end.
    #[test]
    fn an_end_with_no_text_does_not_show_the_last_check_in() {
        type End = fn(&mut HashMap<TaskId, TaskRecord>);
        let start = Instant::now();
        let ends: [(&str, End); 3] = [
            ("a cancel of this node", |tasks| {
                super::record_own_cancel(tasks, &tid(), Instant::now());
            }),
            ("a peer that left", |tasks| {
                let rec = tasks.get_mut(&tid()).expect("the test opened this task");
                rec.cancel_without_leg(Instant::now());
            }),
            ("an end leg with no note", |tasks| {
                assert!(
                    receive(tasks, &status_frame(TaskState::Failed, None)).news,
                    "the worker ends its task"
                );
            }),
        ];
        for (name, end) in ends {
            let mut tasks = working_task_we_opened(start);
            ingest_inbound(
                &mut tasks,
                &checkin_leg("builds the parser", "30", Waiting::Nobody),
            );
            assert!(
                tasks[&tid()].status_text.is_some(),
                "the check-in left its text"
            );
            end(&mut tasks);
            assert!(tasks[&tid()].phase.is_ended(), "{name} ends the task");
            assert_eq!(tasks[&tid()].status_text, None, "{name}");
        }
    }

    /// A leg that is delivered twice is news once, whatever else it says.
    #[test]
    fn a_replayed_leg_is_dropped_whole() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        let frame = checkin_leg("built it", "40", Waiting::User);
        assert!(
            receive(&mut tasks, &frame).news,
            "the first copy of a leg is news"
        );

        assert!(
            !receive(&mut tasks, &frame).news,
            "the second copy is a replay"
        );
    }

    /// A leg with no seq cannot be placed in the sequence, so it is dropped whole.
    #[test]
    fn a_leg_without_a_seq_is_dropped_whole() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        let unplaced = raw_status_frame(
            TaskState::Working,
            Some(serde_json::json!({ "mesh:waiting": "user" })),
        );

        assert!(
            !receive(&mut tasks, &unplaced).news,
            "a leg that carries no mesh:seq is not news"
        );
        assert!(
            tasks[&tid()].phase.waiting() != Waiting::User,
            "a leg that is dropped moves no flag"
        );
    }

    /// The two parties number their legs apart: a worker at seq 9 still takes the sender's seq 2,
    /// and a sender at seq 5 takes the worker's seq 1.
    #[test]
    fn the_follow_up_seq_and_the_worker_seq_are_separate_counters() {
        let start = Instant::now();
        let mut worker = task_we_serve(start);
        worker
            .get_mut(&tid())
            .expect("the test inserted this task earlier")
            .seqs = SeqLedger::at((9, 0), 0);
        assert!(
            receive_follow_up(&mut worker, 2, start).news,
            "the worker's own count does not make the sender's follow-up late"
        );
        assert_eq!(
            worker[&tid()].seqs.taken_in(),
            2,
            "the worker took the follow-up in"
        );
        assert_eq!(
            worker[&tid()].seqs.sent(),
            9,
            "and its own count is unchanged"
        );

        let mut sender = working_task_we_opened(start);
        sender
            .get_mut(&tid())
            .expect("the test inserted this task earlier")
            .seqs = SeqLedger::at((5, 0), 0);
        assert!(
            receive(&mut sender, &seq_leg(Waiting::Nobody, 1)).news,
            "the sender's own count does not make the worker's first leg late"
        );
        assert_eq!(
            sender[&tid()].seqs.taken_in(),
            1,
            "the sender took the leg in"
        );
        assert_eq!(
            sender[&tid()].seqs.sent(),
            5,
            "and its own count is unchanged"
        );
    }

    /// A leg takes its seq when it is built and its state when it was delivered. What the worker
    /// shows meanwhile, in a beat, a `GetTask` or an end, is the seq that goes with the state it
    /// holds: a peer that was told the seq of a leg in flight would count the leg as taken in,
    /// and drop it when it arrives.
    #[test]
    fn the_seq_that_is_shown_is_the_seq_of_the_state_that_is_held() {
        let start = Instant::now();
        let mut tasks = task_we_serve(start);
        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::Working), true),
            start,
        );
        super::take_seq(&mut tasks, &tid(), 1);
        assert_eq!(
            tasks[&tid()].seqs.sent(),
            1,
            "the leg in flight took its seq"
        );
        assert_eq!(
            tasks[&tid()].seqs.applied(),
            0,
            "but the record does not hold its state yet, so it shows no seq for it"
        );

        let mesh = habilis_network::protocol::MeshId::from("test");
        let payload = status_update_params::status_update(
            &mesh,
            status_update_params::StatusUpdateParams {
                task_id: &tid(),
                state: TaskState::Working,
                note: None,
                metadata: Some(serde_json::json!({ "mesh:seq": 1 })),
            },
        );
        let body = serde_json::to_string(&payload).expect("a test value serializes to JSON");
        let own_leg = Message::new_app(
            &mesh,
            &Nickname::from("worker-bot"),
            habilis_network::protocol::AppFrameParams::new(
                wire::app_tag(wire::STATUS),
                Some(peer_key("calm-otter")),
                None,
                habilis_network::protocol::MessageBody::try_new(&body)
                    .expect("a test value serializes to JSON"),
            ),
        );
        super::ingest(
            &mut tasks,
            IngestLegParams {
                frame: &authored_by("worker-bot", &own_leg),
                task_id: &tid(),
                mine: true,
                now: start,
            },
        );
        assert_eq!(
            tasks[&tid()].seqs.applied(),
            1,
            "the leg was delivered: the record holds its state and shows its seq"
        );
    }

    /// A leg takes its seq when it is about to leave, and gives it back when it fails before it
    /// does; a later leg that took a higher one keeps its place.
    #[test]
    fn a_seq_is_consumed_by_a_leg_that_leaves() {
        let mut tasks = task_we_serve(Instant::now());
        assert_eq!(
            super::next_seq(&tasks, &tid()),
            Some(1),
            "the worker numbers its legs from 1"
        );
        assert_eq!(
            super::next_seq(&tasks, &tid()),
            Some(1),
            "asking for a seq consumes none"
        );
        super::take_seq(&mut tasks, &tid(), 1);
        assert_eq!(
            super::next_seq(&tasks, &tid()),
            Some(2),
            "after the first leg left, the counter stands at 2"
        );

        super::give_back_seq(&mut tasks, &tid(), 1);
        assert_eq!(
            super::next_seq(&tasks, &tid()),
            Some(1),
            "a leg that failed before it left gives its seq back"
        );

        super::take_seq(&mut tasks, &tid(), 1);
        super::take_seq(&mut tasks, &tid(), 2);
        super::give_back_seq(&mut tasks, &tid(), 1);
        assert_eq!(
            tasks[&tid()].seqs.sent(),
            2,
            "a seq that a later leg passed stays taken"
        );
        assert!(
            super::next_seq(&tasks, &TaskId::random()).is_none(),
            "a task that we do not hold has no next seq"
        );
    }

    /// A beat of the worker carries the seq of its last leg and takes no place in the sequence: it
    /// cannot make a real leg that it overtook late.
    #[test]
    fn a_beat_never_advances_the_sequence() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        let mut metadata =
            status_update_params::beat_metadata_with_extras(status_update_params::BeatExtras {
                seq: Some(7),
                ..Default::default()
            });
        metadata["mesh:seq"] = 7.into();
        receive(
            &mut tasks,
            &status_frame(TaskState::Working, Some(metadata)),
        );
        assert_eq!(
            tasks[&tid()].seqs.taken_in(),
            0,
            "a beat does not count in the sequence"
        );

        assert!(
            receive(&mut tasks, &seq_leg(Waiting::Nobody, 7)).news,
            "the leg that the beat overtook still applies"
        );
    }

    /// The sender's cancel counts on the sender's own seq: the worker takes it in although the
    /// worker numbered many legs of its own.
    #[test]
    fn a_cancel_from_the_sender_counts_on_its_own_seq() {
        let start = Instant::now();
        let mut tasks = task_we_serve(start);
        {
            let rec = tasks
                .get_mut(&tid())
                .expect("the test inserted this task earlier");
            rec.seqs = SeqLedger::at((40, 0), 1);
        }
        let cancel = status_frame(
            TaskState::Canceled,
            Some(serde_json::json!({ "mesh:seq": 2 })),
        );
        let applied = receive(&mut tasks, &cancel);
        assert!(
            applied.news,
            "the worker takes the cancel in: the sender's seq 2 follows its seq 1"
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Canceled,
            "the worker stops working a task that its sender canceled"
        );
    }

    /// A follow-up or a brief that a relay delivers twice is news only the first time, and a
    /// follow-up to a task that already closed is not news at all.
    #[test]
    fn a_replayed_message_and_a_message_to_a_closed_task_are_not_news() {
        let start = Instant::now();
        let mut tasks = task_we_serve(start);
        let message = |registry: &mut HashMap<TaskId, TaskRecord>, seq: u64| {
            receive_follow_up(registry, seq, later(start, Duration::from_secs(10)))
        };
        assert!(
            message(&mut tasks, 1).news,
            "the first copy of a message is worth surfacing"
        );
        assert!(!message(&mut tasks, 1).news, "the second copy is a replay");
        assert!(
            message(&mut tasks, 2).news,
            "another follow-up is news again"
        );
        tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier")
            .phase = TaskPhase::of_state(TaskState::Completed);
        assert!(
            !message(&mut tasks, 3).news,
            "a closed task has nothing to tell its worker"
        );
    }

    /// A beat is not a check-in: it never moves the clock.
    #[test]
    fn a_beat_is_not_a_check_in() {
        let start = Instant::now();
        let mut tasks = task_we_serve(start);
        apply(
            &mut tasks,
            &leg(LegKind::Beat, false),
            later(start, Duration::from_secs(40)),
        );
        assert_eq!(
            tasks[&tid()].last_skill_activity,
            start,
            "the beat left the clock alone"
        );
    }

    /// The reminder repeats the follow-up the worker has not answered, until any leg of its own
    /// answers it.
    #[test]
    fn the_reminder_carries_the_unanswered_text_until_answered() {
        let start = Instant::now();
        let mut tasks = task_we_serve(start);
        let unanswered = Unanswered {
            text: "which port?".to_owned(),
            truncated: false,
            has_file: false,
            brief: false,
        };
        tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier")
            .unanswered = Some(unanswered);
        let reminders = super::due_checkins(&mut tasks, CHECKIN, later(start, CHECKIN)).1;
        assert_eq!(
            reminders.first().and_then(|due| due.text.as_deref()),
            Some("which port?"),
            "the reminder repeats the follow-up"
        );
        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::Working), true),
            later(start, CHECKIN * 2),
        );
        assert_eq!(
            tasks[&tid()].unanswered,
            None,
            "a leg of the worker answers it"
        );
    }

    /// The text a reminder repeats is peer-controlled: control characters go, the newline stays,
    /// and the cap cuts it and says so. A file is named by a flag, not repeated.
    #[test]
    fn the_unanswered_text_is_cleaned_and_capped() {
        let part = |text: &str| crate::a2a::Part::text(text);
        let message = |parts: Vec<crate::a2a::Part>| {
            let mut message = crate::a2a::Message::text(crate::a2a::Role::User, "");
            message.parts = parts;
            message
        };
        let cleaned = Unanswered::of(&message(vec![part("a\u{7}b\nc\te"), part("d")]), false);
        assert_eq!(
            cleaned.text, "ab\nc e\nd",
            "the newline stays, a tab is a space and the bell goes"
        );
        assert!(!cleaned.truncated, "a short text is not cut");
        let padded = Unanswered::of(&message(vec![part("  \n go on \t\n ")]), false);
        assert_eq!(
            padded.text, "go on",
            "the whitespace around the text is trimmed, so it cannot use up the cap"
        );
        let blank = Unanswered::of(&message(vec![part("  \n\t ")]), false);
        assert!(
            blank.text.is_empty() && !blank.truncated,
            "a message of spaces says nothing"
        );
        assert!(!cleaned.has_file, "no file part");
        assert!(
            Unanswered::of(&message(vec![part("go")]), true).brief,
            "the flag says that the message opens the task"
        );

        let long = "x".repeat(TASK_UNANSWERED_TEXT_MAX_CHARS + 1);
        let capped = Unanswered::of(&message(vec![part(&long)]), false);
        assert_eq!(
            capped.text.chars().count(),
            TASK_UNANSWERED_TEXT_MAX_CHARS,
            "the cap holds"
        );
        assert!(capped.truncated, "the cut is reported");

        let exact = "y".repeat(TASK_UNANSWERED_TEXT_MAX_CHARS);
        assert!(
            !Unanswered::of(&message(vec![part(&exact)]), false).truncated,
            "a text of exactly the cap is whole"
        );

        let file = crate::a2a::Part {
            url: Some("blob:abc".to_owned()),
            ..Default::default()
        };
        assert!(
            Unanswered::of(&message(vec![file]), true).has_file,
            "a file part is flagged"
        );
    }

    /// The leg by which the worker of `tid()` fails its task.
    fn own_end_leg(note: Option<&str>) -> Message {
        let mesh = habilis_network::protocol::MeshId::from("test");
        let end = status_update_params::status_update(
            &mesh,
            status_update_params::StatusUpdateParams {
                task_id: &tid(),
                state: TaskState::Failed,
                note,
                metadata: Some(stamped(None)),
            },
        );
        Message::new_app(
            &mesh,
            &Nickname::from("worker-bot"),
            habilis_network::protocol::AppFrameParams::new(
                wire::app_tag(wire::STATUS),
                Some(peer_key("calm-otter")),
                None,
                habilis_network::protocol::MessageBody::try_new(
                    &serde_json::to_string(&end).expect("a test value serializes to JSON"),
                )
                .expect("a test value serializes to JSON"),
            ),
        )
    }

    /// Take in a leg of this node, whoever the frame was built for: an own leg goes to the peer.
    fn ingest_own_frame(tasks: &mut HashMap<TaskId, TaskRecord>, mut frame: Message) {
        if let MessageKind::App { to, .. } = &mut frame.kind {
            *to = Some(peer_key("calm-otter"));
        }
        super::ingest(
            tasks,
            IngestLegParams {
                frame: &authored_by("worker-bot", &frame),
                task_id: &tid(),
                mine: true,
                now: Instant::now(),
            },
        );
    }

    /// `GetTask` and the notice of a gap state the text of the record as what the worker said last.
    /// The leg of an end closes the record before its text is read.
    #[test]
    fn the_text_of_an_own_end_replaces_the_text_of_the_last_check_in() {
        let mut tasks = task_we_serve(Instant::now());
        let parties = ("worker-bot", "calm-otter");
        let checkin = checkin_leg_between(parties, "builds the parser", "30", Waiting::Nobody);
        ingest_own_frame(&mut tasks, checkin);
        assert_eq!(
            tasks[&tid()].status_text.as_deref(),
            Some("builds the parser"),
            "the record holds the check-in that the end must replace"
        );
        ingest_own_frame(&mut tasks, own_end_leg(Some("the disk is full")));
        let rec = &tasks[&tid()];
        assert_eq!(
            rec.state(),
            TaskState::Failed,
            "the own end closes the record"
        );
        assert_eq!(
            rec.status_text.as_deref(),
            Some("the disk is full"),
            "an answer about the ended task gives its reason, not an older check-in"
        );
    }

    /// Record an own leg of the worker of `tid()`: a status, or a result when there is no `status`.
    fn ingest_own(tasks: &mut HashMap<TaskId, TaskRecord>, status: Option<TaskState>, seq: u64) {
        let frame = status.map_or_else(
            || artifact_leg(seq),
            |state| raw_status_frame(state, Some(serde_json::json!({ "mesh:seq": seq }))),
        );
        ingest_own_frame(tasks, frame);
    }

    /// The initiator reads the seq of a snapshot in review as the seq of the result that it misses.
    /// Each order of 3 own legs must keep that true.
    #[test]
    fn a_snapshot_in_review_carries_the_seq_of_the_last_result() {
        // A check-in, a question and a result.
        let kinds = [
            Some(TaskState::Working),
            Some(TaskState::InputRequired),
            None,
        ];
        let mut reviews = 0;
        for code in 0..27_usize {
            let order = [code / 9, code / 3 % 3, code % 3].map(|digit| kinds[digit]);
            let mut tasks = task_we_serve(Instant::now());
            let mut last_result = None;
            for (seq, status) in (1..).zip(order) {
                ingest_own(&mut tasks, status, seq);
                last_result = status.map_or(Some(seq), |_| last_result);
                let rec = &tasks[&tid()];
                let in_review = rec.phase == TaskPhase::InReview;
                reviews += usize::from(in_review);
                assert!(
                    !in_review || Some(rec.seqs.applied()) == last_result,
                    "{order:?}: the initiator would miss a leg that is no result"
                );
            }
        }
        assert_eq!(reviews, 27, "each of the 27 results leads to a review");
    }

    /// An approval is judged by the seq of the last own leg that the record took. A leg that the
    /// phase refuses must not move that seq, or no approval could close the task.
    #[test]
    fn a_leg_that_a_review_refuses_leaves_the_seq_of_the_result() {
        let mut refused = Vec::new();
        for state in [
            TaskState::Unspecified,
            TaskState::Submitted,
            TaskState::Working,
            TaskState::InputRequired,
            TaskState::Completed,
            TaskState::Canceled,
            TaskState::Failed,
            TaskState::Rejected,
            TaskState::AuthRequired,
        ] {
            let mut tasks = task_we_serve(Instant::now());
            ingest_own(&mut tasks, None, 1);
            ingest_own(&mut tasks, Some(state), 2);
            let rec = &tasks[&tid()];
            if rec.phase == TaskPhase::InReview {
                refused.push(state);
                assert_eq!(rec.seqs.applied(), 1, "{state:?} passed for a result");
            }
        }
        assert_eq!(
            refused,
            [
                TaskState::Unspecified,
                TaskState::Submitted,
                TaskState::Rejected,
                TaskState::AuthRequired,
            ],
            "each other leg takes the task out of review"
        );
    }

    /// An initiator, with what it must know of the results of its worker.
    struct Reviewer {
        tasks: HashMap<TaskId, TaskRecord>,
        newest: Option<u64>,
        arrived: HashSet<u64>,
        lost: Option<u64>,
    }

    impl Reviewer {
        fn receive_result(&mut self, seq: u64) {
            let is_news = receive(&mut self.tasks, &artifact_leg(seq)).news;
            assert!(
                is_news && self.arrived.insert(seq),
                "result {seq} has the only copy"
            );
        }

        fn receive_late(&mut self) {
            if let Some(late) = self.lost.take() {
                self.receive_result(late);
            }
        }

        fn step(&mut self, event: usize, seq: u64) {
            match event {
                0 => {
                    self.newest = Some(seq);
                    self.receive_result(seq);
                }
                1 => {
                    receive(&mut self.tasks, &seq_leg(Waiting::Nobody, seq));
                }
                2 => {
                    snapshot_in_review(&mut self.tasks, seq);
                    self.newest = Some(seq);
                    self.lost = Some(seq);
                }
                3 => {
                    super::reconcile_initiator(
                        &mut self.tasks,
                        super::ReconcileParams {
                            task_id: &tid(),
                            peer_key: &peer_key("calm-otter"),
                            snapshot: snapshot_at(TaskState::Working, seq),
                            now: Instant::now(),
                            answers_latest: false,
                        },
                    );
                }
                4 => super::note_follow_up_sent(
                    &mut self.tasks,
                    &tid(),
                    &peer_key("calm-otter"),
                    (seq + 1, Instant::now()),
                ),
                _ => self.receive_late(),
            }
        }
    }

    /// Each sequence of 4 events on the real functions: in review, this node holds the newest result
    /// that it knows of, or it knows that this result is missing.
    #[test]
    fn in_review_the_result_is_here_or_known_to_be_missing() {
        let (mut here, mut missing) = (0, 0);
        for code in 0..6_usize.pow(4) {
            let events = [code / 216, code / 36 % 6, code / 6 % 6, code % 6];
            let mut node = Reviewer {
                tasks: working_task_we_opened(Instant::now()),
                newest: None,
                arrived: HashSet::new(),
                lost: None,
            };
            for (seq, event) in (1..).zip(events) {
                node.step(event, seq);
                let rec = &node.tasks[&tid()];
                let in_review = rec.phase == TaskPhase::InReview;
                let is_here = node
                    .newest
                    .is_some_and(|newest| node.arrived.contains(&newest));
                here += usize::from(in_review && is_here);
                missing += usize::from(in_review && !is_here);
                assert!(
                    !in_review
                        || rec.seqs.results().approvable() == node.newest.filter(|_| is_here),
                    "{events:?}: an approval is open for a result that is here, and only then"
                );
            }
        }
        assert!(
            here > 0 && missing > 0,
            "the sequences reach a review of both kinds"
        );
    }

    /// The record keeps a long text cut, so the end that is sent again must not pass for the whole.
    #[test]
    fn an_end_that_is_sent_again_says_that_its_text_was_cut() {
        let mut tasks = task_we_serve(Instant::now());
        let rec = tasks.get_mut(&tid()).expect("the offer opened the record");
        rec.close(TaskEnd::Failed, Instant::now());
        assert_eq!(rec.end_note(), None, "an end with no text has no note");
        rec.set_status_text(Some(&capped("the disk is full")));
        assert_eq!(
            rec.end_note().as_deref(),
            Some("the disk is full"),
            "a text that fits goes out as it was"
        );
        rec.set_status_text(Some(&status_update_params::CappedText {
            truncated: true,
            ..capped("the log is")
        }));
        assert_eq!(
            rec.end_note().as_deref(),
            Some("the log is\n[the rest of this text was cut]"),
            "the peer has no other sign of the cut"
        );
    }

    /// The end that is sent again is longer than the cap by its mark. The peer cuts it at the same
    /// place, so its record holds the text with no mark, and says itself that the text was cut.
    #[test]
    fn a_cut_text_that_is_sent_again_has_1_mark() {
        const MARK: &str = "[the rest of this text was cut]";
        let cap = |raw: &str| status_update_params::capped_text(raw, TASK_STATUS_TEXT_MAX_CHARS);
        let mut tasks = task_we_serve(Instant::now());
        let rec = tasks.get_mut(&tid()).expect("the offer opened the record");
        rec.close(TaskEnd::Failed, Instant::now());
        rec.set_status_text(cap(&"x".repeat(TASK_STATUS_TEXT_MAX_CHARS * 2)).as_ref());
        let sent = rec.end_note().expect("the worker gave a long reason");
        assert_eq!(
            sent.matches(MARK).count(),
            1,
            "the peer would not know of the cut"
        );

        let received = cap(&sent).expect("the text is not blank");
        assert!(received.truncated, "the cut of the first copy got lost");
        assert_eq!(
            received.text.matches(MARK).count(),
            0,
            "the mark is past the cap"
        );
    }

    /// The check-in's text, progress and tag are kept per task, capped, and a check-in
    /// without a tag clears it.
    #[test]
    fn a_check_in_keeps_its_text_progress_and_tag() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        let first = UnixSecs::now();
        let mut waiting = checkin_leg("waits for review", "30", Waiting::User);
        waiting.timestamp = first;
        ingest_inbound(&mut tasks, &waiting);
        let rec = &tasks[&tid()];
        assert_eq!(
            rec.status_text.as_deref(),
            Some("waits for review"),
            "the text of the check-in is kept"
        );
        assert_eq!(
            rec.last_progress,
            Some(progress_of(30)),
            "the progress of the check-in is kept"
        );
        assert!(
            rec.phase.waiting() == Waiting::User,
            "the tag names whom the worker waits on"
        );
        let mut plain = checkin_leg("review done", "40", Waiting::Nobody);
        plain.timestamp = first + Duration::from_secs(5);
        ingest_inbound(&mut tasks, &plain);
        assert!(
            tasks[&tid()].phase.waiting() != Waiting::User,
            "a check-in without the tag clears it"
        );
        let long = "x".repeat(TASK_STATUS_TEXT_MAX_CHARS * 2);
        let mut capped = checkin_leg(&long, "50", Waiting::Nobody);
        capped.timestamp = first + Duration::from_secs(10);
        ingest_inbound(&mut tasks, &capped);
        assert_eq!(
            tasks[&tid()].status_text.as_deref().map(str::len),
            Some(TASK_STATUS_TEXT_MAX_CHARS),
            "the text is capped"
        );
    }

    /// The sender wakes when a check-in moves the progress to another quarter, in
    /// either direction, and not otherwise.
    #[test]
    fn a_check_in_wakes_only_when_the_quarter_moves() {
        let mut tasks = working_task_we_opened(Instant::now());
        let moved =
            |registry: &mut HashMap<TaskId, TaskRecord>, held: Option<u8>, percent: &str| {
                registry
                    .get_mut(&tid())
                    .expect("the test inserted this task earlier")
                    .last_progress = held.map(progress_of);
                receive(registry, &checkin_leg("step", percent, Waiting::Nobody)).leg_news
                    == LegNews::QuarterMoved
            };
        assert!(!moved(&mut tasks, Some(30), "40"), "same quarter");
        assert!(
            !moved(&mut tasks, Some(25), "49"),
            "same quarter at both ends"
        );
        assert!(moved(&mut tasks, Some(24), "25"), "24 to 25 moves up");
        assert!(moved(&mut tasks, Some(60), "45"), "60 to 45 moves down");
        assert!(moved(&mut tasks, Some(99), "100"), "99 to 100 moves up");
        assert!(
            !moved(&mut tasks, None, "0"),
            "the first progress after none"
        );
        assert!(
            !moved(&mut tasks, None, "80"),
            "the first progress after none"
        );
    }

    /// A beat only replays the last progress, so it never moves the quarter.
    #[test]
    fn a_beat_with_a_new_progress_does_not_move_the_quarter() {
        let mut tasks = working_task_we_opened(Instant::now());
        tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier")
            .last_progress = Some(progress_of(10));
        let beat = status_frame(
            TaskState::Working,
            Some(status_update_params::beat_metadata(Some(progress_of(90)))),
        );
        assert!(
            receive(&mut tasks, &beat).leg_news != LegNews::QuarterMoved,
            "a beat never wakes"
        );
    }

    /// An artifact frame for `tid()` from the worker, with the seq `seq`.
    fn artifact_leg(seq: u64) -> Message {
        let mesh = habilis_network::protocol::MeshId::from("test");
        artifact_frame(&status_update_params::artifact_update(
            &mesh,
            &tid(),
            "the result",
            seq,
        ))
    }

    fn artifact_frame(payload: &crate::a2a::TaskArtifactUpdate) -> Message {
        use habilis_network::protocol::{AppFrameParams, MeshId, MessageBody};

        Message::new_app(
            &MeshId::from("test"),
            &Nickname::from("calm-otter"),
            AppFrameParams::new(
                wire::app_tag(wire::ARTIFACT),
                Some(peer_key("worker-bot")),
                None,
                MessageBody::try_new(
                    &serde_json::to_string(payload).expect("a test value serializes to JSON"),
                )
                .expect("a test value serializes to JSON"),
            ),
        )
    }

    /// A delivered result answers what the worker waited on, so a rework that then stalls
    /// raises an alarm that rings, not one filed under `waiting on user`.
    #[test]
    fn an_artifact_clears_what_the_worker_waited_on() {
        let first = UnixSecs::now();
        let mut tasks = working_task_we_opened(Instant::now());
        ingest_inbound(&mut tasks, &waiting_leg(Waiting::User, first));
        assert!(
            tasks[&tid()].phase.waiting() == Waiting::User,
            "the check-in names the user"
        );
        ingest_inbound(&mut tasks, &artifact_leg(next_test_seq()));
        assert!(
            tasks[&tid()].phase.waiting() != Waiting::User,
            "the artifact ends the wait on the user"
        );
    }

    /// The follow-up hands the task back to the worker at dispatch, so the check-in clock runs
    /// again even when the request or its reply is lost.
    #[test]
    fn a_follow_up_resumes_a_task_that_waited_on_input() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        let parked = tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier");
        parked.phase = TaskPhase::InReview;
        super::note_follow_up_sent(
            &mut tasks,
            &tid(),
            &peer_key("calm-otter"),
            (2, later(start, CHECKIN)),
        );
        let resumed = &tasks[&tid()];
        assert_eq!(
            resumed.state(),
            TaskState::Working,
            "the answer resumes the task"
        );
        assert!(
            resumed.phase.review() != Review::Awaiting,
            "nothing waits for a review any more"
        );
        assert_eq!(
            resumed.phase.ball(),
            TaskRole::Receiver,
            "the worker holds the ball"
        );
        assert_eq!(
            super::due_checkins(&mut tasks, CHECKIN, later(start, CHECKIN * 3))
                .0
                .len(),
            1,
            "a worker silent after the answer is overdue 2·X later"
        );
    }

    /// Ingest `frame` as the worker's at `now`, for tests that read the clocks.
    fn ingest_at(tasks: &mut HashMap<TaskId, TaskRecord>, frame: &Message, now: Instant) {
        super::ingest(
            tasks,
            IngestLegParams {
                frame: &authored_by("calm-otter", frame),
                task_id: &tid(),
                mine: false,
                now,
            },
        );
    }

    fn beat_leg(checkin_age_secs: u64, at: UnixSecs) -> Message {
        let extras = status_update_params::BeatExtras {
            checkin_age_secs: Some(checkin_age_secs),
            ..Default::default()
        };
        let mut frame = status_frame(
            TaskState::Working,
            Some(status_update_params::beat_metadata_with_extras(extras)),
        );
        frame.timestamp = at;
        frame
    }

    /// A frame from a member who is not the task's worker is not even remembered: it could move
    /// the sequence or forge the beat that silences the alarm.
    #[test]
    fn a_bystander_frame_changes_nothing_in_the_record() {
        let mut tasks = working_task_we_opened(Instant::now());
        let beat = beat_leg(0, UnixSecs::now());
        let working = checkin_leg("sneaky", "40", Waiting::User);
        for frame in [&beat, &working] {
            super::ingest(
                &mut tasks,
                IngestLegParams {
                    frame: &authored_by("stranger-bot", frame),
                    task_id: &tid(),
                    mine: false,
                    now: Instant::now(),
                },
            );
        }
        let rec = &tasks[&tid()];
        assert!(
            rec.peer_beat.is_none(),
            "a stranger's beat is not the worker's"
        );
        assert_eq!(rec.seqs.taken_in(), 0, "a stranger's seq is not taken in");
        assert!(
            rec.phase.waiting() != Waiting::User,
            "a stranger cannot name whom the worker waits on"
        );
    }

    /// A relay can deliver beat 1 after beat 2; the older one must not shrink the stated age.
    #[test]
    fn a_beat_delivered_late_does_not_replace_a_newer_one() {
        let sent = UnixSecs::now();
        let mut tasks = working_task_we_opened(Instant::now());
        let now = Instant::now();
        ingest_at(
            &mut tasks,
            &beat_leg(90, sent + Duration::from_secs(10)),
            now,
        );
        ingest_at(&mut tasks, &beat_leg(0, sent), now);
        assert_eq!(
            tasks[&tid()]
                .peer_beat
                .and_then(|beat| beat.checkin_age_secs),
            Some(90),
            "the beat sent first is not news"
        );
    }

    /// A check-in that a slow relay delivers after a newer one is dropped whole, so it cannot
    /// postpone the alarm.
    #[test]
    fn a_check_in_delivered_late_does_not_restart_the_clock() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        let newer = later(start, Duration::from_secs(1));
        ingest_at(&mut tasks, &seq_leg(Waiting::Nobody, 2), newer);
        ingest_at(
            &mut tasks,
            &seq_leg(Waiting::Nobody, 1),
            later(start, CHECKIN),
        );
        assert_eq!(
            tasks[&tid()].last_skill_activity,
            newer,
            "the older check-in leaves the clock where the newer one put it"
        );
    }

    /// The age in a beat comes from the peer and has no bound; it must not panic the sender.
    #[test]
    fn an_unbounded_beat_age_cannot_panic_the_alarm() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier")
            .peer_beat = Some(super::PeerBeat {
            checkin_age_secs: Some(u64::MAX),
            at: start,
            sent_at: UnixSecs::now(),
        });
        assert_eq!(
            super::due_checkins(&mut tasks, CHECKIN, later(start, CHECKIN * 2))
                .0
                .len(),
            1,
            "the local age wins over an absurd stated age"
        );
    }

    /// A reconciled reply refreshes the reaper clocks but not the check-in clock, so a sender that
    /// probes more often than 2·X still gets its alarm; only a follow-up restarts it.
    #[test]
    fn a_reconciled_reply_does_not_delay_the_alarm() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        let probe = later(start, CHECKIN);
        super::reconcile_initiator(
            &mut tasks,
            super::ReconcileParams {
                task_id: &tid(),
                peer_key: &peer_key("calm-otter"),
                snapshot: snapshot_at(TaskState::Working, 9),
                now: probe,
                answers_latest: false,
            },
        );
        assert_eq!(
            tasks[&tid()].last_peer_activity,
            probe,
            "the probe still refreshes the reaper clock"
        );
        assert_eq!(
            super::due_checkins(&mut tasks, CHECKIN, later(start, CHECKIN * 2))
                .0
                .len(),
            1,
            "the alarm is due 2·X after the last check-in, whatever the probes"
        );
    }

    /// The alarm says whether the worker never accepted the task.
    #[test]
    fn an_unaccepted_task_is_overdue_as_not_picked_up() {
        let start = Instant::now();
        let mut tasks = HashMap::new();
        open_as_initiator(&mut tasks, start);
        let overdue = super::due_checkins(&mut tasks, CHECKIN, later(start, CHECKIN * 2)).0;
        assert_eq!(
            overdue.first().map(|notice| notice.not_picked_up),
            Some(true),
            "a submitted task is not picked up"
        );
    }
    /// A working status leg for `tid()` at wire time `at`, with a waiting reason
    /// when one is given.
    fn waiting_leg(waiting: Waiting, at: UnixSecs) -> Message {
        let mut frame = status_frame(
            TaskState::Working,
            status_update_params::waiting_metadata(waiting),
        );
        frame.timestamp = at;
        frame
    }

    fn ingest_inbound(registry: &mut HashMap<TaskId, TaskRecord>, frame: &Message) {
        super::ingest(
            registry,
            IngestLegParams {
                frame: &authored_by("calm-otter", frame),
                task_id: &tid(),
                mine: false,
                now: Instant::now(),
            },
        );
    }

    /// A relay can deliver an old status leg hours late. Both the `--waiting-on user`
    /// leg and the plain leg that clears it surface once, so the node records
    /// their ids; their wire time covers the rest. A replay must not set or clear
    /// the reason again, also when the leg shares its second with the clear.
    #[test]
    fn a_replayed_status_leg_does_not_undo_a_newer_waiting_answer() {
        let first = UnixSecs::now();
        let mut tasks = working_task_we_opened(Instant::now());
        // As the node does after it ingests a leg that surfaces.
        let deliver = |registry: &mut HashMap<TaskId, TaskRecord>, frame| {
            ingest_inbound(registry, frame);
        };
        let waiting = waiting_leg(Waiting::User, first);
        let clear_same_second = waiting_leg(Waiting::Nobody, first);
        let clear = waiting_leg(Waiting::Nobody, first + Duration::from_secs(10));
        let waiting_again = waiting_leg(Waiting::User, first + Duration::from_secs(20));

        deliver(&mut tasks, &waiting);
        deliver(&mut tasks, &clear_same_second);
        assert!(
            tasks[&tid()].phase.waiting() != Waiting::User,
            "no waiting question before the leg"
        );
        ingest_inbound(&mut tasks, &waiting);
        assert!(
            tasks[&tid()].phase.waiting() != Waiting::User,
            "a replayed --waiting-on user leg of the same second must not set the flag again"
        );

        deliver(&mut tasks, &clear);
        ingest_inbound(&mut tasks, &waiting);
        assert!(
            tasks[&tid()].phase.waiting() != Waiting::User,
            "a replayed --waiting-on user leg must not set the flag again"
        );

        deliver(&mut tasks, &waiting_again);
        assert!(
            tasks[&tid()].phase.waiting() == Waiting::User,
            "the waiting question is the newest one"
        );
        ingest_inbound(&mut tasks, &clear);
        assert!(
            tasks[&tid()].phase.waiting() == Waiting::User,
            "a replayed older plain leg must not clear the reason"
        );
    }

    /// `ingest` guards the same-second replay itself: a caller that does not
    /// reaches the record of seen legs too.
    #[test]
    fn ingest_alone_ignores_a_same_second_waiting_replay() {
        let at = UnixSecs::now();
        let mut tasks = working_task_we_opened(Instant::now());
        let waiting = waiting_leg(Waiting::User, at);
        let clear = waiting_leg(Waiting::Nobody, at);

        ingest_inbound(&mut tasks, &waiting);
        assert!(
            tasks[&tid()].phase.waiting() == Waiting::User,
            "the waiting question is the one asked"
        );
        ingest_inbound(&mut tasks, &clear);
        assert!(
            tasks[&tid()].phase.waiting() != Waiting::User,
            "the clear leg removes the waiting question"
        );

        ingest_inbound(&mut tasks, &waiting);
        assert!(
            tasks[&tid()].phase.waiting() != Waiting::User,
            "the replayed --waiting-on user leg must not set the flag again"
        );
    }

    /// A working status leg for `tid()` with the seq `seq`, and a waiting reason when one is
    /// given.
    fn seq_leg(waiting: Waiting, seq: u64) -> Message {
        let mut metadata = serde_json::json!({ "mesh:seq": seq });
        if !waiting.is_nobody() {
            metadata["mesh:waiting"] = waiting.as_str().into();
        }
        status_frame(TaskState::Working, Some(metadata))
    }

    /// Two legs sent one after the other: the clear is sent after the waiting leg, but arrives
    /// first. Its seq is higher, so the older waiting leg is dropped and does not restore its
    /// reason.
    #[test]
    fn a_waiting_leg_sent_before_a_clear_does_not_restore_it() {
        let mut tasks = working_task_we_opened(Instant::now());
        let waiting = seq_leg(Waiting::User, 1);
        let clear = seq_leg(Waiting::Nobody, 2);

        ingest_inbound(&mut tasks, &clear);
        ingest_inbound(&mut tasks, &waiting);
        assert!(
            tasks[&tid()].phase.waiting() != Waiting::User,
            "the older waiting leg must not restore its reason after the clear"
        );
    }

    /// The seq decides, not the wire second: a clear that carries the higher seq wins although
    /// its clock puts it a second behind the waiting leg.
    #[test]
    fn a_higher_seq_wins_over_a_later_wire_second() {
        let at = UnixSecs::now();
        let mut tasks = working_task_we_opened(Instant::now());
        let mut waiting = seq_leg(Waiting::User, 1);
        waiting.timestamp = at + Duration::from_secs(1);
        ingest_inbound(&mut tasks, &waiting);
        assert!(
            tasks[&tid()].phase.waiting() == Waiting::User,
            "the waiting question is the one asked"
        );

        let mut clear = seq_leg(Waiting::Nobody, 2);
        clear.timestamp = at;
        ingest_inbound(&mut tasks, &clear);
        assert!(
            tasks[&tid()].phase.waiting() != Waiting::User,
            "the clear with the higher seq must win"
        );
    }

    /// The contract: only a `working` leg carries the reason. A leg for any
    /// other live state clears it, even when it carries `mesh:waiting`.
    #[test]
    fn only_a_working_leg_sets_the_waiting_reason() {
        let first = UnixSecs::now();
        let mut tasks = working_task_we_opened(Instant::now());
        let metadata = || status_update_params::waiting_metadata(Waiting::User);
        let mut leg = status_frame(TaskState::InputRequired, metadata());
        leg.timestamp = first;
        ingest_inbound(&mut tasks, &leg);
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::InputRequired,
            "the task waits for input"
        );
        assert!(
            tasks[&tid()].phase.waiting() != Waiting::User,
            "an input-required leg must not set the reason"
        );
    }

    /// A finished task is frozen: a late `--waiting-on user` leg sets nothing.
    #[test]
    fn a_late_waiting_leg_on_a_finished_task_sets_nothing() {
        let mut tasks = working_task_we_opened(Instant::now());
        ingest_inbound(&mut tasks, &status_frame(TaskState::Completed, None));
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Completed,
            "a leg after the terminal state is ignored"
        );

        ingest_inbound(&mut tasks, &waiting_leg(Waiting::User, UnixSecs::now()));
        assert!(
            tasks[&tid()].phase.waiting() != Waiting::User,
            "the waiting question is cleared after completion"
        );
    }

    /// A beat older than one idle timeout proves nothing about the worker now: a
    /// relay can re-inject it after the worker died, so it cannot enable the alarm.
    #[test]
    fn a_stale_beat_enables_no_alarm() {
        let now = Instant::now();
        let mut tasks = working_task_we_opened(now);
        let mut beat = status_frame(
            TaskState::Working,
            Some(status_update_params::beat_metadata_with_extras(
                status_update_params::BeatExtras {
                    checkin_age_secs: Some(1),
                    ..Default::default()
                },
            )),
        );
        beat.timestamp = UnixSecs::now() - Duration::from_secs(super::task_timeout_secs() + 1);
        ingest_inbound(&mut tasks, &beat);
        assert!(
            tasks[&tid()].peer_beat.is_none(),
            "a replayed beat proves nothing"
        );
    }

    /// A working leg with `mesh:waiting` records the flag, and the next
    /// status leg clears it.
    #[test]
    fn a_status_leg_sets_and_clears_the_waiting_reason() {
        let now = Instant::now();
        let mut tasks = working_task_we_opened(now);
        let ingest_leg = |registry: &mut HashMap<TaskId, TaskRecord>, frame| {
            super::ingest(
                registry,
                IngestLegParams {
                    frame: &authored_by("calm-otter", &frame),
                    task_id: &tid(),
                    mine: false,
                    now,
                },
            );
        };

        let waiting = serde_json::json!({ extensions::META_WAITING: "user" });
        ingest_leg(&mut tasks, status_frame(TaskState::Working, Some(waiting)));
        assert!(
            tasks[&tid()].phase.waiting() == Waiting::User,
            "the waiting question is the one asked"
        );

        ingest_leg(&mut tasks, status_frame(TaskState::Working, None));
        assert!(
            tasks[&tid()].phase.waiting() != Waiting::User,
            "the waiting question is cleared"
        );
    }

    /// A leg on a task that already closed is a replay: a relay delivered an
    /// old frame after the engine forgot its id. It must not surface again, or
    /// agents see `completed` twice and stale `working` text after it.
    #[test]
    fn a_leg_on_a_closed_task_is_a_replay() {
        let now = Instant::now();
        let mut tasks = HashMap::new();
        open_as_initiator(&mut tasks, now);
        tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier")
            .phase = TaskPhase::of_state(TaskState::Completed);
        let late = status_leg(false);
        assert!(
            !receive(&mut tasks, &late).news,
            "a relay can deliver an old frame, and a closed task must not surface it twice"
        );
    }

    /// The record goes 2 min after close, and the replays in the field came
    /// 45 min to 4 h late, so the sweep remembers what it reaped.
    #[test]
    fn a_leg_on_a_reaped_task_is_a_replay() {
        let timeout = Duration::from_mins(2);
        let now = Instant::now();
        let mut tasks = HashMap::new();
        open_as_initiator(&mut tasks, now);
        let rec = tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier");
        rec.phase = TaskPhase::of_state(TaskState::Completed);
        rec.last_activity = now
            .checked_sub(timeout * 2)
            .expect("the test instant is far from the clock origin");

        let mut reaped_ids = closed();
        let (_, reaped) =
            super::sweep_registry(&mut tasks, &mut reaped_ids, now, (timeout, &HashSet::new()));
        assert_eq!(reaped, vec![tid()], "the reaped task list holds the task");
        assert!(tasks.is_empty(), "the registry is empty after the reap");
        let late = status_leg(false);
        assert!(
            !receive_with(&mut tasks, &reaped_ids, &tid(), &late).news,
            "the reap forgets the record but the id list must still catch old frames"
        );
    }

    /// After the sweep reaps a finished task, its own peer can still read it
    /// over gossip, so a peer that missed the terminal event can tell a finished
    /// task from a lost one. A bystander still gets the refusal.
    #[test]
    fn a_reaped_task_is_still_served_to_its_own_peer() {
        use habilis_network::protocol::MeshId;
        use serde_json::json;

        use crate::a2a::a2a_app::A2aApp;
        use crate::a2a::rpc_error::A2aOp;
        use crate::a2a::served::{Served, classify};

        let timeout = Duration::from_mins(2);
        let now = Instant::now();
        let mut app = A2aApp::new();
        open_as_initiator(&mut app.tasks, now);
        let rec = app
            .tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier");
        rec.phase = TaskPhase::of_state(TaskState::Completed);
        rec.last_activity = now
            .checked_sub(timeout * 2)
            .expect("the test instant is far from the clock origin");
        super::sweep_registry(
            &mut app.tasks,
            &mut app.closed_tasks,
            now,
            (timeout, &HashSet::new()),
        );
        assert!(app.tasks.is_empty(), "the app has no tasks after the reap");

        let params = json!({"id": tid().as_str()});
        assert!(
            matches!(
                classify("GetTask", &params, &peer_key("calm-otter"), &app),
                Served::Op(A2aOp::GetTask { .. })
            ),
            "the task's own peer must still be served"
        );
        assert!(
            matches!(
                classify("GetTask", &params, &peer_key("wire-thistle"), &app),
                Served::Reject(_)
            ),
            "another peer must still get task not found"
        );

        let task = rpc_error::get_task(&app, &tid(), &MeshId::from("test"))
            .expect("the test inserted this task earlier");
        assert_eq!(
            task["id"],
            tid().as_str(),
            "the task id is the requested id"
        );
        assert_eq!(
            task["status"]["state"], "TASK_STATE_COMPLETED",
            "the task state is completed"
        );
        assert_eq!(
            task["metadata"]["mesh:peer"], "calm-otter",
            "the task keeps the peer metadata"
        );
    }

    /// The closed set stays bounded: past `cap`, the oldest task is forgotten.
    #[test]
    fn closed_tasks_drop_the_oldest_past_the_cap() {
        let mut closed = super::ClosedTasks::new(2);
        let ids = [
            TaskId::from("550e8400-e29b-41d4-a716-446655440001"),
            TaskId::from("550e8400-e29b-41d4-a716-446655440002"),
            TaskId::from("550e8400-e29b-41d4-a716-446655440003"),
        ];
        for id in &ids {
            closed.insert(
                id.clone(),
                super::ClosedTask {
                    peer_key: peer_key("calm-otter"),
                    peer: Nickname::from("calm-otter"),
                    role: TaskRole::Initiator,
                    end: TaskEnd::Failed,
                    seq: 0,
                    owed: super::OwedEnd::default(),
                },
            );
        }
        assert!(
            closed.get(&ids[0]).is_none(),
            "the oldest closed task is evicted"
        );
        assert!(
            closed.get(&ids[1]).is_some(),
            "the second closed task is kept"
        );
        assert!(
            closed.get(&ids[2]).is_some(),
            "the newest closed task is kept"
        );
    }

    #[test]
    fn the_same_leg_surfaces_once() {
        let now = Instant::now();
        let mut tasks = HashMap::new();
        open_as_initiator(&mut tasks, now);
        let working = status_leg(false);
        assert!(
            receive(&mut tasks, &working).news,
            "the first copy of a leg is news"
        );
        assert!(
            !receive(&mut tasks, &working).news,
            "the second copy of the same leg is a replay"
        );
    }

    /// A new leg on a live task surfaces, and a leg for a task we hold no record of does not: the
    /// initiator opened its record at dispatch, so such a leg is for a task that is not ours.
    #[test]
    fn a_new_leg_surfaces_and_a_leg_for_an_unknown_task_does_not() {
        let now = Instant::now();
        let mut tasks = HashMap::new();
        open_as_initiator(&mut tasks, now);
        receive(&mut tasks, &status_leg(false));
        let fresh = status_leg(false);
        assert!(
            receive(&mut tasks, &fresh).news,
            "a live task must keep surfacing its new legs"
        );
        let unknown = TaskId::from("660e8400-e29b-41d4-a716-446655440000");
        assert!(
            !receive_with(&mut tasks, &closed(), &unknown, &fresh).news,
            "no record means no task of ours, so the leg is not news"
        );
        assert!(
            !tasks.contains_key(&unknown),
            "a leg for an unknown task opens no record"
        );
    }

    /// Receive `frame` as the worker's, with `closed` as the list of reaped tasks.
    fn receive_with(
        tasks: &mut HashMap<TaskId, TaskRecord>,
        closed: &super::ClosedTasks,
        task_id: &TaskId,
        frame: &Message,
    ) -> super::Applied {
        super::apply_leg(
            tasks,
            closed,
            super::Leg {
                task_id,
                peer_key: &peer_key("calm-otter"),
                peer: Some(&Nickname::from("calm-otter")),
                source: super::LegSource::Frame(&authored_by("calm-otter", frame)),
                mine: false,
                now: Instant::now(),
            },
        )
    }

    /// Receive the follow-up message with `seq` from the worker's peer at `now`.
    fn receive_follow_up(
        tasks: &mut HashMap<TaskId, TaskRecord>,
        seq: u64,
        now: Instant,
    ) -> super::Applied {
        super::apply_leg(
            tasks,
            &closed(),
            super::Leg {
                task_id: &tid(),
                peer_key: &peer_key("calm-otter"),
                peer: Some(&Nickname::from("calm-otter")),
                source: super::LegSource::Message {
                    seq,
                    opens_task: false,
                },
                mine: false,
                now,
            },
        )
    }

    /// Receive `frame` as the worker's, for `tid()`, with no task reaped.
    fn receive(tasks: &mut HashMap<TaskId, TaskRecord>, frame: &Message) -> super::Applied {
        receive_with(tasks, &closed(), &tid(), frame)
    }

    /// The record a sender holds once its brief is answered: the task, as an initiator, at
    /// `Submitted`.
    fn open_as_initiator(tasks: &mut HashMap<TaskId, TaskRecord>, now: Instant) {
        tasks.entry(tid()).or_insert_with(|| {
            TaskRecord::open(
                (peer_key("calm-otter"), Nickname::from("calm-otter")),
                TaskRole::Initiator,
                TaskPhase::of_state(TaskState::Submitted),
                now,
            )
        });
    }

    fn leg(kind: LegKind, mine: bool) -> LegInfo<'static> {
        // Leak a fixed peer/task_id for 'static convenience in tests.
        LegInfo {
            task_id: Box::leak(Box::new(tid())),
            peer_key: Box::leak(Box::new(peer_key("calm-otter"))),
            peer: Some(Box::leak(Box::new(Nickname::from("calm-otter")))),
            kind,
            mine,
            news: true,
            wait: Waiting::Nobody,
        }
    }

    /// A leg from a peer who is not the task's counterparty is dropped, whatever
    /// it claims. A lookup by task id alone would apply a bystander's status frame
    /// *as the counterparty's*: `completed` would freeze the record (dropping the
    /// real worker's artifact), `artifact` would park it in review with the
    /// bystander's text, and a `Beat` would refresh the clock the reaper reads,
    /// so any mesh member could keep an abandoned task alive.
    #[test]
    fn a_leg_from_a_non_party_is_dropped() {
        let now = Instant::now();
        let outsider = Box::leak(Box::new(Nickname::from("wire-thistle")));
        let outsider_key = Box::leak(Box::new(peer_key("wire-thistle")));
        let from_outsider = |kind: LegKind| LegInfo {
            task_id: Box::leak(Box::new(tid())),
            peer_key: outsider_key,
            peer: Some(outsider),
            kind,
            mine: false,
            news: true,
            wait: Waiting::Nobody,
        };

        // We are the *initiator* — the side the attack lands on, since an
        // inbound leg is credited to the worker — of a task `calm-otter`
        // accepted.
        let mut tasks = HashMap::new();
        open_as_initiator(&mut tasks, now);
        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::Working), false),
            now,
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "the task is working before the peer clock check"
        );
        let peer_clock = tasks[&tid()].last_peer_activity;

        apply(
            &mut tasks,
            &from_outsider(LegKind::Status(TaskState::Completed)),
            now,
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "a non-party cannot close the task"
        );

        apply(
            &mut tasks,
            &from_outsider(LegKind::Status(TaskState::Canceled)),
            now,
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "a non-party cannot cancel the task"
        );

        apply(&mut tasks, &from_outsider(LegKind::Artifact), now);
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "a non-party cannot park the task in review"
        );
        assert!(
            tasks[&tid()].phase.review() != Review::Awaiting,
            "the review flag is clear before the review"
        );

        let later = now
            .checked_add(Duration::from_mins(30))
            .expect("the test instant cannot overflow");
        apply(&mut tasks, &from_outsider(LegKind::Beat), later);
        assert_eq!(
            tasks[&tid()].last_peer_activity,
            peer_clock,
            "a non-party's beat cannot refresh the reaper's clock"
        );

        // The real counterparty still drives it.
        apply(&mut tasks, &leg(LegKind::Artifact, false), now);
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::InputRequired,
            "the task waits for review"
        );
        assert!(
            tasks[&tid()].phase.review() == Review::Awaiting,
            "the review flag is set"
        );
        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::Completed), false),
            now,
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Completed,
            "the approval completes the task"
        );
    }

    /// The registry a remote peer can mint into is bounded, per peer first.
    ///
    /// A `SendMessage` with no taskId skips the party check, mints a record and
    /// pushes a surfaced event, at whatever rate the caller manages. The
    /// per-peer quota is what keeps a
    /// flooder from locking everyone else out, so this checks that an honest
    /// peer is still admitted while the flooder is refused.
    #[test]
    fn a_peer_cannot_mint_tasks_without_bound() {
        use super::{Admission, admit_new_task};
        let flooder = peer_key("wire-thistle");
        let honest = peer_key("calm-otter");
        let mut tasks = HashMap::new();
        let now = Instant::now();

        let mut open = |peer_key: &AuthorKey, index: usize| {
            let task_id = TaskId::from(format!("550e8400-e29b-41d4-a716-{index:012}").as_str());
            apply(
                &mut tasks,
                &LegInfo {
                    task_id: &task_id,
                    peer_key,
                    peer: Some(&Nickname::from("a-peer")),
                    kind: LegKind::Offer,
                    mine: false,
                    news: true,
                    wait: Waiting::Nobody,
                },
                now,
            );
            task_id
        };

        let mut minted = Vec::new();
        for index in 0..tuning::TASKS_PER_PEER_CAP {
            minted.push(open(&flooder, index));
        }

        assert_eq!(
            admit_new_task(&tasks, &flooder),
            Admission::PeerAtCap,
            "the flooder is refused at the peer cap"
        );
        assert_eq!(
            admit_new_task(&tasks, &honest),
            Admission::Ok,
            "one peer's flood must not lock another peer out"
        );

        // The quota counts live tasks, so finished ones free it again — an
        // orchestrator running many short tasks with one worker is not a
        // flooder, and must not be treated as one.
        tasks
            .get_mut(&minted[0])
            .expect("the test inserted this task earlier")
            .phase = TaskPhase::of_state(TaskState::Completed);
        assert_eq!(
            admit_new_task(&tasks, &flooder),
            Admission::Ok,
            "a new task is admitted under the cap"
        );
    }

    /// A task the sweep cancels survives that same sweep.
    ///
    /// Both passes read one `now`. If the expiry pass set `Canceled` without
    /// touching `last_activity`, the GC's filter (terminal, and idle past the
    /// timeout) would match every record it had just cancelled, by
    /// construction: the task would fire `task_timeout` and then vanish, so the
    /// next `GetTask` would mint it live again and the worker's own
    /// `a2a artifact` for it would fail as an unknown task.
    #[test]
    fn a_task_cancelled_by_the_sweep_is_not_reaped_in_the_same_pass() {
        let timeout = Duration::from_mins(2);
        let now = Instant::now();
        let mut tasks = HashMap::new();
        apply(&mut tasks, &leg(LegKind::Offer, false), now);
        // A peer idle well past the debounce.
        let rec = tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier");
        rec.last_peer_activity = now.checked_sub(timeout * 2).expect("test clock");

        let (expired, reaped) =
            super::sweep_registry(&mut tasks, &mut closed(), now, (timeout, &HashSet::new()));

        assert_eq!(expired.len(), 1, "the idle task is cancelled");
        assert!(
            reaped.is_empty(),
            "the cancel needs one more pass to be seen before the record disappears"
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Canceled,
            "the record is retained, frozen terminal, for the dedup window"
        );

        // It reaps once it has actually been terminal for the window.
        let later = now.checked_add(timeout * 2).expect("test clock");
        let (still_live, now_reaped) =
            super::sweep_registry(&mut tasks, &mut closed(), later, (timeout, &HashSet::new()));
        assert!(
            still_live.is_empty(),
            "a terminal record is not re-cancelled"
        );
        assert_eq!(now_reaped, vec![tid()], "the reaped id is the stale task");
        assert!(tasks.is_empty(), "and the registry stays bounded");
    }

    /// The reaper reads the peer's clock, so our own beats cannot hold a task
    /// whose counterparty went silent. Both sides beat since the task
    /// heartbeat, and on the shared `last_activity` a dead worker's task stayed
    /// live for as long as the initiator's daemon kept beating it.
    #[test]
    fn own_beats_do_not_hold_off_the_reaper() {
        let timeout = Duration::from_mins(2);
        let now = Instant::now();
        let long_ago = now.checked_sub(timeout * 2).expect("test clock");
        let mut tasks = HashMap::new();
        open_as_initiator(&mut tasks, long_ago);
        // Our daemon beat a moment ago; the worker, which beats, has said
        // nothing since.
        let rec = tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier");
        rec.last_activity = now;

        let (expired, _) =
            super::sweep_registry(&mut tasks, &mut closed(), now, (timeout, &HashSet::new()));
        assert_eq!(
            expired.len(),
            1,
            "a silent peer times out despite our beats"
        );

        // A beat from the peer keeps it live.
        let mut beaten = HashMap::new();
        open_as_initiator(&mut beaten, long_ago);
        apply(&mut beaten, &leg(LegKind::Beat, false), now);
        let (still_live, _) =
            super::sweep_registry(&mut beaten, &mut closed(), now, (timeout, &HashSet::new()));
        assert!(still_live.is_empty(), "the peer's beat keeps the task live");
    }

    /// An RPC `Task` snapshot is reconciled only from the task's own worker.
    ///
    /// The receive path already proves the response answers a call we made to
    /// that peer, and a call to *anyone* is not enough: one reply naming another
    /// peer's task id must not drive it terminal (`rec.peer` still reads the
    /// honest worker, so nothing would record who killed it), and a non-terminal
    /// snapshot must not refresh `last_activity`, which would hold any of our
    /// tasks off the reaper for as long as the caller kept answering.
    #[test]
    fn a_returned_task_is_reconciled_only_from_its_own_worker() {
        let now = Instant::now();
        let mut tasks = HashMap::new();
        open_as_initiator(&mut tasks, now);
        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::Working), false),
            now,
        );
        let before = tasks[&tid()].last_activity;

        let reconcile = |registry: &mut HashMap<TaskId, TaskRecord>, peer: &str, state, when| {
            super::reconcile_initiator(
                registry,
                super::ReconcileParams {
                    task_id: &tid(),
                    peer_key: &peer_key(peer),
                    snapshot: snapshot_at(state, 9),
                    now: when,
                    answers_latest: false,
                },
            );
        };

        let later = now
            .checked_add(Duration::from_mins(5))
            .expect("the test instant cannot overflow");
        reconcile(&mut tasks, "wire-thistle", TaskState::Failed, later);
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "another peer's answer cannot drive our task terminal"
        );
        assert_eq!(
            tasks[&tid()].last_activity,
            before,
            "nor hold it off the reaper by refreshing its activity clock"
        );
        assert_eq!(
            tasks[&tid()].last_peer_activity,
            before,
            "nor refresh the reaper's own clock"
        );

        // The real worker's snapshot is still reconciled.
        reconcile(&mut tasks, "calm-otter", TaskState::Failed, later);
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Failed,
            "the real worker holds the task, so its snapshot is the one that may close it"
        );
    }

    /// A second `Offer` on a live task id from a different peer must not
    /// re-point the record: the id is the attacker's only handle, and the offer
    /// arm is the one place `leg.peer` was ever read.
    #[test]
    fn a_foreign_offer_does_not_rebind_a_live_task() {
        let now = Instant::now();
        let mut tasks = HashMap::new();
        apply(&mut tasks, &leg(LegKind::Offer, false), now);

        apply(
            &mut tasks,
            &LegInfo {
                task_id: Box::leak(Box::new(tid())),
                peer_key: Box::leak(Box::new(peer_key("wire-thistle"))),
                peer: Some(Box::leak(Box::new(Nickname::from("wire-thistle")))),
                kind: LegKind::Offer,
                mine: false,
                news: true,
                wait: Waiting::Nobody,
            },
            now,
        );

        assert_eq!(
            tasks[&tid()].peer,
            Nickname::from("calm-otter"),
            "the counterparty is fixed at record creation"
        );
    }

    /// What one tick raises for several tasks comes out oldest task first, in every run. 20 tasks
    /// come out of a map in this order by chance never.
    #[test]
    fn the_timers_visit_the_tasks_in_the_order_they_opened() {
        let start = Instant::now();
        let step = Duration::from_millis(1);
        let made: Vec<TaskId> = (0..20).map(|_| TaskId::random()).collect();
        let mut tasks = HashMap::new();
        for (task_id, age) in made.iter().zip(0_u32..) {
            let record = TaskRecord::open(
                (peer_key("calm-otter"), Nickname::from("calm-otter")),
                TaskRole::Initiator,
                TaskPhase::Offered,
                start + step * age,
            );
            tasks.insert(task_id.clone(), record);
        }

        let hour = Duration::from_hours(1);
        let (overdue, _) = super::due_checkins(&mut tasks, hour, start + hour * 3);
        let alarmed: Vec<TaskId> = overdue.into_iter().map(|notice| notice.task_id).collect();
        assert_eq!(alarmed, made, "the alarms of one tick");

        let (expired, _) = super::sweep_registry(
            &mut tasks,
            &mut closed(),
            start + hour * 3,
            (hour, &HashSet::new()),
        );
        let timed_out: Vec<TaskId> = expired.into_iter().map(|(task_id, _)| task_id).collect();
        assert_eq!(timed_out, made, "the timeouts of one sweep");

        let (_, reaped) = super::sweep_registry(
            &mut tasks,
            &mut closed(),
            start + hour * 6,
            (hour, &HashSet::new()),
        );
        assert_eq!(reaped, made, "the tasks one sweep forgets");
    }

    /// The graceful-`Left` cancel pass hits exactly the departed peer's live
    /// tasks: another peer's task and an already-terminal record with the
    /// departed peer are both untouched.
    #[test]
    fn peer_left_cancels_only_that_peers_live_tasks() {
        let now = Instant::now();
        let departed = peer_key("calm-otter");
        let offer = |task_id: &'static str, peer: &'static str| LegInfo {
            task_id: Box::leak(Box::new(TaskId::from(task_id))),
            peer_key: Box::leak(Box::new(peer_key(peer))),
            peer: Some(Box::leak(Box::new(Nickname::from(peer)))),
            kind: LegKind::Offer,
            mine: false,
            news: true,
            wait: Waiting::Nobody,
        };
        let live_id = "550e8400-e29b-41d4-a716-446655440001";
        let staying_id = "550e8400-e29b-41d4-a716-446655440002";
        let done_id = "550e8400-e29b-41d4-a716-446655440003";

        let mut tasks = HashMap::new();
        apply(&mut tasks, &offer(live_id, "calm-otter"), now);
        apply(&mut tasks, &offer(staying_id, "drift-oak"), now);
        apply(&mut tasks, &offer(done_id, "calm-otter"), now);
        tasks
            .get_mut(&TaskId::from(done_id))
            .expect("the test inserted this task earlier")
            .phase = TaskPhase::of_state(TaskState::Completed);

        let out = crate::emission::Output::silent();
        super::fail_tasks_for_departed_peer(&mut tasks, (&departed, &HashSet::new()), &out);

        assert_eq!(
            tasks[&TaskId::from(live_id)].state(),
            TaskState::Canceled,
            "the departed peer's live task is canceled"
        );
        assert!(
            !tasks[&TaskId::from(staying_id)].state().is_terminal(),
            "another peer's task is untouched"
        );
        assert_eq!(
            tasks[&TaskId::from(done_id)].state(),
            TaskState::Completed,
            "a terminal record is frozen, not rewritten to canceled"
        );
    }

    /// A worker's OWN echoed artifact leg carries a **sealed** body on a
    /// passworded mesh, so nothing may recover the task id by re-parsing it.
    /// Threading the id into `ingest` means the self-echo still advances the
    /// record to `input-required` (not stuck `working`); and the app surfaces
    /// the *plaintext* logical frame (never the sealed wire body), so its JSON
    /// render never panics on a missing task id.
    #[test]
    fn own_sealed_artifact_echo_advances_and_renders_without_panic() {
        use habilis_network::protocol::{AppFrameParams, MeshId, Message, MessageBody};

        let mut tasks = HashMap::new();
        let now = Instant::now();
        let task_id = tid();
        let mesh = MeshId::from("test");

        // Worker receives the offer (⇒ Receiver) and commits to `working`.
        apply(&mut tasks, &leg(LegKind::Offer, false), now);
        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::Working), true),
            now,
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "the task keeps working after the echoed artifact"
        );

        // The worker's own echoed artifact leg: directed, body is a sealed
        // ciphertext stand-in that does not parse as a `TaskArtifactUpdate`.
        let sealed = Message::new_app(
            &mesh,
            &Nickname::from("worker-bot"),
            AppFrameParams::new(
                wire::app_tag(wire::ARTIFACT),
                Some(peer_key("calm-otter")),
                None,
                MessageBody::try_new("sealed-ciphertext-stand-in").expect("valid body"),
            ),
        );
        assert!(
            status_update_params::frame_task_id(&sealed).is_none(),
            "a sealed body yields no parseable task id — the condition under test"
        );

        // ②: the self-echo still advances the record (id threaded, not parsed).
        super::ingest(
            &mut tasks,
            IngestLegParams {
                frame: &authored_by("worker-bot", &sealed),
                task_id: &task_id,
                mine: true,
                now,
            },
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::InputRequired,
            "the worker's own artifact echo must park the task for review"
        );
        assert!(
            tasks[&tid()].phase.review() == Review::Awaiting,
            "the task is parked for review"
        );

        // ①: the app surfaces the *plaintext* logical frame it built (the same
        // `task_id`, unsealed), so rendering that self-echo as JSON must not
        // panic and must carry the id.
        let payload = status_update_params::artifact_update(&mesh, &task_id, "result text", 1);
        let plaintext = Message::new_app(
            &mesh,
            &Nickname::from("worker-bot"),
            AppFrameParams::new(
                wire::app_tag(wire::ARTIFACT),
                Some(peer_key("calm-otter")),
                None,
                MessageBody::try_new(&serde_json::to_string(&payload).expect("payload serializes"))
                    .expect("valid body"),
            ),
        );
        let line = crate::emission::event_json(&crate::emission::OutputEvent::Task {
            message: Box::new(plaintext.sign(&Identity::generate()).authored()),
            is_self: true,
            to_name: None,
            news: LegNews::Quiet,
        })
        .expect("a task event renders a JSON line");
        let parsed: serde_json::Value = serde_json::from_str(&line).expect("valid JSON");
        assert_eq!(
            parsed["task_id"],
            task_id.as_str(),
            "the frame names the task"
        );
        assert_eq!(parsed["self"], true, "the frame is marked self");
    }

    /// The **ingest contract** for a worker's own status leg: a sealed body is a
    /// no-op, a plaintext one advances the record. Only STATUS legs read their
    /// state out of the body, which is why only they are at risk — the artifact
    /// leg needs nothing from it.
    ///
    /// If a sealed leg reached `ingest`, the parse would fail, `ingest` would
    /// return before `apply`, and a worker's own `completed` would never reach
    /// its own record. The worker is the A2A *server*, so `GetTask` — served from
    /// that record — would keep answering `working` for an approved task, and
    /// `tick_task_sweep` would later reap it, firing `task_timeout` and
    /// broadcasting a `canceled` for finished work.
    ///
    /// This pins `ingest`, **not** its callers: it calls `ingest` directly. The
    /// caller contract — `broadcast_directed_frame` passing the plaintext twin it
    /// already builds — is pinned at integration level, where a caller regression
    /// is actually observable.
    #[test]
    fn own_status_echo_completes_the_workers_own_record() {
        use habilis_network::protocol::{AppFrameParams, MeshId, Message, MessageBody};

        let mesh = MeshId::from("test");
        let task_id = tid();
        let now = Instant::now();

        // The worker's own status leg, as the plaintext twin (`sealed: false`)
        // or as the wire frame the addressee alone can read (`sealed: true`).
        let status_frame = |state: TaskState, sealed: bool| {
            let body = if sealed {
                "sealed-ciphertext-stand-in".to_owned()
            } else {
                let payload = status_update_params::status_update(
                    &mesh,
                    status_update_params::StatusUpdateParams::new(&task_id, state),
                );
                serde_json::to_string(&payload).expect("payload serializes")
            };
            Message::new_app(
                &mesh,
                &Nickname::from("worker-bot"),
                AppFrameParams::new(
                    wire::app_tag(wire::STATUS),
                    Some(peer_key("calm-otter")),
                    None,
                    MessageBody::try_new(&body).expect("valid body"),
                ),
            )
        };
        let ingest_own = |tasks: &mut HashMap<_, _>, frame: &Message| {
            super::ingest(
                tasks,
                IngestLegParams {
                    frame: &authored_by("worker-bot", frame),
                    task_id: &task_id,
                    mine: true,
                    now,
                },
            );
        };

        // Worker receives the offer (⇒ Receiver) and drives itself to `working`.
        let mut tasks = HashMap::new();
        apply(&mut tasks, &leg(LegKind::Offer, false), now);
        ingest_own(&mut tasks, &status_frame(TaskState::Working, false));
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "the task keeps working after the unreadable frame"
        );

        // The wire frame is unreadable to its own sender: ingesting *that* is
        // the bug, and it must stay a no-op rather than silently half-advance.
        ingest_own(&mut tasks, &status_frame(TaskState::Completed, true));
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "a sealed body carries no state — the caller must ingest the plaintext twin"
        );

        // The plaintext twin closes the worker's own record.
        ingest_own(&mut tasks, &status_frame(TaskState::Completed, false));
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Completed,
            "the plaintext twin carries the state that the sealed body hides"
        );
        assert!(
            tasks[&tid()].state().is_terminal(),
            "the completed task is terminal"
        );

        // And so the idle sweep passes it over, however long it sits there.
        // This is `tick_task_sweep`'s expiry predicate, verbatim.
        let timeout = Duration::from_secs(task_record::task_timeout_secs());
        let rec = tasks.get_mut(&tid()).expect("the record is live");
        rec.last_peer_activity = now.checked_sub(10 * timeout).expect("in range");
        let expired =
            !rec.state().is_terminal() && now.duration_since(rec.last_peer_activity) > timeout;
        assert!(
            !expired,
            "a completed task is never swept, so it never emits a spurious task_timeout"
        );
    }

    /// Drive the happy-path lifecycle from the initiator's view and assert
    /// the A2A state + ball-owner at each step: offer → working (accept) →
    /// input-required (question) → answer → artifact (result, review park) →
    /// completed (confirm).
    #[test]
    fn initiator_happy_path_states_and_ball() {
        let mut tasks = HashMap::new();
        let now = Instant::now();

        open_as_initiator(&mut tasks, now);
        let rec = &tasks[&tid()];
        assert_eq!(rec.role, TaskRole::Initiator, "the initiator role is set");
        assert_eq!(
            rec.state(),
            TaskState::Submitted,
            "the new task is submitted"
        );
        assert_eq!(
            rec.phase.ball(),
            TaskRole::Receiver,
            "a fresh offer waits on the worker to accept it"
        );

        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::Working), false),
            now,
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "the worker's accept moves the task out of submitted"
        );
        assert_eq!(
            tasks[&tid()].phase.ball(),
            TaskRole::Receiver,
            "the worker is busy, so the initiator has nothing to do yet"
        );

        // Worker asks a question → input-required, ball flips to me.
        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::InputRequired), false),
            now,
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::InputRequired,
            "the task waits for input"
        );
        assert_eq!(
            tasks[&tid()].phase.ball(),
            TaskRole::Initiator,
            "the worker asked a question, so only the initiator can move the task on"
        );
        assert!(
            tasks[&tid()].phase.review() != Review::Awaiting,
            "the review flag is clear"
        );

        // My answer resumes the work and hands the ball back.
        apply(&mut tasks, &leg(LegKind::Text, true), now);
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "the task resumes working"
        );
        assert_eq!(
            tasks[&tid()].phase.ball(),
            TaskRole::Receiver,
            "the initiator answered, so the worker acts again"
        );

        // The result parks the task for my review.
        apply(&mut tasks, &leg(LegKind::Artifact, false), now);
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::InputRequired,
            "the task waits for input"
        );
        assert!(
            tasks[&tid()].phase.review() == Review::Awaiting,
            "the review flag is set"
        );
        assert_eq!(
            tasks[&tid()].phase.ball(),
            TaskRole::Initiator,
            "a returned result waits for the initiator to review it"
        );

        // My approval message resumes the worker...
        apply(&mut tasks, &leg(LegKind::Text, true), now);
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "the task resumes working"
        );
        assert_eq!(
            tasks[&tid()].phase.ball(),
            TaskRole::Receiver,
            "the confirm sends the worker back to work"
        );

        // ...and the *worker* authors the terminal `completed` (native A2A).
        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::Completed), false),
            now,
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Completed,
            "the worker's final status closes the task"
        );
    }

    /// The legs of a worker are ordered by their seq, so a `completed` that arrives before the
    /// accept is the newest leg: the task ends completed, and the accept that comes after it is
    /// dropped. A decline is a different leg, and lands as before.
    #[test]
    fn a_completed_leg_that_overtakes_the_accept_closes_the_task() {
        let start = Instant::now();
        let mut tasks = HashMap::new();
        open_as_initiator(&mut tasks, start);
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Submitted,
            "the worker has not answered yet"
        );

        let done = status_frame(
            TaskState::Completed,
            Some(serde_json::json!({ "mesh:seq": 3 })),
        );
        assert!(
            receive(&mut tasks, &done).news,
            "the newest leg applies, whatever came before it"
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Completed,
            "the receiver does not demand an accept first"
        );
        assert!(
            !receive(&mut tasks, &seq_leg(Waiting::Nobody, 2)).news,
            "the accept that comes after the result is dropped"
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Completed,
            "a dropped accept does not reopen the task"
        );

        let mut declined = HashMap::new();
        open_as_initiator(&mut declined, start);
        apply(
            &mut declined,
            &leg(LegKind::Status(TaskState::Failed), false),
            start,
        );
        assert_eq!(
            declined[&tid()].state(),
            TaskState::Failed,
            "a decline is a different leg from a close, so it must still land"
        );
    }

    /// A beat that a relay delivers late must not show an older progress than the check-in it
    /// overtook, and the check-in it overtook must not undo what a newer beat showed.
    #[test]
    fn the_progress_shown_comes_from_the_highest_seq() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        let beat = |seq: u64, percent: u8| {
            let mut metadata =
                status_update_params::beat_metadata_with_extras(status_update_params::BeatExtras {
                    progress: Some(progress_of(percent)),
                    seq: Some(seq),
                    ..Default::default()
                });
            metadata["mesh:seq"] = seq.into();
            status_frame(TaskState::Working, Some(metadata))
        };
        let checkin = |seq: u64, percent: &str| {
            status_frame(
                TaskState::Working,
                Some(status_update_params::status_metadata(
                    Waiting::Nobody,
                    Some(percent.parse().expect("the test passes a percentage")),
                    seq,
                )),
            )
        };

        receive(&mut tasks, &checkin(5, "60"));
        receive(&mut tasks, &beat(3, 20));
        assert_eq!(
            tasks[&tid()].shown_progress,
            Some(progress_of(60)),
            "a delayed beat at 20 % must not overwrite the check-in at 60 %"
        );

        receive(&mut tasks, &beat(6, 70));
        assert_eq!(
            tasks[&tid()].shown_progress,
            Some(progress_of(70)),
            "a beat of a higher seq repairs a check-in that never arrived"
        );
        receive(&mut tasks, &checkin(6, "65"));
        assert_eq!(
            tasks[&tid()].shown_progress,
            Some(progress_of(70)),
            "a check-in that a newer beat overtook does not undo what the beat showed"
        );
        assert_eq!(
            tasks[&tid()].last_progress,
            Some(progress_of(65)),
            "the wake still compares against the check-ins"
        );
        assert_eq!(
            tasks[&tid()].seqs.taken_in(),
            6,
            "a beat never advances the sequence of legs"
        );
    }

    /// A task that ends waits on no one and asks for no review, whichever leg or snapshot
    /// ended it.
    #[test]
    fn a_task_that_ends_clears_the_wait_and_the_review() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        {
            let rec = tasks
                .get_mut(&tid())
                .expect("the test inserted this task earlier");
            rec.phase = TaskPhase::InReview;
        }
        receive(&mut tasks, &status_frame(TaskState::Completed, None));
        let rec = &tasks[&tid()];
        assert_eq!(
            rec.state(),
            TaskState::Completed,
            "the worker closed the task"
        );
        assert!(
            rec.phase.review() != Review::Awaiting,
            "the review flag goes with the end"
        );
        assert!(
            rec.phase.waiting() != Waiting::User,
            "the wait on the user goes with the end"
        );

        let mut snapshot = working_task_we_opened(start);
        snapshot
            .get_mut(&tid())
            .expect("the test inserted this task earlier")
            .phase = TaskPhase::Working(WorkWait::OnUser);
        super::reconcile_initiator(
            &mut snapshot,
            super::ReconcileParams {
                task_id: &tid(),
                peer_key: &peer_key("calm-otter"),
                snapshot: snapshot_at(TaskState::Failed, 9),
                now: start,
                answers_latest: false,
            },
        );
        assert!(
            snapshot[&tid()].phase.waiting() != Waiting::User,
            "a terminal snapshot clears the wait as well"
        );
    }

    /// The cancel that the canceller records at the call is an end that this node owes. If the leg
    /// never reaches the worker, the owed end sends it again when the worker beats, and the end
    /// must carry the seq of that leg: a seq that the worker already holds is dropped as no news.
    #[test]
    fn the_cancel_recorded_at_the_call_keeps_the_seq_of_its_leg_for_the_owed_end() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        {
            let rec = tasks
                .get_mut(&tid())
                .expect("the test inserted this task earlier");
            // The leg of the cancel took seq 5 when it was built; the record shows seq 4 until it
            // has been delivered.
            rec.seqs = SeqLedger::at((5, 4), 0);
        }

        super::record_own_cancel(&mut tasks, &tid(), start);

        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Canceled,
            "the cancel is in the record at the call"
        );
        let owed = vec![(tid(), peer_key("calm-otter"))];
        assert_eq!(
            super::owed_end_legs(&tasks, &closed(), &owed),
            vec![bare_end(TaskState::Canceled, 5)],
            "the end that is sent again carries the seq of the cancel that the worker missed"
        );
    }

    /// A local cancel runs through `apply`, not through the ingestion path. If the cancel is not
    /// delivered, the record stays, and its answer must not say that a canceled task waits.
    #[test]
    fn a_local_cancel_clears_the_wait_on_the_user() {
        let now = Instant::now();
        let mut tasks = HashMap::new();
        apply(&mut tasks, &leg(LegKind::Offer, true), now);
        let rec = tasks.get_mut(&tid()).expect("the offer opened the record");
        rec.phase = TaskPhase::Working(WorkWait::OnUser);

        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::Canceled), true),
            now,
        );

        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Canceled,
            "the leg of our own cancel closed the task"
        );
        assert!(
            tasks[&tid()].phase.waiting() != Waiting::User,
            "a canceled task waits for nothing"
        );
    }

    /// The timeout sweep cancels a task straight in the record, not through a leg. A canceled task
    /// waits for nothing, so its record must not keep the wait either.
    #[test]
    fn a_timeout_sweep_clears_the_wait_of_the_task_it_cancels() {
        let timeout = Duration::from_mins(2);
        let now = Instant::now();
        let day_ago = now
            .checked_sub(Duration::from_hours(25))
            .expect("the test instant is far from the clock origin");
        let mut tasks = HashMap::new();
        apply(&mut tasks, &leg(LegKind::Offer, false), day_ago);
        let rec = tasks.get_mut(&tid()).expect("the offer opened the record");
        rec.phase = TaskPhase::Working(WorkWait::OnUser);

        let (expired, _) =
            super::sweep_registry(&mut tasks, &mut closed(), now, (timeout, &HashSet::new()));

        assert_eq!(expired.len(), 1, "the sweep canceled the one silent task");
        assert!(
            tasks[&tid()].phase.waiting() != Waiting::User,
            "a task that the sweep canceled waits for nothing"
        );
    }

    /// The same rule for the task of a peer that left: the cancel is written in the record, and the
    /// answer must not show the wait for it.
    #[test]
    fn a_peer_that_left_takes_the_wait_of_its_task_with_it() {
        let now = Instant::now();
        let mut tasks = HashMap::new();
        apply(&mut tasks, &leg(LegKind::Offer, false), now);
        let rec = tasks.get_mut(&tid()).expect("the offer opened the record");
        rec.phase = TaskPhase::Working(WorkWait::OnUser);

        let out = crate::emission::Output::silent();
        super::fail_tasks_for_departed_peer(
            &mut tasks,
            (&peer_key("calm-otter"), &HashSet::new()),
            &out,
        );

        assert!(
            tasks[&tid()].phase.waiting() != Waiting::User,
            "a task of a peer that left waits for nothing"
        );
    }

    /// A message of nothing but whitespace is no text: the reminder repeats none.
    #[test]
    fn a_blank_unanswered_text_is_not_repeated() {
        let start = Instant::now();
        let mut tasks = task_we_serve(start);
        tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier")
            .unanswered = Some(Unanswered {
            text: "  \n \t ".to_owned(),
            truncated: false,
            has_file: false,
            brief: true,
        });
        let reminders = super::due_checkins(&mut tasks, CHECKIN, later(start, CHECKIN)).1;
        assert_eq!(
            reminders.first().map(|due| due.text.clone()),
            Some(None),
            "a blank text would be an empty body"
        );
    }

    /// A worker that was parked for review may send a corrected result, or ask another question,
    /// before any follow-up: the sender takes it in, and the review stands.
    #[test]
    fn a_worker_in_review_can_send_another_result_or_question() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        assert!(
            receive(&mut tasks, &artifact_leg(next_test_seq())).news,
            "the first result parks the task"
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::InputRequired,
            "the task waits for the review"
        );

        assert!(
            receive(&mut tasks, &artifact_leg(next_test_seq())).news,
            "a corrected result surfaces, though no follow-up came between the two"
        );
        assert!(
            tasks[&tid()].phase.review() == Review::Awaiting,
            "the review stands for the new result"
        );
        assert!(
            receive(&mut tasks, &status_frame(TaskState::InputRequired, None)).news,
            "a question after the result surfaces too"
        );
        assert!(
            tasks[&tid()].phase.review() != Review::Awaiting,
            "a question leaves nothing to approve"
        );
    }

    /// A clock that runs a minute ahead is healthy even when the idle timeout is a few seconds,
    /// and one far ahead is not; a clock behind by more than the timeout is stale.
    #[test]
    fn the_clock_tolerance_has_a_floor() {
        let now = UnixSecs::now();
        let ahead = |secs: u64| now + Duration::from_secs(secs);
        assert_eq!(
            super::skew_between(ahead(60), now, 3),
            None,
            "a minute ahead is inside the floor, whatever the idle timeout"
        );
        assert_eq!(
            super::skew_between(ahead(600), now, 3),
            Some(super::ClockSkew::Ahead),
            "ten minutes ahead is beyond it"
        );
        assert_eq!(
            super::skew_between(now - Duration::from_secs(10), now, 3),
            Some(super::ClockSkew::Behind),
            "older than the idle timeout is stale, as before"
        );
    }

    /// A beat of the worker that repeats a seq above the one taken in shows a leg that never
    /// arrived: the sender asks the worker for its task, once while the ask is in flight, and
    /// never for a seq it already holds.
    #[test]
    fn a_beat_that_shows_a_lost_leg_asks_once() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier")
            .seqs = SeqLedger::at((0, 0), 2);
        let beat = beat_with_progress(10, 5);

        assert!(
            receive(&mut tasks, &beat).action == Some(super::LegAction::Ask),
            "a beat at seq 5 shows legs after seq 2"
        );
        assert!(
            receive(&mut tasks, &beat).action != Some(super::LegAction::Ask),
            "the same seq is asked about once"
        );
        assert!(
            receive(&mut tasks, &beat_with_progress(10, 6)).action != Some(super::LegAction::Ask),
            "a higher seq waits for the ask in flight"
        );
        assert!(
            receive(&mut tasks, &beat_with_progress(10, 2)).action != Some(super::LegAction::Ask),
            "a beat at the seq that is held shows nothing lost"
        );
        assert_eq!(
            tasks[&tid()].seqs.taken_in(),
            2,
            "the question alone does not move the sequence"
        );
    }

    /// Only the sender of an open task asks: a worker takes nothing from a beat of its sender, and
    /// a finished task needs no question.
    #[test]
    fn only_the_sender_of_an_open_task_asks_for_a_lost_leg() {
        let start = Instant::now();
        let mut worker = task_we_serve(start);
        assert!(
            receive(&mut worker, &beat_with_progress(10, 9)).action != Some(super::LegAction::Ask),
            "a worker asks no one"
        );
        let mut ended = working_task_we_opened(start);
        ended
            .get_mut(&tid())
            .expect("the test inserted this task earlier")
            .close(TaskEnd::Failed, start);
        assert!(
            receive(&mut ended, &beat_with_progress(10, 9)).action != Some(super::LegAction::Ask),
            "a task that is over asks nothing"
        );
    }

    /// A snapshot that is ahead of the record stands for the legs that were lost: its state,
    /// progress and text are taken in, and its seq counts as taken in. One that is not ahead
    /// changes nothing but the reaper's clocks.
    #[test]
    fn a_snapshot_ahead_of_the_record_stands_for_the_lost_legs() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        let snapshot = |seq: u64, percent: u8, text: &str| super::Snapshot {
            progress: Some(progress_of(percent)),
            text: Some(capped(text)),
            ..snapshot_at(TaskState::Working, seq)
        };
        let reconcile = |registry: &mut HashMap<TaskId, TaskRecord>, stated| {
            super::reconcile_initiator(
                registry,
                super::ReconcileParams {
                    task_id: &tid(),
                    peer_key: &peer_key("calm-otter"),
                    snapshot: stated,
                    now: start,
                    answers_latest: false,
                },
            )
        };

        reconcile(&mut tasks, snapshot(7, 60, "built it"));
        assert_eq!(
            tasks[&tid()].seqs.taken_in(),
            7,
            "the seq of the snapshot is taken in"
        );
        assert_eq!(
            tasks[&tid()].shown_progress,
            Some(progress_of(60)),
            "and the progress that it states is what the sender shows"
        );
        assert_eq!(
            tasks[&tid()].status_text.as_deref(),
            Some("built it"),
            "and its text is kept"
        );

        reconcile(&mut tasks, snapshot(7, 10, "older"));
        assert_eq!(
            tasks[&tid()].status_text.as_deref(),
            Some("built it"),
            "a snapshot at the seq that is held changes nothing"
        );
        assert!(
            !receive(&mut tasks, &seq_leg(Waiting::Nobody, 7)).news,
            "a leg that the snapshot already stands for is late"
        );
    }

    /// A snapshot that moves the task into `input-required` says that a question was lost, and the
    /// sender is told; a snapshot that leaves the task where it was, or that moves it anywhere
    /// else, is not a gap.
    #[test]
    fn only_a_lost_question_or_end_is_a_gap() {
        let start = Instant::now();
        let reconcile = |registry: &mut HashMap<TaskId, TaskRecord>, stated| {
            super::reconcile_initiator(
                registry,
                super::ReconcileParams {
                    task_id: &tid(),
                    peer_key: &peer_key("calm-otter"),
                    snapshot: stated,
                    now: start,
                    answers_latest: false,
                },
            )
        };
        let question = |seq: u64| super::Snapshot {
            text: Some(capped("which port?")),
            ..snapshot_at(TaskState::InputRequired, seq)
        };

        let mut tasks = working_task_we_opened(start);
        let gap = reconcile(&mut tasks, question(4))
            .expect("the snapshot moved the task into a question that was lost");
        assert_eq!(
            gap.text.as_deref(),
            Some("which port?"),
            "the gap carries the question"
        );
        assert_eq!(
            gap.peer,
            Nickname::from("calm-otter"),
            "and the worker that asked it"
        );
        assert!(
            reconcile(&mut tasks, question(5)).is_some(),
            "a second question that was lost, on a task parked already, is a gap too"
        );

        let mut other = working_task_we_opened(start);
        assert!(
            reconcile(&mut other, snapshot_at(TaskState::Working, 4)).is_none(),
            "a task that works on has lost no question"
        );
        let ended = reconcile(&mut other, snapshot_at(TaskState::Completed, 5))
            .expect("a task that ended has lost its end, and the agent hears of it");
        assert_eq!(ended.state, TaskState::Completed, "the notice is that end");
        assert_eq!(
            other[&tid()].state(),
            TaskState::Completed,
            "the snapshot did end the task"
        );
    }

    /// A beat of the peer on a task that this node ended by a leg of its own shows that the peer
    /// never got that leg: the end is sent again. A task that the peer ended is not announced.
    #[test]
    fn a_beat_on_a_task_that_we_ended_asks_for_the_end_again() {
        let start = Instant::now();
        let beat = beat_with_progress(10, 3);
        let mut worker = task_we_serve(start);
        worker
            .get_mut(&tid())
            .expect("the test inserted this task earlier")
            .close(TaskEnd::Completed, start);
        assert!(
            receive(&mut worker, &beat).action == Some(super::LegAction::Resend),
            "a worker that completed the task sends the end again"
        );

        let mut sender = working_task_we_opened(start);
        sender
            .get_mut(&tid())
            .expect("the test inserted this task earlier")
            .close(TaskEnd::Completed, start);
        assert!(
            receive(&mut sender, &beat).action != Some(super::LegAction::Resend),
            "the sender was told that the task completed, and has nothing to announce"
        );

        let mut canceled = working_task_we_opened(start);
        canceled
            .get_mut(&tid())
            .expect("the test inserted this task earlier")
            .close(TaskEnd::Canceled, start);
        assert!(
            receive(&mut canceled, &beat).action == Some(super::LegAction::Resend),
            "either side that canceled the task sends the cancel again"
        );
    }

    /// A worker that missed the cancel leg may keep sending working check-ins before it ever goes
    /// idle long enough to beat; any non-terminal leg from the counterparty must trigger resending
    /// the owed cancel immediately, while a terminal leg does not.
    #[test]
    fn a_canceled_task_resends_its_owed_end_on_a_non_terminal_worker_leg() {
        let start = Instant::now();
        let mut canceled = working_task_we_opened(start);
        canceled
            .get_mut(&tid())
            .expect("the test inserted this task earlier")
            .close(TaskEnd::Canceled, start);

        let working = status_frame(TaskState::Working, None);
        assert_eq!(
            receive(&mut canceled, &working).action,
            Some(super::LegAction::Resend),
            "a working leg from a peer that missed our cancel triggers an immediate resend"
        );

        let completed = status_frame(TaskState::Completed, None);
        assert_eq!(
            receive(&mut canceled, &completed).action,
            None,
            "a terminal leg means the peer already closed the task, so no resend is needed"
        );

        let mut tasks = HashMap::new();
        let mut reaped = closed();
        reaped.insert(
            tid(),
            super::ClosedTask {
                peer_key: peer_key("calm-otter"),
                peer: Nickname::from("calm-otter"),
                role: TaskRole::Initiator,
                end: TaskEnd::Canceled,
                seq: 4,
                owed: super::OwedEnd::default(),
            },
        );
        assert_eq!(
            receive_with(&mut tasks, &reaped, &tid(), &working).action,
            Some(super::LegAction::Resend),
            "a working leg on a reaped canceled task also triggers resending the owed end"
        );
        assert_eq!(
            receive_with(&mut tasks, &reaped, &tid(), &completed).action,
            None,
            "a terminal leg on a reaped canceled task does not trigger a resend"
        );
    }

    /// The end of a reaped task is sent again as well, with the seq of the leg that ended it, so
    /// that a peer that never got it applies it and a peer that did drops it.
    #[test]
    fn the_end_of_a_reaped_task_keeps_its_seq() {
        let start = Instant::now();
        let mut tasks = HashMap::new();
        let mut reaped = closed();
        reaped.insert(
            tid(),
            super::ClosedTask {
                peer_key: peer_key("calm-otter"),
                peer: Nickname::from("calm-otter"),
                role: TaskRole::Receiver,
                end: TaskEnd::Completed,
                seq: 8,
                owed: super::OwedEnd::default(),
            },
        );
        let applied = receive_with(&mut tasks, &reaped, &tid(), &beat_with_progress(10, 3));
        assert!(
            applied.action == Some(super::LegAction::Resend),
            "a beat on a reaped task of ours asks for its end"
        );

        let owed = vec![(tid(), peer_key("calm-otter"))];
        let legs = super::owed_end_legs(&tasks, &reaped, &owed);
        assert_eq!(
            legs,
            vec![bare_end(TaskState::Completed, 8)],
            "the end repeats the leg that ended the task, seq included"
        );
        let _ = start;
    }

    /// A leg in flight has taken its seq and not its state yet. Everything that the record shows
    /// to the peer, which reads the seq with the state it goes with, shows the seq of the state:
    /// the beat, the answer to `GetTask`, the end that is owed, and the closed record.
    #[test]
    fn every_seq_the_record_shows_is_that_of_the_state_it_holds() {
        let start = Instant::now();
        let mut tasks = task_we_serve(start);
        {
            let rec = tasks
                .get_mut(&tid())
                .expect("the test inserted this task earlier");
            rec.seqs = SeqLedger::at((3, 2), 0);
        }

        assert_eq!(
            tasks[&tid()].beat_extras(start).seq,
            Some(2),
            "the beat shows the seq of the state held"
        );
        let mesh = habilis_network::protocol::MeshId::from("test");
        let object = rpc_error::task_object(&tid(), &tasks[&tid()], &mesh);
        assert_eq!(
            object["metadata"]["mesh:seq"], 2,
            "GetTask shows the seq of the state held"
        );

        tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier")
            .close(TaskEnd::Completed, start);
        let owed = vec![(tid(), peer_key("calm-otter"))];
        assert_eq!(
            super::owed_end_legs(&tasks, &closed(), &owed),
            vec![bare_end(TaskState::Completed, 2)],
            "the end that is owed shows the seq of the state held"
        );

        let mut reaped = closed();
        let timeout = Duration::from_secs(1);
        super::sweep_registry(
            &mut tasks,
            &mut reaped,
            later(start, timeout * 2),
            (timeout, &HashSet::new()),
        );
        assert_eq!(
            reaped.get(&tid()).map(|task| task.seq),
            Some(2),
            "the closed record keeps the seq of the state held"
        );
    }

    /// A beat at a seq below the one held shows nothing: the worker numbers a beat with the seq of
    /// the last leg whose state it holds, and a leg in flight may reach this node first. The task
    /// goes on, and no question is asked.
    #[test]
    fn a_beat_at_a_seq_below_the_one_held_shows_nothing() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier")
            .seqs = SeqLedger::at((0, 0), 5);

        let applied = receive(&mut tasks, &beat_with_progress(10, 2));
        assert_eq!(applied.action, None, "the beat asks and ends nothing");
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "the task goes on"
        );
        assert_eq!(
            tasks[&tid()].seqs.taken_in(),
            5,
            "the seq held does not move back"
        );
        assert_eq!(tasks[&tid()].asked_at, None, "and no ask is marked");
    }

    /// An ask whose reply never came (the call timed out, or its reply was lost) lapses after one
    /// call timeout, so a later beat that shows the same missing leg asks again. An ask that never
    /// left is forgotten at once.
    #[test]
    fn an_ask_that_got_no_reply_is_asked_again_once_it_lapses() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        let rec = tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier");
        rec.seqs = SeqLedger::at((0, 0), 2);
        assert!(
            super::asks_for_repair(rec, Some(5), start),
            "the first beat at seq 5 asks"
        );
        assert!(
            !super::asks_for_repair(rec, Some(5), start + Duration::from_secs(1)),
            "the ask is still waiting for its reply"
        );
        let lapsed = start + Duration::from_secs(tuning::CALL_TIMEOUT_SECS);
        assert!(
            super::asks_for_repair(rec, Some(5), lapsed),
            "an ask with no reply after a call timeout is asked again"
        );
        assert!(
            !super::asks_for_repair(rec, Some(5), lapsed),
            "and then waits again"
        );
        super::forget_ask(&mut tasks, &tid());
        let forgotten = tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier");
        assert!(
            super::asks_for_repair(forgotten, Some(5), lapsed),
            "an ask that never left is asked again by the next beat"
        );
    }

    /// A worker that beats at ever higher seqs and never answers costs one ask, not one per beat:
    /// the waiters of the node are shared by every call, so one task must not fill them. The
    /// reply clears the ask, and a later beat that still shows a missing leg asks again.
    #[test]
    fn a_task_has_one_ask_in_flight() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        let rec = tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier");
        let asks = (1..=64)
            .filter(|seq| super::asks_for_repair(rec, Some(*seq), start))
            .count();
        assert_eq!(
            asks, 1,
            "beats at 64 seqs cost one ask while it is in flight"
        );

        super::reconcile_initiator(
            &mut tasks,
            super::ReconcileParams {
                task_id: &tid(),
                peer_key: &peer_key("calm-otter"),
                snapshot: snapshot_at(TaskState::Working, 1),
                now: start,
                answers_latest: false,
            },
        );
        let answered = tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier");
        assert!(
            super::asks_for_repair(answered, Some(9), start),
            "the reply cleared the ask, so a beat that shows a leg beyond it asks again"
        );
    }

    /// A worker already in `input-required` can send another question or a corrected result. A
    /// snapshot that shows it, after the leg was lost, is a gap like any other.
    #[test]
    fn a_lost_second_question_is_a_gap() {
        let start = Instant::now();
        let mut parked = working_task_we_opened(start);
        let reconcile = |registry: &mut HashMap<TaskId, TaskRecord>, seq: u64| {
            super::reconcile_initiator(
                registry,
                super::ReconcileParams {
                    task_id: &tid(),
                    peer_key: &peer_key("calm-otter"),
                    snapshot: snapshot_at(TaskState::InputRequired, seq),
                    now: start,
                    answers_latest: false,
                },
            )
        };
        assert!(
            reconcile(&mut parked, 2).is_some(),
            "the first question that was lost is a gap"
        );
        assert!(
            reconcile(&mut parked, 4).is_some(),
            "so is a second one, though the task was already parked"
        );
        assert!(
            reconcile(&mut parked, 4).is_none(),
            "a snapshot that shows nothing new is no gap"
        );
    }

    /// A snapshot that ends the task, or that parks it, raises a notice that carries what the
    /// worker said; one that waits on a result to review carries no text, because the last words
    /// are an older check-in.
    #[test]
    fn a_snapshot_that_moves_the_task_raises_a_notice() {
        let start = Instant::now();
        let reconcile = |tasks: &mut HashMap<TaskId, TaskRecord>, stated| {
            super::reconcile_initiator(
                tasks,
                super::ReconcileParams {
                    task_id: &tid(),
                    peer_key: &peer_key("calm-otter"),
                    snapshot: stated,
                    now: start,
                    answers_latest: false,
                },
            )
        };
        let mut done = working_task_we_opened(start);
        let ended = super::Snapshot {
            text: Some(status_update_params::CappedText {
                text: "all\nfine".to_owned(),
                truncated: true,
            }),
            ..snapshot_at(TaskState::Completed, 6)
        };
        let notice = reconcile(&mut done, ended).expect("an end that was lost is told");
        assert_eq!(
            notice.state,
            TaskState::Completed,
            "the notice names the end"
        );
        assert_eq!(
            notice.text.as_deref(),
            Some("all\nfine"),
            "newlines are kept"
        );
        assert!(notice.truncated, "and the cut is reported");
        assert_eq!(
            done[&tid()].state(),
            TaskState::Completed,
            "the record closed"
        );

        let mut parked = working_task_we_opened(start);
        let result = super::Snapshot {
            text: Some(capped("an older check-in")),
            review: true,
            ..snapshot_at(TaskState::InputRequired, 7)
        };
        let in_review = reconcile(&mut parked, result).expect("a lost result is told");
        assert!(
            in_review.review,
            "the notice says the task waits on a result"
        );
        assert_eq!(
            in_review.text, None,
            "the older check-in is not passed off as it"
        );
    }

    /// A task that ends with no leg of ours (the peer left) takes the next seq, so that the end
    /// sent again later is no repeat of a seq that the peer may hold.
    #[test]
    fn an_end_with_no_leg_takes_the_next_seq() {
        let start = Instant::now();
        let mut left = working_task_we_opened(start);
        left.get_mut(&tid())
            .expect("the test inserted this task earlier")
            .seqs = SeqLedger::at((3, 0), 0);
        let out = crate::emission::Output::silent();
        super::fail_tasks_for_departed_peer(
            &mut left,
            (&peer_key("calm-otter"), &HashSet::new()),
            &out,
        );
        assert_eq!(
            left[&tid()].seqs.sent(),
            4,
            "an end by a departure takes one too"
        );
    }

    /// A relay can replay the last beat of the worker, even within its second: the replay must not
    /// refresh the age that the beat states, or the alarm would never ring.
    #[test]
    fn a_replayed_beat_does_not_refresh_the_beat_age() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        let beat = beat_with_progress(20, 3);

        ingest_at(&mut tasks, &beat, start);
        let first = tasks[&tid()].peer_beat.expect("the first beat is taken").at;
        ingest_at(&mut tasks, &beat, later(start, Duration::from_secs(60)));

        assert_eq!(
            tasks[&tid()].peer_beat.expect("the beat stays").at,
            first,
            "a beat of the same second is a replay, so the held beat stays"
        );
    }

    /// A beat that claims to come from far ahead of our clock would pin the order of the beats
    /// after it, so it is ignored like one that is far behind.
    #[test]
    fn a_beat_from_the_far_future_is_ignored() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        let mut ahead = beat_with_progress(90, 9);
        ahead.timestamp = UnixSecs::now() + Duration::from_secs(tuning::task_timeout_secs() * 4);
        ingest_at(&mut tasks, &ahead, start);
        assert!(
            tasks[&tid()].peer_beat.is_none(),
            "a beat from the future proves nothing about the peer now"
        );

        ingest_at(&mut tasks, &beat_with_progress(30, 10), start);
        assert!(
            tasks[&tid()].peer_beat.is_some(),
            "a beat of the right time is still taken after it"
        );
    }

    /// A leg that the state machine has no transition for shows that the peer is alive and is
    /// nothing else: it is no news, and it cannot postpone the alarm.
    #[test]
    fn an_illegal_leg_does_not_reset_the_check_in_clock() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        let bare = status_frame(TaskState::Submitted, None);

        let applied = {
            let now = later(start, CHECKIN);
            ingest_at(&mut tasks, &bare, now);
            receive(&mut tasks, &bare)
        };

        assert!(!applied.news, "a status that no worker may send is no news");
        assert_eq!(
            tasks[&tid()].last_skill_activity,
            start,
            "the check-in clock stays where the last accepted leg put it"
        );
        assert_eq!(
            tasks[&tid()].seqs.taken_in(),
            0,
            "a leg that is not accepted takes no seq in"
        );
        assert!(
            tasks[&tid()].last_peer_activity > start,
            "but the peer did show that it is alive"
        );
    }

    /// A reaped task is over: its opening cannot mint a record again.
    #[test]
    fn an_opening_for_a_reaped_task_mints_no_record() {
        let mut tasks = HashMap::new();
        let mut reaped = closed();
        reaped.insert(
            tid(),
            super::ClosedTask {
                peer_key: peer_key("calm-otter"),
                peer: Nickname::from("calm-otter"),
                role: TaskRole::Initiator,
                end: TaskEnd::Completed,
                seq: 0,
                owed: super::OwedEnd::default(),
            },
        );

        let applied = super::apply_leg(
            &mut tasks,
            &reaped,
            super::Leg {
                task_id: &tid(),
                peer_key: &peer_key("calm-otter"),
                peer: Some(&Nickname::from("calm-otter")),
                source: super::LegSource::Message {
                    seq: 1,
                    opens_task: true,
                },
                mine: false,
                now: Instant::now(),
            },
        );

        assert!(
            !applied.news,
            "an opening that comes after the end of its task is not worth surfacing"
        );
        assert!(tasks.is_empty(), "and it opens no record");
    }

    /// A follow-up that was sent into a task that is over, or to another peer than its worker,
    /// takes no seq.
    #[test]
    fn a_follow_up_sent_to_a_finished_task_takes_no_seq() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        super::note_follow_up_sent(&mut tasks, &tid(), &peer_key("stranger"), (2, start));
        assert_eq!(
            tasks[&tid()].seqs.sent(),
            0,
            "another peer is not the worker"
        );

        tasks
            .get_mut(&tid())
            .expect("the test inserted this task earlier")
            .close(TaskEnd::Completed, start);
        super::note_follow_up_sent(&mut tasks, &tid(), &peer_key("calm-otter"), (2, start));
        assert_eq!(
            tasks[&tid()].seqs.sent(),
            0,
            "a finished task takes no more seq"
        );
    }

    /// A leg that arrives after the task is over changes nothing, shown progress and beats
    /// included; only the leg that closes the task moves its record.
    #[test]
    fn a_leg_after_the_end_changes_nothing() {
        let start = Instant::now();
        let mut tasks = working_task_we_opened(start);
        receive(
            &mut tasks,
            &status_frame(
                TaskState::Completed,
                Some(serde_json::json!({ "mesh:seq": 5 })),
            ),
        );
        let before = (
            tasks[&tid()].shown_progress,
            tasks[&tid()].seqs.taken_in(),
            tasks[&tid()].phase.waiting() == Waiting::User,
            tasks[&tid()].peer_beat.is_some(),
        );

        let mut beat_metadata =
            status_update_params::beat_metadata_with_extras(status_update_params::BeatExtras {
                progress: Some(progress_of(30)),
                seq: Some(9),
                ..Default::default()
            });
        beat_metadata["mesh:seq"] = 9.into();
        receive(
            &mut tasks,
            &status_frame(TaskState::Working, Some(beat_metadata)),
        );
        receive(&mut tasks, &checkin_leg("late", "40", Waiting::User));

        let after = (
            tasks[&tid()].shown_progress,
            tasks[&tid()].seqs.taken_in(),
            tasks[&tid()].phase.waiting() == Waiting::User,
            tasks[&tid()].peer_beat.is_some(),
        );
        assert_eq!(
            after, before,
            "a finished task is frozen for every later leg"
        );
    }

    /// A terminal task is frozen: a later leg never mutates it.
    #[test]
    fn terminal_is_frozen() {
        let mut tasks = HashMap::new();
        let now = Instant::now();
        open_as_initiator(&mut tasks, now);
        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::Rejected), false),
            now,
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Rejected,
            "a stray confirm from the initiator must not resurrect a closed task"
        );
        // A stray confirm after decline must not resurrect it.
        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::Completed), true),
            now,
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Rejected,
            "the task stays rejected"
        );
    }

    /// A non-offer leg for an unknown task id is dropped (no record created).
    #[test]
    fn unknown_task_non_offer_is_ignored() {
        let mut tasks = HashMap::new();
        apply(&mut tasks, &leg(LegKind::Text, false), Instant::now());
        assert!(tasks.is_empty(), "the registry is empty");
    }

    /// Out-of-order legs (a confirm before any review park) are ignored.
    #[test]
    fn out_of_order_is_ignored() {
        let mut tasks = HashMap::new();
        let now = Instant::now();
        open_as_initiator(&mut tasks, now);
        // A confirm straight after the offer — no review to close.
        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::Completed), true),
            now,
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Submitted,
            "a confirm with no review park has nothing to close"
        );
    }

    /// Direction guards (native A2A — the worker drives its own task):
    /// an *initiator*-authored `working` (accepting is the worker's) and an
    /// *initiator*-authored `completed` (the worker closes the task) are both
    /// ignored; the worker's own `completed` is what closes it.
    #[test]
    fn misdirected_statuses_are_ignored() {
        let mut tasks = HashMap::new();
        let now = Instant::now();
        open_as_initiator(&mut tasks, now);
        // Initiator cannot accept its own offer.
        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::Working), true),
            now,
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Submitted,
            "only the worker can accept an offer, so the initiator's working leg is dropped"
        );
        // Worker accepts, returns a result → review park.
        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::Working), false),
            now,
        );
        apply(&mut tasks, &leg(LegKind::Artifact, false), now);
        // The initiator cannot author `completed` — only the worker closes it.
        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::Completed), true),
            now,
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::InputRequired,
            "an initiator-authored completed is ignored"
        );
        // The worker's own `completed` closes it.
        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::Completed), false),
            now,
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Completed,
            "only the worker's own completed leg closes the task"
        );
    }

    /// A revision loop: artifact → review park → the initiator's `change`
    /// message resumes the work → a second artifact parks again.
    #[test]
    fn change_loops_back_to_working() {
        let mut tasks = HashMap::new();
        let now = Instant::now();
        open_as_initiator(&mut tasks, now);
        apply(
            &mut tasks,
            &leg(LegKind::Status(TaskState::Working), false),
            now,
        );
        apply(&mut tasks, &leg(LegKind::Artifact, false), now);
        assert!(
            tasks[&tid()].phase.review() == Review::Awaiting,
            "the review flag is set"
        );
        apply(&mut tasks, &leg(LegKind::Text, true), now); // change verdict
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "the task is working after the verdict change"
        );
        assert!(
            tasks[&tid()].phase.review() != Review::Awaiting,
            "the review flag is clear"
        );
        apply(&mut tasks, &leg(LegKind::Artifact, false), now);
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::InputRequired,
            "the task waits for input"
        );
        assert!(
            tasks[&tid()].phase.review() == Review::Awaiting,
            "the review flag is set"
        );
    }

    /// A nickname is a label, so a second key can use the name of the counterparty. The frame
    /// names `calm-otter` as its author, but another key signed it: it is a non-party leg.
    #[test]
    fn a_leg_from_another_key_with_the_name_of_the_counterparty_is_dropped() {
        let now = Instant::now();
        let mut tasks = working_task_we_opened(now);
        let peer_clock = tasks[&tid()].last_peer_activity;
        let completed = status_frame(TaskState::Completed, None);

        let from_twin = authored_by("calm-otter-twin", &completed);
        super::ingest(
            &mut tasks,
            IngestLegParams {
                frame: &from_twin,
                task_id: &tid(),
                mine: false,
                now: now + Duration::from_secs(5),
            },
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "a key that only shares the name cannot close the task"
        );
        assert_eq!(
            tasks[&tid()].last_peer_activity,
            peer_clock,
            "nor refresh the clock that the reaper reads"
        );

        let from_peer = authored_by("calm-otter", &completed);
        super::ingest(
            &mut tasks,
            IngestLegParams {
                frame: &from_peer,
                task_id: &tid(),
                mine: false,
                now,
            },
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Completed,
            "the key of the counterparty still closes the task"
        );
    }

    /// The same rule for the snapshot that an RPC reply returns.
    #[test]
    fn a_returned_task_is_not_reconciled_from_a_key_that_shares_the_worker_name() {
        let now = Instant::now();
        let mut tasks = working_task_we_opened(now);
        super::reconcile_initiator(
            &mut tasks,
            super::ReconcileParams {
                task_id: &tid(),
                peer_key: &peer_key("calm-otter-twin"),
                snapshot: snapshot_at(TaskState::Failed, 9),
                now: now + Duration::from_mins(5),
                answers_latest: false,
            },
        );
        assert_eq!(
            tasks[&tid()].state(),
            TaskState::Working,
            "a twin of the worker cannot drive our task terminal"
        );
    }

    /// The quota counts keys, not names: a key that shares the name of a flooder is another peer.
    #[test]
    fn the_task_quota_counts_keys_and_not_names() {
        use super::{Admission, admit_new_task};
        let flooder = peer_key("wire-thistle");
        let twin = peer_key("wire-thistle-twin");
        let mut tasks = HashMap::new();
        for index in 0..tuning::TASKS_PER_PEER_CAP {
            let task_id = TaskId::from(format!("550e8400-e29b-41d4-a716-{index:012}").as_str());
            apply(
                &mut tasks,
                &LegInfo {
                    task_id: &task_id,
                    peer_key: &flooder,
                    peer: Some(&Nickname::from("wire-thistle")),
                    kind: LegKind::Offer,
                    mine: false,
                    news: true,
                    wait: Waiting::Nobody,
                },
                Instant::now(),
            );
        }
        assert_eq!(
            admit_new_task(&tasks, &flooder),
            Admission::PeerAtCap,
            "the live tasks of one key fill its quota"
        );
        assert_eq!(
            admit_new_task(&tasks, &twin),
            Admission::Ok,
            "a key with the same name has its own quota"
        );
    }

    /// Two keys can use one nickname. When one of them leaves, only its tasks end.
    #[test]
    fn peer_left_cancels_only_the_tasks_of_the_key_that_left() {
        let now = Instant::now();
        let offer = |task_id: &'static str, key_name: &'static str| LegInfo {
            task_id: Box::leak(Box::new(TaskId::from(task_id))),
            peer_key: Box::leak(Box::new(peer_key(key_name))),
            peer: Some(Box::leak(Box::new(Nickname::from("calm-otter")))),
            kind: LegKind::Offer,
            mine: false,
            news: true,
            wait: Waiting::Nobody,
        };
        let left_id = "550e8400-e29b-41d4-a716-446655440001";
        let twin_id = "550e8400-e29b-41d4-a716-446655440002";
        let mut tasks = HashMap::new();
        apply(&mut tasks, &offer(left_id, "calm-otter"), now);
        apply(&mut tasks, &offer(twin_id, "calm-otter-twin"), now);

        let out = crate::emission::Output::silent();
        super::fail_tasks_for_departed_peer(
            &mut tasks,
            (&peer_key("calm-otter"), &HashSet::new()),
            &out,
        );

        assert_eq!(
            tasks[&TaskId::from(left_id)].state(),
            TaskState::Canceled,
            "the departed key loses its live task at once"
        );
        assert!(
            !tasks[&TaskId::from(twin_id)].state().is_terminal(),
            "the task of the key that stays is untouched, though it shares the name"
        );
    }
}

#[cfg(test)]
mod queued_end_tests {
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    use habilis_network::ops::SendVerdict;
    use habilis_network::protocol::{
        AppFrameParams, Identity, MeshId, Message, MessageBody, Nickname,
    };
    use tokio::sync::oneshot;

    use crate::a2a::a2a_app::{A2aApp, DeliveredLeg};
    use crate::a2a::task_phase::ReachablePhases;
    use crate::a2a::{TaskId, TaskState, status_update_params, wire};

    const TIMEOUT: Duration = Duration::from_secs(120);

    fn worker_with_a_task(silent_for: Duration) -> (A2aApp, TaskId, Identity, Instant) {
        let peer = Identity::generate();
        let now = Instant::now() + silent_for;
        let task_id = TaskId::from("550e8400-e29b-41d4-a716-446655440000");
        let mut app = A2aApp::new();
        let record = super::TaskRecord::open(
            (peer.author_key(), Nickname::from("calm-otter")),
            super::TaskRole::Receiver,
            super::TaskPhase::Offered,
            Instant::now(),
        );
        app.tasks.insert(task_id.clone(), record);
        (app, task_id, peer, now)
    }

    fn worker_with_a_queued_completion(
        silent_for: Duration,
    ) -> (
        A2aApp,
        TaskId,
        Identity,
        oneshot::Sender<SendVerdict>,
        Instant,
    ) {
        let (mut app, task_id, peer, now) = worker_with_a_task(silent_for);
        let verdict = queue_end(&mut app, &task_id, &peer, TaskState::Completed);
        assert_eq!(
            app.reachable_phases(&task_id)
                .and_then(ReachablePhases::possible_end)
                .map(super::TaskPhase::state),
            Some(TaskState::Completed),
            "the queued leg is a completion"
        );
        (app, task_id, peer, verdict, now)
    }

    fn queue_end(
        app: &mut A2aApp,
        task_id: &TaskId,
        peer: &Identity,
        state: TaskState,
    ) -> oneshot::Sender<SendVerdict> {
        let mesh = MeshId::from("test");
        let payload = status_update_params::status_update(
            &mesh,
            status_update_params::StatusUpdateParams::new(task_id, state),
        );
        let body = serde_json::to_string(&payload).expect("a test value is valid");
        let echo = Message::new_app(
            &mesh,
            &Nickname::from("worker-bot"),
            AppFrameParams::new(
                wire::app_tag(wire::STATUS),
                Some(peer.author_key()),
                None,
                MessageBody::try_new(&body).expect("a test value is valid"),
            ),
        )
        .sign(&Identity::generate())
        .authored();
        let (verdict, delivered) = oneshot::channel();
        app.queue_own_leg(
            DeliveredLeg {
                echo,
                task_id: task_id.clone(),
            },
            delivered,
        );
        verdict
    }

    fn sweep(app: &mut A2aApp, now: Instant) -> Vec<TaskId> {
        let ending: HashSet<TaskId> = app.held_from_sweep();
        let (expired, _) = super::sweep_registry(
            &mut app.tasks,
            &mut app.closed_tasks,
            now,
            (TIMEOUT, &ending),
        );
        expired.into_iter().map(|(task_id, _)| task_id).collect()
    }

    #[test]
    fn the_sweep_does_not_cancel_a_task_whose_completion_is_queued() {
        let (mut app, task_id, _peer, verdict, now) = worker_with_a_queued_completion(TIMEOUT * 2);
        let expired = sweep(&mut app, now);
        verdict
            .send(SendVerdict::Delivered)
            .expect("the queue holds the receiver");
        app.drain_delivered_legs();
        assert_eq!(
            (expired.len(), app.tasks[&task_id].state()),
            (0, TaskState::Completed),
            "(cancels sent, state after the completion is delivered)"
        );
    }

    #[test]
    fn a_departed_peer_does_not_cancel_a_task_whose_completion_is_delivered() {
        let (mut app, task_id, peer, verdict, _) = worker_with_a_queued_completion(Duration::ZERO);
        verdict
            .send(SendVerdict::Delivered)
            .expect("the queue holds the receiver");
        app.peer_left((&peer.author_key(), &Nickname::from("calm-otter")));
        app.drain_delivered_legs();
        assert_eq!(
            app.tasks[&task_id].state(),
            TaskState::Completed,
            "the state after a delivered completion and a Left"
        );
    }

    /// The skip ends with the verdict: without it, a queued end would hold its task open for ever.
    #[test]
    fn a_queued_completion_that_fails_leaves_its_task_to_the_next_sweep() {
        let (mut app, task_id, _peer, verdict, now) = worker_with_a_queued_completion(TIMEOUT * 2);
        assert_eq!(
            sweep(&mut app, now),
            Vec::new(),
            "the send has no verdict yet"
        );

        verdict
            .send(SendVerdict::NotDelivered("no dial".to_owned()))
            .expect("the queue holds the receiver");
        app.drain_delivered_legs();

        assert_eq!(
            sweep(&mut app, now),
            vec![task_id],
            "the next sweep cancels it"
        );
        assert_eq!(sweep(&mut app, now), Vec::new(), "1 cancel, and no more");
    }

    #[test]
    fn a_completion_that_fails_after_its_peer_left_leaves_its_task_to_the_sweep() {
        let (mut app, task_id, peer, verdict, now) = worker_with_a_queued_completion(TIMEOUT * 2);
        app.peer_left((&peer.author_key(), &Nickname::from("calm-otter")));

        verdict
            .send(SendVerdict::NotDelivered("no dial".to_owned()))
            .expect("the queue holds the receiver");
        app.drain_delivered_legs();

        assert_eq!(sweep(&mut app, now), vec![task_id], "no task stays open");
    }

    /// The question can be lost, and then the rejection ends the task: the projection alone says
    /// that a task which asked takes no rejection.
    #[test]
    fn a_rejection_behind_a_queued_question_holds_its_task() {
        let (mut app, task_id, peer, _) = worker_with_a_task(Duration::ZERO);
        let _question = queue_end(&mut app, &task_id, &peer, TaskState::InputRequired);
        let _rejection = queue_end(&mut app, &task_id, &peer, TaskState::Rejected);

        assert!(
            app.ends_in_queue().contains(&task_id),
            "the rejection can end the task"
        );
    }

    /// The completion can be lost, so the task can also stay where it is.
    #[test]
    fn one_queued_end_holds_a_working_task() {
        let (mut app, task_id, peer, _) = worker_with_a_task(Duration::ZERO);
        app.tasks
            .get_mut(&task_id)
            .expect("the helper opened the record")
            .phase = super::TaskPhase::of_state(TaskState::Working);
        let _completion = queue_end(&mut app, &task_id, &peer, TaskState::Completed);

        assert!(
            app.ends_in_queue().contains(&task_id),
            "the completion can end the task"
        );
    }

    #[test]
    fn the_sweep_cancels_a_task_with_no_queued_end() {
        let (mut app, task_id, _peer, now) = worker_with_a_task(TIMEOUT * 2);

        assert_eq!(sweep(&mut app, now), vec![task_id], "the peer is silent");
    }

    #[test]
    fn an_end_whose_send_task_was_dropped_is_in_the_record() {
        let (mut app, task_id, _, verdict, _) = worker_with_a_queued_completion(Duration::ZERO);

        drop(verdict);
        app.drain_delivered_legs();

        assert_eq!(
            app.tasks[&task_id].state(),
            TaskState::Completed,
            "no outcome is an unknown outcome"
        );
    }

    #[test]
    fn a_verdict_that_comes_after_the_left_still_ends_the_task() {
        let (mut app, task_id, peer, verdict, _) = worker_with_a_queued_completion(Duration::ZERO);
        app.peer_left((&peer.author_key(), &Nickname::from("calm-otter")));

        verdict
            .send(SendVerdict::Delivered)
            .expect("the queue holds the receiver");
        app.drain_delivered_legs();

        assert_eq!(
            app.tasks[&task_id].state(),
            TaskState::Completed,
            "not canceled"
        );
    }

    /// A record in review takes no rejection, so a queued one does not end the task.
    #[test]
    fn a_queued_end_that_the_record_refuses_does_not_keep_its_task_open() {
        let (mut app, task_id, peer, now) = worker_with_a_task(TIMEOUT * 2);
        app.tasks
            .get_mut(&task_id)
            .expect("the helper inserted it")
            .phase = super::TaskPhase::InReview;
        let _verdict = queue_end(&mut app, &task_id, &peer, TaskState::Rejected);

        assert_eq!(sweep(&mut app, now), vec![task_id], "the peer is silent");
    }

    #[test]
    fn a_departed_peer_cancels_a_task_with_no_queued_end() {
        let (mut app, task_id, peer, _) = worker_with_a_task(Duration::ZERO);

        app.peer_left((&peer.author_key(), &Nickname::from("calm-otter")));

        assert_eq!(
            app.tasks[&task_id].state(),
            TaskState::Canceled,
            "the peer left"
        );
    }

    /// The behavior of today and not the goal: each side keeps the end that it took first.
    #[test]
    fn an_end_that_the_initiator_made_itself_stays_over_a_late_end_of_the_worker() {
        let (worker, initiator) = (Identity::generate(), Identity::generate());
        let task_id = TaskId::from("550e8400-e29b-41d4-a716-446655440000");
        let record = |other: &Identity, role, phase| {
            let other = (other.author_key(), Nickname::from("other"));
            let record = super::TaskRecord::open(other, role, phase, Instant::now());
            std::collections::HashMap::from([(task_id.clone(), record)])
        };
        let canceled = super::TaskPhase::Ended(super::TaskEnd::Canceled);
        let mut tasks = record(&worker, super::TaskRole::Initiator, canceled);
        let mesh = MeshId::from("test");
        let payload = status_update_params::status_update(
            &mesh,
            status_update_params::StatusUpdateParams::new(&task_id, TaskState::Completed),
        );
        let body = serde_json::to_string(&payload).expect("a test value is valid");
        let completion = Message::new_app(
            &mesh,
            &Nickname::from("worker-bot"),
            AppFrameParams::new(
                wire::app_tag(wire::STATUS),
                Some(initiator.author_key()),
                None,
                MessageBody::try_new(&body).expect("a test value is valid"),
            ),
        )
        .sign(&worker)
        .authored();

        super::ingest(
            &mut tasks,
            super::IngestLegParams {
                frame: &completion,
                task_id: &task_id,
                mine: false,
                now: Instant::now(),
            },
        );

        assert_eq!(
            tasks[&task_id].state(),
            TaskState::Canceled,
            "the late end changes nothing"
        );
    }
}
