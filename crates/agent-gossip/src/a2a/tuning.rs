//! Process tuning for the parts of the A2A layer the engine does not own: the
//! task state machine and the long-poll park.
//!
//! Mirrors `habilis_network::util::tuning` in shape — a `const` default per
//! knob, one `OnceLock` installed from the hidden CLI flags — but deliberately
//! separate. These govern behavior implemented entirely in `a2a`: the engine has
//! no task state machine and no poll waiters, so it must not carry the dials for
//! them. No environment variables; edit + commit to change a default, or pass
//! the hidden flag.

use std::sync::OnceLock;
use std::time::Duration;

use habilis_network::ops::LONGEST_SEND_CALL;
use habilis_network::util::consts::MAX_LOGICAL_BODY_BYTES;
use habilis_network::util::tuning;

/// How long one A2A task may go with no leg or keepalive from the other party
/// before the daemon fails it (seconds). Both daemons beat every live task, so
/// only a gone peer daemon trips it, never a silent agent.
pub(crate) const TASK_TIMEOUT_SECS: u64 = 120;

/// How many own task legs may wait for the outcome of their send. Each leg holds its body, up to
/// the logical body cap. Same size as the engine `PENDING_OUTBOUND_CAP`. A new leg past the cap
/// is refused with a failed reason: the caller must know that nothing was sent. The cap counts the
/// legs in all the queues, 1 queue for each task, so a leg to a dead peer holds back only the later
/// legs of its own task until its send ends, at the longest at the backstop (see [`SEND_BACKSTOP`]), which
/// is about 100 s: the cap is reached at about 10 legs per second.
pub(crate) const OWN_LEGS_CAP: usize = 1024;

/// How many own content legs may wait for the outcome of their send. Each holds its sealed frames,
/// and a split leg holds a second copy for the shard cache. Same size as [`OWN_LEGS_CAP`]. A new
/// leg past the cap is refused with a failed reason.
pub(crate) const UNSENT_LEGS_CAP: usize = 1024;

/// Bytes of body that the own task legs may hold together: 4 legs of the largest body
/// (`MAX_LOGICAL_BODY_BYTES`, 64 MiB). The count cap alone allows 1024 legs of 64 MiB. A leg that
/// would pass the budget is refused with a failed reason, unless the queue is empty: one leg
/// always fits, so the largest legal body is never refused for its size. A leg counts the size of
/// its text only: the size of a file that an artifact offloads is not known before the offload.
pub(crate) const OWN_LEGS_BYTES_CAP: usize = 4 * MAX_LOGICAL_BODY_BYTES;

/// Bytes that the own content legs may hold together: 4 legs of the largest body, each held twice
/// (sealed frames, and a copy in the shard cache). The same rule as [`OWN_LEGS_BYTES_CAP`].
pub(crate) const UNSENT_LEGS_BYTES_CAP: usize = 2 * 4 * MAX_LOGICAL_BODY_BYTES;

/// How often each party's daemon emits a task keepalive (seconds).
pub(crate) const TASK_KEEPALIVE_SECS: u64 = 30;

/// How long a task may go with no leg from either agent before the daemons
/// stop beating it (seconds). Long enough for an overnight human wait; short
/// enough that tasks forgotten after a `/clear` free the per-peer quota.
pub(crate) const TASK_SKILL_SILENCE_MAX_SECS: u64 = 24 * 60 * 60;

/// The check-in interval X (seconds): the worker's agent proves it works on a
/// task with one check-in every X. Each side reads its own X, so a reminder
/// fires at X after the last activity and the alarm at 2·X.
pub(crate) const TASK_CHECKIN_SECS: u64 = 5 * 60;

/// How many overdue alarms in a row ask the initiator's agent to act. A follow-up from the
/// initiator's agent is what usually unsticks a quiet worker, so the first alarms ask for one;
/// the last of them asks the agent to tell the user. Later alarms are only shown, so a worker
/// that is gone cannot cost the initiator a turn every X forever. At X = 5 min: nudges at 10 and
/// 20 min, the user told at 30.
pub(crate) const OVERDUE_PUSHED_ALARMS: u32 = 3;

/// How long `a2a call` waits for a directed peer response (seconds), and the
/// `--timeout-secs` default.
///
/// **Must stay above the engine's heal interval**, currently 15s
/// (`habilis_network::util::tuning::HEAL_INTERVAL`). A directed request
/// rides the gossip overlay unlogged, so one sent while the overlay holds no
/// live peer link is dropped outright and nothing sends it again; the
/// sender is rescued only when the next heal tick re-bridges the pair. This sat
/// at 15 — exactly one heal interval — which made the rescue arrive at the same
/// moment the caller gave up, so a call issued while the overlay was still
/// converging was a coin flip. It lost every time on a 2-vCPU CI runner.
///
/// The cost of the larger value is that a genuinely unreachable peer takes
/// longer to report as such. That is the right way round: a false failure
/// against a healthy peer is worse than a slow answer about a dead one.
///
/// The wait also covers the send of the request. The engine waits up to 18 s (the path idle time of
/// 15 s and 3 s) for a peer whose path is dead before it gives its verdict, so the time that is left
/// for the reply is this value minus the send: 45 - 18 = 27 s, which is still above the heal interval.
pub(crate) const CALL_TIMEOUT_SECS: u64 = 45;

/// Longest a blocking `poll` / `fetch_messages` parks before returning empty
/// (milliseconds). A ceiling, not a timeout the caller sees as an error: the
/// client re-issues.
pub(crate) const LONGPOLL_MAX_MS: u64 = 60_000;

/// How long `bell-check` waits for a missing bell before it reports one
/// (milliseconds). Covers a bell re-armed as the turn ends, which needs a
/// moment to take its lock.
#[cfg(feature = "host")]
pub(crate) const BELL_CHECK_GRACE_MS: u64 = 1_500;

/// Max messages a single `poll` / `fetch_messages` returns — a **fixed** IPC
/// contract (a long-poll client can't know the daemon's configured log size, so
/// the read cap can't depend on it). At the engine's default message-log size
/// this equals the log, so `poll` returns everything; a larger configured log
/// just means `poll` surfaces the most-recent window.
pub(crate) const POLL_RESPONSE_MAX_MSGS: usize = 1000;

/// Capacity of the daemon-local **surfaced-events** ring — the seq-ordered
/// history `poll` / `fetch_messages` drain. It is a *local* record of what was
/// surfaced to the operator/agent (msg + presence + task legs **and** the
/// transient events — `ping_report`, `peer_timeout`/`return`, `task_timeout`).
/// Oldest-drop on overflow.
///
/// Sized **equal to** [`POLL_RESPONSE_MAX_MSGS`] so the ring never holds more
/// than a single `poll` returns: ring eviction and the response cap coincide, so
/// the response cap is a no-op in the steady state and no surfaced event is ever
/// dropped *after* `since()` selected it but *before* the client could read it
/// (a larger ring would silently lose the oldest events on a full first poll,
/// with the client's cursor advancing past them).
pub(crate) const SURFACED_EVENTS_CAP: usize = POLL_RESPONSE_MAX_MSGS;

/// Frames of a split broadcast that go out in one turn of the event loop. 64 frames are about
/// 240 KiB: the loop answers within a few ms, and a body of the largest size takes some 300 turns.
pub(crate) const BROADCAST_BATCH_FRAMES: usize = 64;

/// A broadcast with more text than this is composed and cut in later turns of the loop, not in the
/// turn that admits it: a page is held for long by both at once. A broadcast behind one waits too,
/// so that the order stays.
pub(crate) const BROADCAST_LATER_BYTES: usize = 256 * 1024;

/// How often an ask that could not start is tried again.
pub(crate) const UNSENT_ASK_RETRY: Duration = Duration::from_secs(1);

/// Whether a split broadcast waits for room before each batch. It stays in one place so that the
/// send can be measured with and without it.
pub(crate) const ROOM_GATE: bool = true;

/// How often the queue looks at a body that settles.
pub(crate) const SETTLE_LOOK: Duration = Duration::from_secs(1);

/// How long the shards of a settled body stay for a peer that joined during the send.
pub(crate) const SETTLED_CACHE_FOR: Duration = Duration::from_mins(1);

/// Bytes that the broadcasts that wait to be sent may hold. A job holds its plain text and its wire
/// text, so this is 2 bodies of the largest legal size with no password. A short body counts as one
/// frame. One broadcast is taken at any size when none waits; past the cap a further one is refused.
pub(crate) const BROADCAST_QUEUE_BYTES_CAP: usize = 4 * MAX_LOGICAL_BODY_BYTES;

/// Broadcasts that may wait to be sent. A room with no peer keeps each one, and a short one holds
/// little of [`BROADCAST_QUEUE_BYTES_CAP`]. A further one is refused.
pub(crate) const BROADCAST_QUEUE_JOBS_CAP: usize = 1000;

/// Broadcasts of 1 frame that may pass a split one that waits for room, in any second. A short
/// message goes out while a large one crawls, and takes little of the room that it waits for.
pub(crate) const BROADCAST_PASSES_PER_SECOND: usize = 4;

/// How long a broadcast that sent nothing waits for a peer before the node drops it.
pub(crate) const BROADCAST_WAIT_MAX_AGE: Duration = Duration::from_hours(24);

/// Bytes of event bodies that the surfaced ring holds: one body of the largest legal size
/// (`MAX_LOGICAL_BODY_BYTES`, 64 MiB), so one legal body always fits. The count cap alone allows
/// 1000 bodies of 64 MiB. Past the cap the oldest events leave the ring, and a reader whose cursor
/// pointed at one of them gets a gap marker. There is no cap on one body: a body that is alone in
/// the ring stays, because the ring must not drop the event that just arrived.
pub(crate) const SURFACED_EVENTS_BYTES_CAP: usize = MAX_LOGICAL_BODY_BYTES;

/// How many surfaced events may wait between the event that made them and the loop turn that moves
/// them into the ring. The loop drains the channel at each turn, so a full channel means a burst of
/// more than this many events inside one turn, or a loop that does not turn. An event past the cap
/// is counted, not queued, and the ring gets one marker for them. Sized to the engine's inbound
/// queue (`NODE_INBOUND_CAP`).
pub(crate) const SURFACED_TAP_CAP: usize = 1024;

/// How many blob groups of openings that never reached a worker wait for the next task sweep. One
/// waiter makes at most one entry, so a count above the waiter cap is a burst of failed openings.
/// Past the cap the oldest entry is forgotten, and its blob waits for the caps of the blob store.
/// The store of the pinned engine has all three caps: bytes (4 GiB), entries
/// (`MAX_BLOB_STORE_ENTRIES`, 4096) and owners of one blob (`MAX_BLOB_OWNERS`, 64).
#[cfg(feature = "host")]
pub(crate) const ORPHAN_BLOBS_CAP: usize = 64;

/// How many served frames the ring remembers, by the engine's dedup key, so a copy that reaches
/// the tap again is not a second event. Past the ring: a copy that lands after the ring rotated
/// would otherwise read as new. Sized to the engine's own dedup horizon (`SEEN_IDS_CAP`), doubled, so the two layers agree on how far back a copy is a copy. Finite
/// on purpose: a frame is served once within that horizon, not forever.
pub(crate) const SERVED_FRAMES_CAP: usize = tuning::SEEN_IDS_CAP * 2;

/// Max concurrent parked long-poll waiters per daemon. A blocking `poll` /
/// `fetch_messages` registers a waiter when the buffer is empty; over this cap
/// the read degrades to an immediate (empty) return rather than parking, so the
/// registry can never grow without bound (the bounded-everything discipline).
pub(crate) const POLL_WAITERS_CAP: usize = 64;

/// Max **live** (non-terminal) tasks one peer may hold with us. A task offer
/// is the one registry entry a remote peer mints directly, so without a quota
/// a single member can open them at line rate. Per-peer rather than global so
/// a flooder exhausts only its own allowance and honest peers keep working.
///
/// Counts non-terminal records only: terminal ones linger for the dedup window
/// (see `task::sweep_registry`), and counting those would let a legitimate
/// burst of short tasks — an orchestrator fanning out to one worker — hit the
/// quota on its own history. A flooder gains nothing, since a freshly minted
/// task is `submitted`, and the only way past the quota is to wait out the
/// idle timeout.
pub(crate) const TASKS_PER_PEER_CAP: usize = 64;

/// Max task records held at once, across every peer — the memory backstop the
/// per-peer quota cannot give on its own, since identities are free (the
/// adversarial suite's sybil tripwire). Counts terminal records too: they
/// occupy the map until the sweep drains them, which is what has to stay
/// bounded.
pub(crate) const TASKS_CAP: usize = 1024;

/// Max characters kept from a peer's `mesh:label`. The label is peer-controlled
/// text a task list draws in one row, so an unbounded one is a
/// display flood rather than a memory one — the brief it rides is already
/// bounded by the frame size.
pub(crate) const TASK_LABEL_MAX_CHARS: usize = 120;

/// Longest status text kept per task from a check-in, in characters. One such text is held per
/// task, and tasks are capped, so the memory it takes has a bound.
pub(crate) const TASK_STATUS_TEXT_MAX_CHARS: usize = 2000;
/// The longest unanswered brief or follow-up a `checkin_due` reminder repeats, in characters. It
/// follows the status text, so the two read alike.
pub(crate) const TASK_UNANSWERED_TEXT_MAX_CHARS: usize = TASK_STATUS_TEXT_MAX_CHARS;

/// Chat keys remembered to tell a replayed chat line from a new one. A replay
/// reaches the app only after the engine's dedup FIFO has seen `SEEN_IDS_CAP`
/// newer frames, so this must hold more than that; twice the FIFO, tied to the
/// engine constant, stays ahead of it if the engine changes it.
pub(crate) const CHAT_SURFACED_IDS_CAP: usize = tuning::SEEN_IDS_CAP * 2;

/// The runtime-varied knobs, installed once at startup from the hidden flags.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Tuning {
    pub(crate) task_timeout_secs: u64,
    pub(crate) task_keepalive_secs: u64,
    pub(crate) task_skill_silence_max_secs: u64,
    pub(crate) task_checkin_secs: u64,
    pub(crate) longpoll_max_ms: u64,
    pub(crate) own_legs_cap: usize,
    pub(crate) unsent_legs_cap: usize,
    pub(crate) own_legs_bytes_cap: usize,
    pub(crate) unsent_legs_bytes_cap: usize,
}

impl Tuning {
    pub(crate) const DEFAULTS: Self = Self {
        task_timeout_secs: TASK_TIMEOUT_SECS,
        task_keepalive_secs: TASK_KEEPALIVE_SECS,
        task_skill_silence_max_secs: TASK_SKILL_SILENCE_MAX_SECS,
        task_checkin_secs: TASK_CHECKIN_SECS,
        longpoll_max_ms: LONGPOLL_MAX_MS,
        own_legs_cap: OWN_LEGS_CAP,
        unsent_legs_cap: UNSENT_LEGS_CAP,
        own_legs_bytes_cap: OWN_LEGS_BYTES_CAP,
        unsent_legs_bytes_cap: UNSENT_LEGS_BYTES_CAP,
    };
}

static TUNING: OnceLock<Tuning> = OnceLock::new();

/// Install the process tuning, once. A second call is ignored — same
/// first-wins contract as the engine's.
#[cfg(feature = "host")]
pub(crate) fn init(tuning: Tuning) {
    let _ = TUNING.set(tuning);
}

fn current() -> Tuning {
    *TUNING.get().unwrap_or(&Tuning::DEFAULTS)
}

pub(crate) fn task_timeout_secs() -> u64 {
    current().task_timeout_secs
}

/// How long the other readers of the read cursor wait for the `ack` of a pull. The MCP server
/// sends it once the client has the answer, over two local pipes, so a reader that takes longer is
/// gone. A client that stops reading for that long gets the batch twice, which is better than never.
pub(crate) const PULL_ACK_WAIT: Duration = Duration::from_secs(2);

/// What the daemon adds to [`PULL_ACK_WAIT`] once it sees that wait over. A handler that held the
/// loop past the wait kept an `ack` queued behind it, and the loop takes that one in first.
pub(crate) const PULL_ACK_LAST_CALL: Duration = Duration::from_millis(250);

/// The slack that the backstop of a send adds to the longest send call of the engine. The engine
/// answers by its own timers, so the backstop only has to be above them, by the time that a task needs
/// to be scheduled.
pub(crate) const SEND_BACKSTOP_MARGIN: Duration = Duration::from_secs(6);

/// How long the node waits for the verdict of a send before it gives up: the longest send call of
/// the engine plus a margin, 1 expression. It is a backstop for an engine that never answers (a task
/// that ended, a runtime that stops), and the engine answers by its own bound, so no honest send is cut
/// by it. It does not read `--task-timeout-secs`: that flag is how long a task waits for its peer to
/// work, and a backstop under the bound of the engine would answer for the engine, so that a send the
/// engine ends as `NotDelivered` would end as `Unconfirmed` first. The bound of the engine is not
/// strict (a call that waits again behind a new dial after its connection was lost has none), and the
/// backstop is the net for that case.
pub(crate) const SEND_BACKSTOP: Duration = LONGEST_SEND_CALL.saturating_add(SEND_BACKSTOP_MARGIN);
const _: () = assert!(
    SEND_BACKSTOP.as_secs() < TASK_TIMEOUT_SECS,
    "a queued end has its verdict before the default of task_timeout_secs passes"
);

pub(crate) fn task_keepalive_secs() -> u64 {
    current().task_keepalive_secs
}

pub(crate) fn task_skill_silence_max_secs() -> u64 {
    current().task_skill_silence_max_secs
}

pub(crate) fn task_checkin_secs() -> u64 {
    current().task_checkin_secs
}

pub(crate) fn longpoll_max_ms() -> u64 {
    current().longpoll_max_ms
}

pub(crate) fn own_legs_cap() -> usize {
    current().own_legs_cap
}

pub(crate) fn unsent_legs_cap() -> usize {
    current().unsent_legs_cap
}

pub(crate) fn own_legs_bytes_cap() -> usize {
    current().own_legs_bytes_cap
}

pub(crate) fn unsent_legs_bytes_cap() -> usize {
    current().unsent_legs_bytes_cap
}

#[cfg(test)]
mod tests {
    /// One directed A2A call, three front doors — the CLI's `--timeout-secs`,
    /// the MCP `a2a_call` argument, and the localhost JSON-RPC binding's
    /// directed `SendMessage`. They must agree.
    ///
    /// They did not. The CLI read this constant while MCP defaulted to 15s and
    /// the JSON-RPC path hardcoded 30s. 15s is one heal interval, the value
    /// [`CALL_TIMEOUT_SECS`]'s own comment records as losing "every time" on a
    /// slow runner: the peer minted the task, the caller gave up first, and the
    /// initiator was told a live task had failed.
    ///
    /// The CLI's half of this lives in `cli::args::a2a`, which owns the flag.
    #[test]
    fn mcp_and_the_json_rpc_binding_read_one_call_timeout() {
        assert_eq!(
            crate::tool_call::default_a2a_timeout_secs(),
            super::CALL_TIMEOUT_SECS,
            "the MCP a2a_call default drifted from the constant"
        );

        // The JSON-RPC binding has no value to read back: it builds a
        // `Duration` inline. A literal there is what the 30s drift looked
        // like, so the call site itself is the thing to pin.
        let node = include_str!("node.rs");
        assert!(
            node.contains("timeout: Duration::from_secs(tuning::CALL_TIMEOUT_SECS)"),
            "a2a/node.rs no longer reads the directed-send timeout from this module"
        );
        assert!(
            !node.contains("timeout: Duration::from_secs(3"),
            "a2a/node.rs hardcodes a call timeout again instead of reading the constant"
        );
    }
}
