use std::collections::{BTreeSet, VecDeque};
use std::time::Duration;

use habilis_network::protocol::messages::Authored;
use habilis_network::protocol::{AuthorKey, Channel, DedupKey, MessageKind, PresenceSubtype};
use habilis_network::runtime::{SendError, ipc};
use habilis_network::util::bounded_fifo_set::BoundedFifoSet;
use tokio::sync::oneshot::Sender;
use tokio::time::Instant as TokioInstant;

use crate::a2a::after::After;
use crate::a2a::cursor::Cursor;
use crate::a2a::daemon_id::DaemonId;
use crate::a2a::poll_read::PollRead;
use crate::a2a::{NonTextParts, ipc_command, tuning, wire};
use crate::emission::OutputEvent;

/// One surfaced event with its cursor.
///
/// The cursor is the `poll` / `fetch` position; `event` renders to the live-stream
/// JSON line via [`crate::emission::surfaced_event_json`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SurfacedEvent {
    /// The daemon and the number of the event. The numbers of 1 daemon rise strictly.
    pub cursor: Cursor,
    /// The event as it was surfaced.
    pub event: OutputEvent,
}

/// A bounded, seq-ordered record of everything the daemon **surfaced** to the
/// operator/agent — the history `poll` / `fetch_messages` drain.
///
/// This buffer is **local**: a single monotonic number records
/// *surfacing order* on this node, so one `--after <cursor>` walks chat,
/// presence, task legs, and the transient events (`ping_report`,
/// `peer_timeout`/`return`, `task_timeout`).
///
/// Oldest-drop on overflow: the front (lowest seq) is evicted first, so the
/// retained window is always the most-recently-surfaced `capacity` events.
pub(crate) struct SurfacedEvents {
    capacity: usize,
    byte_cap: usize,
    /// The bytes of body that the events in the ring hold (see [`event_bytes`]).
    bytes: usize,
    /// How many events left the ring because of the byte cap, and how many bytes of body they held.
    lost_to_bytes: u64,
    lost_bytes: u64,
    /// One mark per event that left the ring, newest last, so a reader that missed events can be
    /// told how many of them the byte cap dropped. Bounded to `capacity` marks: a cursor older
    /// than the oldest mark gets no counts (see [`Self::byte_losses_above`]).
    evictions: VecDeque<Eviction>,
    next_seq: u64,
    /// Names this daemon in each cursor.
    daemon: DaemonId,
    events: VecDeque<SurfacedEvent>,
    /// The size of each event in `events`, in the same order: sized once at the push, so a drop
    /// does not serialize a State document again.
    sizes: VecDeque<usize>,
    /// The newest seq assigned to a *waking* event (see
    /// [`super::node::wakes`]). State/meta document echoes enter the ring but
    /// never bump this, so a parked bell is not rung by content nobody prints
    /// or reacts to — it rides along with the next waking batch instead.
    latest_waking_seq: u64,
}

impl SurfacedEvents {
    pub(crate) fn new(capacity: usize) -> Self {
        Self::with_byte_cap(capacity, tuning::SURFACED_EVENTS_BYTES_CAP)
    }

    pub(crate) fn with_byte_cap(capacity: usize, byte_cap: usize) -> Self {
        SurfacedEvents {
            capacity,
            byte_cap,
            bytes: 0,
            lost_to_bytes: 0,
            lost_bytes: 0,
            evictions: VecDeque::new(),
            // 0 is "before anything": the first pushed event is 1, so a read from 0 returns the whole
            // buffer without a spurious eviction signal.
            next_seq: 1,
            daemon: DaemonId::drawn(),
            events: VecDeque::with_capacity(capacity.min(64)),
            sizes: VecDeque::with_capacity(capacity.min(64)),
            latest_waking_seq: 0,
        }
    }

    /// The cursor of the event `seq`, and `None` for 0, which is no event.
    pub(crate) fn cursor(&self, seq: u64) -> Option<Cursor> {
        (seq > 0).then(|| Cursor::new(self.daemon, seq))
    }

    /// The cursor after every event that was surfaced: `<daemon>.0` before the first one.
    fn newest_position(&self) -> Cursor {
        Cursor::new(self.daemon, self.latest_seq())
    }

    /// The position that a reader holds with `cursor`: none when this daemon did not give that cursor.
    fn held(&self, cursor: Cursor) -> Option<u64> {
        let seq = cursor.seq();
        let given = cursor.daemon() == self.daemon && seq <= self.latest_seq();
        given.then_some(seq)
    }

    /// The position that a replay from `after` starts after: none for `start`, which holds none.
    fn start_of(&self, after: After) -> Option<u64> {
        match after {
            After::Start => None,
            After::Cursor(cursor) => self.held(cursor),
        }
    }

    /// Whether another daemon gave `cursor`.
    fn is_of_another_daemon(&self, cursor: Cursor) -> bool {
        cursor.daemon() != self.daemon
    }

    /// Append an event, assigning it the next seq, evicting the oldest if over
    /// capacity. Returns the assigned seq.
    pub(crate) fn push(&mut self, event: OutputEvent) -> u64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        if super::node::wakes(&event) {
            self.latest_waking_seq = seq;
        }
        let size = event_bytes(&event);
        self.bytes = self.bytes.saturating_add(size);
        let cursor = Cursor::new(self.daemon, seq);
        self.events.push_back(SurfacedEvent { cursor, event });
        self.sizes.push_back(size);
        while self.events.len() > self.capacity {
            self.drop_oldest(false);
        }
        // The newest event stays even when it alone is over the cap.
        while self.bytes > self.byte_cap && self.events.len() > 1 {
            self.drop_oldest(true);
        }
        seq
    }

    /// Drop the oldest event and mark it. `for_bytes` says the byte cap dropped it.
    fn drop_oldest(&mut self, for_bytes: bool) {
        let Some(oldest) = self.events.pop_front() else {
            return;
        };
        let bytes = self.sizes.pop_front().unwrap_or_default();
        self.bytes = self.bytes.saturating_sub(bytes);
        if for_bytes {
            self.lost_to_bytes += 1;
            self.lost_bytes += bytes as u64;
        }
        self.evictions.push_back(Eviction {
            seq: oldest.cursor.seq(),
            lost_to_bytes: self.lost_to_bytes,
            lost_bytes: self.lost_bytes,
        });
        if self.evictions.len() > self.capacity {
            self.evictions.pop_front();
        }
    }

    /// The events and bytes that the byte cap dropped with a seq above `after`. `None` when
    /// `after` is older than the oldest mark, because the counts are then unknown. Zero for a
    /// cursor that the ring still holds. At position 0 they are the totals, which need no mark.
    pub(crate) fn byte_losses_above(&self, after: u64) -> Option<(u64, u64)> {
        if after == 0 {
            return Some((self.lost_to_bytes, self.lost_bytes));
        }
        if self
            .events
            .front()
            .is_none_or(|oldest| after >= oldest.cursor.seq())
        {
            return Some((0, 0));
        }
        let index = self
            .evictions
            .binary_search_by_key(&after, |mark| mark.seq)
            .ok()?;
        let mark = self.evictions.get(index)?;
        Some((
            self.lost_to_bytes - mark.lost_to_bytes,
            self.lost_bytes - mark.lost_bytes,
        ))
    }

    #[cfg(test)]
    pub(crate) fn held_bytes(&self) -> usize {
        self.bytes
    }

    #[cfg(test)]
    pub(crate) fn lost_to_bytes(&self) -> u64 {
        self.lost_to_bytes
    }

    #[cfg(test)]
    pub(crate) fn lost_bytes(&self) -> u64 {
        self.lost_bytes
    }

    /// `None` when the ring is empty. The set of receipted seqs is pruned to
    /// this, so it can never grow past the ring.
    pub(crate) fn oldest_seq(&self) -> Option<u64> {
        self.events.front().map(|item| item.cursor.seq())
    }

    /// The newest assigned seq, or 0 when nothing has been surfaced yet. A long-poll waiter
    /// baselines on this: on an empty ring it fires only once a genuinely new event lands. Climbs
    /// monotonically and is unaffected by eviction.
    pub(crate) fn latest_seq(&self) -> u64 {
        self.next_seq - 1
    }

    /// The newest seq assigned to a waking event (0 when none yet). The bell's
    /// wake threshold — see [`SurfacedState::fulfill_ready_poll_waiters`].
    pub(crate) fn latest_waking_seq(&self) -> u64 {
        self.latest_waking_seq
    }

    /// The events surfaced after `after`, in seq order, plus `missed_before`.
    ///
    /// - `after == None` → the whole buffer, `missed_before` none: a reader that holds no position lost nothing.
    /// - `after == Some(seq)` → every event with `seq > after`. `missed_before`
    ///   is `Some(oldest_retained_seq)` when events between `after` and it
    ///   are gone, so the caller
    ///   missed everything below that seq and must re-baseline. The `poll`
    ///   response leads with a `gap` line saying so; it is **not** reported by
    ///   emitting an `info`, which would feed back into this very ring (see
    ///   [`SurfacedState::poll_since`]).
    ///
    /// A cursor at or past the newest seq returns an empty slice and no gap
    /// (caller is simply up to date).
    pub(crate) fn since(&self, after: Option<u64>) -> (Vec<SurfacedEvent>, Option<u64>) {
        let Some(after) = after else {
            return (self.events.iter().cloned().collect(), None);
        };
        let missed_before = self.missed_before(after);
        let newer = self.events.iter().filter(|item| item.cursor.seq() > after);
        let slice: Vec<SurfacedEvent> = newer.cloned().collect();
        (slice, missed_before)
    }

    /// The oldest seq the ring holds, when events between `after` and it are gone.
    fn missed_before(&self, after: u64) -> Option<u64> {
        self.oldest_seq()
            .filter(|oldest| after < oldest.saturating_sub(1))
    }

    /// The event of `seq`, while the ring holds it.
    fn get(&self, seq: u64) -> Option<&OutputEvent> {
        // The ring is in seq order.
        let index = self
            .events
            .binary_search_by_key(&seq, |item| item.cursor.seq())
            .ok()?;
        self.events.get(index).map(|item| &item.event)
    }

    /// The events past `after`, newest first. The ring is in seq order, so only that tail is walked.
    fn tail(&self, after: u64) -> impl Iterator<Item = &SurfacedEvent> {
        self.events
            .iter()
            .rev()
            .take_while(move |item| item.cursor.seq() > after)
    }

    /// The waking events the ring holds past `after`: what a bell would ring for.
    fn waking_after(&self, after: u64) -> usize {
        self.tail(after)
            .filter(|item| super::node::wakes(&item.event))
            .count()
    }

    #[cfg(test)]
    pub(crate) fn count(&self) -> usize {
        self.events.len()
    }
}

#[cfg(test)]
thread_local! {
    /// How many times a document was sized on this thread: the cost of the byte cap.
    static DOCUMENT_SIZINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The bytes of a State document, as its JSON text. Sizing serializes the whole document.
fn document_bytes(document: &serde_json::Value) -> usize {
    #[cfg(test)]
    DOCUMENT_SIZINGS.with(|count| count.set(count.get() + 1));
    serde_json::to_string(document).map_or(0, |text| text.len())
}

/// What the ring had dropped in total when it dropped the event `seq`, that event included.
struct Eviction {
    seq: u64,
    lost_to_bytes: u64,
    lost_bytes: u64,
}

/// The bytes of body that a surfaced event holds, and of the document of a State change. Only
/// the events that carry a signed message, text or a document count; the others are small and fixed in size.
fn event_bytes(event: &OutputEvent) -> usize {
    match event {
        OutputEvent::Message { message, .. }
        | OutputEvent::Presence { message, .. }
        | OutputEvent::Task { message, .. } => message.body.as_str().len(),
        OutputEvent::StateChanged {
            event, document, ..
        } => {
            // A document that two events share is counted for each of them: the cap then holds
            // fewer events than the memory allows, never more.
            let document_bytes = document
                .as_ref()
                .map_or(0, |document| document_bytes(document));
            event.body.as_str().len() + document_bytes
        }
        OutputEvent::TaskMessage { text, payload, .. } => {
            text.len() + payload.as_deref().map_or(0, NonTextParts::bytes)
        }
        OutputEvent::Info { message } | OutputEvent::Error { message } => message.len(),
        OutputEvent::NicknameHeld {
            nickname, advice, ..
        } => nickname.len() + advice.len(),
        OutputEvent::Superseded { nickname, .. } => nickname.len(),
        OutputEvent::Ready { .. }
        | OutputEvent::PeerTimeout { .. }
        | OutputEvent::PeerReturn { .. }
        | OutputEvent::JoinStalled { .. }
        | OutputEvent::PingReport { .. }
        | OutputEvent::TaskTimeout { .. }
        | OutputEvent::TaskOverdue { .. }
        | OutputEvent::CheckinDue { .. }
        | OutputEvent::TaskGap { .. }
        | OutputEvent::EventsLost { .. }
        | OutputEvent::Receipt { .. } => 0,
    }
}

/// One poll's answer: the events, plus whether the reader's cursor aged out of
/// the ring before them.
///
/// `missed_before` is the whole point of the type. Without it a reader whose
/// cursor fell off the back of the ring receives a normal-looking window and
/// silently skips everything below it — the loss is indistinguishable from
/// "nothing happened".
#[derive(Debug, Default)]
pub struct PollBatch {
    pub events: Vec<SurfacedEvent>,
    /// The cursor of the oldest event that the ring holds: every event before it was evicted
    /// unread. The reader must re-baseline on the returned window.
    pub missed_before: Option<Cursor>,
    /// Set when another daemon gave the cursor of the reader, so this batch is a replay from the first event that
    /// this daemon holds: the cursor of this daemon after its newest event, which the reader can wait on.
    pub other_daemon: Option<Cursor>,
    /// What a watch passes to `ack` once it delivered this batch.
    pub confirm: Option<Cursor>,
    /// Events that left the ring since the daemon started because the ring held too many bytes of
    /// body, and the bytes they held. Zero while the byte cap never fired.
    pub lost_to_bytes: u64,
    /// See `lost_to_bytes`.
    pub lost_bytes: u64,
    /// A watch's shown mark: an event at or below it was shown before and is served again only
    /// because it is a turn still to deliver, so it renders with `"repeat":true`.
    pub shown_through: Option<u64>,
    /// A watch already reported this gap: the marker renders with `"repeat":true`.
    pub gap_shown: bool,
}

impl PollBatch {
    /// The events and bytes that the byte cap dropped above the reader's cursor, for the readers
    /// that have a gap. `None` when the batch has no gap or the cap dropped nothing above it. The
    /// gap marker of the CLI and the result of the MCP fetch both read the counts here.
    pub(crate) fn byte_losses(&self) -> Option<(u64, u64)> {
        (self.missed_before.is_some() && self.lost_to_bytes > 0)
            .then_some((self.lost_to_bytes, self.lost_bytes))
    }
}

/// The clean-shutdown answer to a parked long-poll — an IPC control response,
/// never printed and never an event. `"[]"` cannot serve here: it means "no
/// news, re-issue", so a bell receiving it at shutdown reconnects to a socket
/// that is about to vanish and dies with an error. The sentinel lets the CLI
/// exit 0 instead; a daemon that dies *without* sending it (crash, SIGKILL)
/// still produces a loud nonzero bell exit.
pub(crate) const SHUTDOWN_SENTINEL: &str = r#"{"shutdown":true}"#;

/// How a fulfilled/expired long-poll waiter's batch is delivered, per
/// transport: the CLI/IPC path wants the JSON-array string the `Poll` arm
/// builds today; the in-process path wants the typed events the caller renders.
/// Both carry the gap — a loss the JSON reader learns about must not be hidden
/// from the typed one.
pub(crate) enum PollResponder {
    Json(Sender<String>),
    Typed(Sender<PollBatch>),
}

impl PollResponder {
    /// A typed reply holds no error text, so it stays empty.
    fn send_refusal(self, refusal: &str) {
        match self {
            PollResponder::Json(tx) => {
                let _ = tx.send(refusal.to_owned());
            }
            PollResponder::Typed(tx) => {
                let _ = tx.send(PollBatch::default());
            }
        }
    }

    /// Send the empty result for this transport (a timeout or a registry-full
    /// degrade — cases where "re-issue" is the right client move). Dropped
    /// receiver is fine — the client already went away.
    fn send_empty(self, baseline: PollBaseline) {
        match self {
            PollResponder::Json(tx) => {
                let _ = tx.send(baseline.render(&PollBatch::default()));
            }
            PollResponder::Typed(tx) => {
                let _ = tx.send(PollBatch::default());
            }
        }
    }

    /// Send the clean-shutdown result: the [`SHUTDOWN_SENTINEL`] on the
    /// CLI/socket transport (so a parked bell exits 0 instead of re-issuing
    /// into a vanishing socket); the plain empty batch on the in-process
    /// transport, whose channel-closure semantics were already clean.
    fn send_shutdown(self) {
        match self {
            PollResponder::Json(tx) => {
                let _ = tx.send(SHUTDOWN_SENTINEL.to_string());
            }
            PollResponder::Typed(tx) => {
                let _ = tx.send(PollBatch::default());
            }
        }
    }

    /// Send a fulfilled batch for this transport. `false` when the reader went away first, so
    /// nobody got the batch.
    fn send_batch(self, baseline: PollBaseline, batch: PollBatch) -> bool {
        match self {
            PollResponder::Json(tx) => {
                let answer = baseline.render(&batch);
                tx.send(answer).is_ok()
            }
            PollResponder::Typed(tx) => tx.send(batch).is_ok(),
        }
    }
}

/// What a parked long-poll waits to be exceeded before it fires.
#[derive(Clone, Copy)]
pub(crate) enum PollBaseline {
    /// A replay or a peek: fire once `latest_seq()` is past `after`, its position. Any
    /// push — waking or not — counts. It marks nothing read.
    Seq { after: Option<u64> },
    /// An immediate read of what is past the cursor. It moves the cursor, and
    /// it never parks.
    Drain,
    /// The agent's own long pull: fire once `latest_seq() > last_served`, read
    /// live, so a pull parked before the cursor moved (an `ack`, another pull,
    /// an auto-passed receipt) neither wakes for nor serves what was read
    /// meanwhile.
    Pull { id: u64 },
    /// The agent's own one-shot read: fire once no batch waits for its `ack`, with what is past
    /// `last_served` then, also when that is nothing. So two of them never get the same batch.
    Take { id: u64 },
    /// The bell: fire once `latest_waking_seq() > last_served`, both read
    /// LIVE at fulfillment time. The dynamic baseline is what closes the
    /// re-arm race in both directions: an unserved waking event fires a
    /// just-armed bell immediately, and a foreground poll advancing
    /// `last_served` under a parked bell keeps it parked instead of firing
    /// it spuriously.
    Served,
    /// A plugin's watch: fire once its batch holds news, read live.
    Watch,
}

impl PollBaseline {
    /// The position that the read starts after, given the one of the daemon's read cursor.
    const fn after(self, last_served: u64) -> Option<u64> {
        match self {
            Self::Seq { after } => after,
            Self::Drain | Self::Pull { .. } | Self::Take { .. } | Self::Served | Self::Watch => {
                Some(last_served)
            }
        }
    }

    /// Whether the cap of a long poll ends its wait with an empty answer.
    const fn expires(self) -> bool {
        !matches!(self, Self::Take { .. })
    }

    /// The answer to a reader on the wire. A watch also gets what it has to confirm.
    fn render(self, batch: &PollBatch) -> String {
        let events = render_poll_array(batch);
        match self {
            Self::Watch => render_watch_answer(&events, batch.confirm),
            Self::Seq { .. }
            | Self::Drain
            | Self::Pull { .. }
            | Self::Take { .. }
            | Self::Served => events,
        }
    }

    /// Whether what it serves moves the daemon's read cursor.
    const fn advances(self) -> bool {
        matches!(self, Self::Drain)
    }
}

/// The batch a pull was served and has not confirmed with an `ack` yet.
#[derive(Clone, Copy)]
struct UnconfirmedPull {
    id: u64,
    through: u64,
    wait: AckWait,
}

/// How long the `ack` of a pull may still take. It ends in two steps, because a loop that was held
/// up sees the first one over while the `ack` is queued.
#[derive(Clone, Copy)]
enum AckWait {
    Open { until: TokioInstant },
    LastCall { until: TokioInstant },
}

impl AckWait {
    const fn until(self) -> TokioInstant {
        match self {
            Self::Open { until } | Self::LastCall { until } => until,
        }
    }

    /// The wait that `now` leaves, or `None` when it is over.
    fn at(self, now: TokioInstant) -> Option<Self> {
        if now < self.until() {
            return Some(self);
        }
        match self {
            Self::Open { .. } => Some(Self::LastCall {
                until: now + tuning::PULL_ACK_LAST_CALL,
            }),
            Self::LastCall { .. } => None,
        }
    }
}

/// A blocked poll, waiting for its [`PollBaseline`] to be exceeded or for
/// `deadline` to elapse. A take has no deadline: the end of the `ack` wait before it is its turn,
/// and an empty answer before that says "no messages" while the daemon holds some.
pub(crate) struct PollWaiter {
    baseline: PollBaseline,
    deadline: Option<TokioInstant>,
    responder: PollResponder,
}

/// Render a poll batch to the `poll` JSON-array string — the single source of
/// truth shared by the immediate `Poll` arm and a fulfilled long-poll, so the
/// two can never drift. Mirrors the per-event `filter_map` the IPC `Poll` arm
/// uses (`surfaced_event_json` returns `None` for an unrenderable event, which
/// is dropped, never `unwrap`ped).
///
/// A `gap` marker leads the array when the reader's cursor aged out: `missed_before` is the cursor
/// of the oldest event that the ring still holds. When the ring also dropped events for its byte
/// cap, the marker adds `lost_to_bytes` and `lost_bytes`, the events and the bytes of body dropped
/// among the events above the reader's cursor, so the agent can tell the user how much was lost. It
/// is synthesized *here*, at render time, and never pushed into the ring: the ring is fed by the
/// user-facing sink, so a real event announcing the loss would itself become a ring entry (and, on
/// the api path, a live `events()` item). It carries no `cursor` — it is a statement about the
/// events that are missing, not one of them — so a reader advancing `--after` off the newest
/// returned `cursor` ignores it naturally.
pub(crate) fn render_poll_array(batch: &PollBatch) -> String {
    let mut lines: Vec<String> = Vec::with_capacity(batch.events.len() + 1);
    if let Some(position) = batch.other_daemon {
        lines.push(format!(
            r#"{{"event":"other_daemon","cursor":"{position}"}}"#
        ));
    }
    if let Some(missed_before) = batch.missed_before {
        let lost = batch
            .byte_losses()
            .map_or_else(String::new, |(events, bytes)| {
                format!(r#","lost_to_bytes":{events},"lost_bytes":{bytes}"#)
            });
        let repeat = if batch.gap_shown {
            r#","repeat":true"#
        } else {
            ""
        };
        lines.push(format!(
            r#"{{"event":"gap","missed_before":"{missed_before}"{lost}{repeat}}}"#
        ));
    }
    let shown = batch.shown_through.unwrap_or(0);
    lines.extend(batch.events.iter().filter_map(|item| {
        let line = crate::emission::surfaced_event_json(item.cursor, &item.event)?;
        // Each line is a JSON object, so the flag goes in after its opening brace.
        Some(match line.strip_prefix('{') {
            Some(rest) if item.cursor.seq() <= shown => format!(r#"{{"repeat":true,{rest}"#),
            Some(_) | None => line,
        })
    }));
    format!("[{}]", lines.join(","))
}

/// The answer to a watch: its events, and the cursor to pass to `ack` once they are delivered.
fn render_watch_answer(events: &str, confirm: Option<Cursor>) -> String {
    let confirm = confirm.map_or_else(|| "null".to_owned(), |cursor| format!(r#""{cursor}""#));
    format!(r#"{{"events":{events},"confirm":{confirm}}}"#)
}

/// The value cluster [`SurfacedState::poll_or_register`] needs beyond its
/// `&mut self` ring/registry handle.
pub(crate) struct PollOrRegisterParams {
    pub(crate) read: PollRead,
    pub(crate) now: TokioInstant,
    pub(crate) responder: PollResponder,
}

/// The surfaced-events ring plus the parked long-poll waiters — the a2a layer's
/// slice of the daemon's surfacing state, held by [`A2aApp`](super::a2a_app::A2aApp)
/// so the daemon engine never names `OutputEvent`.
pub(crate) struct SurfacedState {
    /// Local, seq-ordered record of everything surfaced to the operator/agent —
    /// the history `poll` / `fetch_messages` drain. Fed by the `Output` tap, so
    /// it carries the *same* events the `--output json` stream shows, transient
    /// events included. Cursored by a monotonic local `seq` — deliberately
    /// separate from any cross-node order.
    surfaced_events: SurfacedEvents,
    /// Parked long-poll waiters: blocking `poll` / `fetch_messages` calls that
    /// found the buffer empty and are waiting for a new surfaced event or their
    /// deadline. Bounded by [`POLL_WAITERS_CAP`](crate::a2a::tuning::POLL_WAITERS_CAP);
    /// fulfilled right after a drain, expired by the loop's poll-deadline arm.
    poll_waiters: Vec<PollWaiter>,
    /// The highest seq ever handed to a reader — the daemon-side read cursor.
    /// Only a cursor-less immediate read and an `ack` advance it. A pull and a
    /// watch confirm with the `ack`, since the daemon cannot see whether their
    /// batch reached the agent; past the events that wake no turn, a watch
    /// moves it by itself. In-memory only: a fresh daemon starts at its base,
    /// 0, which is a position too: what the ring loses before the first read is
    /// a gap for that read.
    last_served: u64,
    /// The pull whose `ack` is due. The other parked readers wait for it, so
    /// one event does not reach the agent twice; past its deadline the reader
    /// counts as gone, and the next one gets the event.
    unconfirmed_pull: Option<UnconfirmedPull>,
    /// The highest seq a watch showed. A watch serves an event at or below it again only when it is
    /// a turn still to deliver, so a notice is shown once. Never below `last_served`.
    noticed_through: u64,
    /// The highest `missed_before` a watch reported. A gap at or below it was shown, so it renders
    /// as a repeat and does not fire a watch by itself.
    reported_gap_before: u64,
    /// Whether a plugin ever watched this session: its peers' document merges then pass as background.
    watched: bool,
    /// The seqs whose read receipt was already sent, so a re-read with
    /// `--after` cannot send a second one. A set, not a high-water mark: a
    /// read that jumps ahead with `--after` leaves the frames it skipped owed.
    /// Pruned to the ring.
    receipted: BTreeSet<u64>,
    /// The seqs a foreground read served whose `read` receipt is not sent yet. A read the loop
    /// fulfills later is served where nothing can send, so the receipts wait here for the next
    /// async turn ([`Self::take_read_targets`]). Pruned to the ring, so it holds at most
    /// [`SURFACED_EVENTS_CAP`](crate::a2a::tuning::SURFACED_EVENTS_CAP) seqs.
    owed_receipts: BTreeSet<u64>,
    /// When a foreground poll last ran.
    last_foreground_poll: Option<TokioInstant>,
    /// The reply for a read that gets nothing more, from the time that a newer run replaced this daemon.
    replaced: Option<String>,
    /// The frames served, by the engine's dedup key (author key and id), so a copy that reaches
    /// the tap again is not a second event. The engine drops a copy it still holds; this holds the
    /// line when it does not, and keeps a replay from ringing the bell. Sized past the ring, see
    /// [`SERVED_FRAMES_CAP`](crate::a2a::tuning::SERVED_FRAMES_CAP).
    served_frames: BoundedFifoSet<DedupKey>,
}

/// The frame an event carries, when it carries one. Transient events (a timeout, a return, a
/// report) have no frame and are never a copy of anything.
fn frame_key(event: &OutputEvent) -> Option<DedupKey> {
    match event {
        OutputEvent::Message { message, .. }
        | OutputEvent::Presence { message, .. }
        | OutputEvent::Task { message, .. } => Some(message.dedup_key()),
        OutputEvent::TaskMessage { .. }
        | OutputEvent::Ready { .. }
        | OutputEvent::PeerTimeout { .. }
        | OutputEvent::PeerReturn { .. }
        | OutputEvent::JoinStalled { .. }
        | OutputEvent::Info { .. }
        | OutputEvent::Error { .. }
        | OutputEvent::NicknameHeld { .. }
        | OutputEvent::Superseded { .. }
        | OutputEvent::EventsLost { .. }
        | OutputEvent::PingReport { .. }
        | OutputEvent::TaskTimeout { .. }
        | OutputEvent::TaskOverdue { .. }
        | OutputEvent::CheckinDue { .. }
        | OutputEvent::TaskGap { .. }
        | OutputEvent::Receipt { .. }
        | OutputEvent::StateChanged { .. } => None,
    }
}

/// Whether a plugin's watch serves the event. A peer's heartbeat, a receipt and a peer's document
/// merge change nothing a plugin shows (its turn, transcript, task list or header), so they neither
/// wake a parked watch nor ride in its batch: in a busy room they would respawn the watch and refresh
/// the header with every beat. The agent's own meta merge stays: it changes its role.
fn concerns_watch(event: &OutputEvent) -> bool {
    match event {
        OutputEvent::Presence { message, .. } => !matches!(
            message.kind,
            MessageKind::Presence {
                subtype: PresenceSubtype::Alive
            }
        ),
        OutputEvent::StateChanged {
            channel, is_self, ..
        } => *channel == Channel::Meta && *is_self,
        OutputEvent::Receipt { .. } => false,
        OutputEvent::NicknameHeld { .. }
        | OutputEvent::Superseded { .. }
        | OutputEvent::Ready { .. }
        | OutputEvent::Message { .. }
        | OutputEvent::PeerTimeout { .. }
        | OutputEvent::PeerReturn { .. }
        | OutputEvent::JoinStalled { .. }
        | OutputEvent::Info { .. }
        | OutputEvent::EventsLost { .. }
        | OutputEvent::Error { .. }
        | OutputEvent::PingReport { .. }
        | OutputEvent::Task { .. }
        | OutputEvent::TaskMessage { .. }
        | OutputEvent::TaskTimeout { .. }
        | OutputEvent::TaskOverdue { .. }
        | OutputEvent::CheckinDue { .. }
        | OutputEvent::TaskGap { .. } => true,
    }
}

/// The author and frame id a `read` receipt goes back to.
pub(crate) type ReadTarget = (AuthorKey, String);

fn directed_to_us(message: &Authored, tags: &[&str], me: &AuthorKey) -> Option<ReadTarget> {
    let directed = matches!(
        &message.kind,
        MessageKind::App { tag, to: Some(to), .. }
            if tags.contains(&tag.as_str()) && to == me
    );
    directed.then(|| (message.key(), message.id.as_str().to_owned()))
}

/// A task brief comes by request/response and has no frame id, so its target
/// names the A2A messageId instead.
fn read_target(event: &OutputEvent, me: &AuthorKey) -> Option<ReadTarget> {
    match event {
        OutputEvent::Message {
            message,
            is_self: false,
            ..
        } => directed_to_us(message, &[wire::MSG], me),
        OutputEvent::Task {
            message,
            is_self: false,
            ..
        } => directed_to_us(message, &[wire::STATUS, wire::ARTIFACT], me),
        OutputEvent::TaskMessage {
            id,
            author_key,
            is_self: false,
            ..
        } => Some((*author_key, id.clone())),
        OutputEvent::Message { .. }
        | OutputEvent::Task { .. }
        | OutputEvent::TaskMessage { .. }
        | OutputEvent::Ready { .. }
        | OutputEvent::Presence { .. }
        | OutputEvent::PeerTimeout { .. }
        | OutputEvent::PeerReturn { .. }
        | OutputEvent::JoinStalled { .. }
        | OutputEvent::Info { .. }
        | OutputEvent::Error { .. }
        | OutputEvent::NicknameHeld { .. }
        | OutputEvent::Superseded { .. }
        | OutputEvent::EventsLost { .. }
        | OutputEvent::PingReport { .. }
        | OutputEvent::TaskTimeout { .. }
        | OutputEvent::TaskOverdue { .. }
        | OutputEvent::CheckinDue { .. }
        | OutputEvent::TaskGap { .. }
        | OutputEvent::Receipt { .. }
        | OutputEvent::StateChanged { .. } => None,
    }
}

impl SurfacedState {
    /// The ring of 1 daemon: it draws the name that its cursors carry.
    pub(crate) fn new() -> Self {
        Self {
            surfaced_events: SurfacedEvents::new(tuning::SURFACED_EVENTS_CAP),
            poll_waiters: Vec::new(),
            unconfirmed_pull: None,
            last_served: 0,
            noticed_through: 0,
            reported_gap_before: 0,
            watched: false,
            receipted: BTreeSet::new(),
            owed_receipts: BTreeSet::new(),
            last_foreground_poll: None,
            replaced: None,
            served_frames: BoundedFifoSet::new(tuning::SERVED_FRAMES_CAP),
        }
    }

    /// The waking events no foreground read has served yet. A reader that only pulls (an MCP
    /// client with no push) sees it on each tool result, so it learns that a read is due. The batch
    /// of a pull that may still be confirmed does not count: the answer that carries it would else
    /// say that it waits.
    pub(crate) fn unread(&self) -> usize {
        let on_its_way = self.unconfirmed_pull.map_or(0, |pull| pull.through);
        self.surfaced_events
            .waking_after(self.last_served.max(on_its_way))
    }

    /// Whether the agent has not read all that it will get: an unread event, or the batch of a pull that no `ack`
    /// confirmed yet, which the ring serves again when the wait for it ends.
    fn owes_a_read(&self) -> bool {
        self.unread() > 0 || self.awaits_ack()
    }

    /// Whether `read` can bring nothing from a node that gets no more news: it would wait with no end, or say that
    /// nothing is new.
    pub(crate) fn is_spent_for(&self, read: PollRead) -> bool {
        let latest = self.surfaced_events.latest_seq();
        match read {
            PollRead::Bell | PollRead::Drain | PollRead::Pull { .. } | PollRead::Take { .. } => {
                !self.owes_a_read()
            }
            PollRead::Read { after, .. } => {
                latest <= self.surfaced_events.start_of(after).unwrap_or_default()
            }
            PollRead::Peek { after, long } => {
                long && latest <= self.peek_start(after).unwrap_or_default()
            }
            // The plugin reads the replacement from the node itself.
            PollRead::Watch => false,
        }
    }

    /// The position that a peek starts after: with no `after`, the one of the daemon's read cursor.
    fn peek_start(&self, after: Option<After>) -> Option<u64> {
        match after {
            Some(after) => self.surfaced_events.start_of(after),
            None => Some(self.last_served),
        }
    }

    /// Whether another daemon gave `cursor`.
    pub(crate) fn is_of_another_daemon(&self, cursor: Cursor) -> bool {
        self.surfaced_events.is_of_another_daemon(cursor)
    }

    /// Record a surfaced event in the ring (the `Output` tap drain).
    pub(crate) fn push(&mut self, event: OutputEvent) {
        if let Some(key) = frame_key(&event)
            && !self.served_frames.insert(key)
        {
            return;
        }
        if let OutputEvent::Superseded {
            nickname,
            run,
            state_file,
        } = &event
        {
            let refusal = SendError::Superseded { newer_run: *run };
            let words = ipc_command::refusal_text(&refusal, nickname, state_file.as_deref());
            self.replaced = Some(ipc::json_error(&words));
        }
        // A receipt or a heartbeat neither wakes the agent nor matters to a watch: when the session has
        // read everything before it, the cursor passes it at once, so a pull never serves it as news. A
        // peer's document merge is passed too once a plugin watches the session, so a watch parked over
        // a busy room never falls into a gap; a session that only pulls still reads it as an event.
        let document_merge = matches!(event, OutputEvent::StateChanged { .. });
        let background = !super::node::wakes(&event)
            && !concerns_watch(&event)
            && (self.watched || !document_merge);
        let seq = self.surfaced_events.push(event);
        if background && self.last_served + 1 == seq {
            self.last_served = seq;
            self.noticed_through = self.noticed_through.max(seq);
        }
    }

    /// The events surfaced after the `after` seq cursor, in surfacing order —
    /// the single source of truth for the CLI socket `poll` and the typed
    /// in-process `Poll` (api `fetch` / MCP `fetch_messages`). Reads the local
    /// [`surfaced_events`](Self::surfaced_events) ring, so one `seq` cursor walks chat, presence, task legs, and the
    /// transient events alike. Join-horizon needs no re-filtering here: a
    /// pre-join message is never *surfaced*, so it never entered this ring.
    ///
    /// An aged-out cursor is reported to the caller in the returned
    /// [`PollBatch::missed_before`], **not** by emitting an `info`/`error`
    /// through the daemon's user-facing sink: that sink carries the
    /// surfaced-events tap, so a notice emitted here would feed straight back
    /// into the very ring being polled (and, on the api/Capture path, into
    /// the live `events()` subscription). Purely developer-facing diagnostics
    /// still go to `tracing`.
    pub(crate) fn poll_since(&self, after: Option<u64>) -> PollBatch {
        let (mut events, mut missed_before) = self.surfaced_events.since(after);
        // Cap the response to the fixed IPC window. The ring is sized to match
        // the window (see `SURFACED_EVENTS_CAP`), so in the steady state this is
        // a no-op; it only trims if a future ring grows past the window.
        if events.len() > tuning::POLL_RESPONSE_MAX_MSGS {
            let drop_count = events.len() - tuning::POLL_RESPONSE_MAX_MSGS;
            events.drain(0..drop_count);
            tracing::debug!(dropped = drop_count, "poll: response capped to the window");
            // Trimming drops events the caller had not seen — the same loss as
            // an aged-out cursor, and it must be reported the same way. The
            // surviving front is the new floor.
            missed_before = events
                .first()
                .map(|item| item.cursor.seq())
                .or(missed_before);
        }
        tracing::debug!(returned = events.len(), missed_before, "poll served");
        let (lost_to_bytes, lost_bytes) = after
            .and_then(|after| self.surfaced_events.byte_losses_above(after))
            .unwrap_or_default();
        PollBatch {
            events,
            missed_before: missed_before.and_then(|seq| self.surfaced_events.cursor(seq)),
            other_daemon: None,
            confirm: None,
            lost_to_bytes,
            lost_bytes,
            shown_through: None,
            gap_shown: false,
        }
    }

    /// What a watch serves: every event past the read cursor that was not shown yet, and each shown
    /// one that is a turn still to deliver, marked as a repeat.
    fn watch_batch(&self) -> PollBatch {
        let mut batch = self.poll_since(Some(self.last_served));
        batch.events.retain(|item| self.watch_serves(item));
        batch.shown_through = Some(self.noticed_through);
        batch.gap_shown = batch
            .missed_before
            .is_some_and(|missed_before| missed_before.seq() <= self.reported_gap_before);
        // The newest event, or with a gap alone the event before the oldest that the ring holds.
        batch.confirm = batch.events.last().map(|item| item.cursor).or_else(|| {
            let oldest = batch.missed_before?;
            self.surfaced_events.cursor(oldest.seq().checked_sub(1)?)
        });
        batch
    }

    /// Whether a watch serves the event of `item`, which is past the read cursor.
    fn watch_serves(&self, item: &SurfacedEvent) -> bool {
        super::node::pushes(&item.event)
            || (item.cursor.seq() > self.noticed_through && concerns_watch(&item.event))
    }

    /// Whether a watch has news: an event to serve, or a gap not reported yet. A turn still to
    /// deliver is news too, however often it was shown. The loop asks on every turn, so this
    /// builds no batch.
    fn watch_has_news(&self) -> bool {
        let has_event = self
            .surfaced_events
            .tail(self.last_served)
            .any(|item| self.watch_serves(item));
        let gap = self.surfaced_events.missed_before(self.last_served);
        has_event || gap.is_some_and(|missed_before| missed_before > self.reported_gap_before)
    }

    /// Confirm that the session read everything up to `through`: a plugin delivered the turn, or
    /// read a gap. Moves the read cursor forward only, takes no cursor that this daemon did not give,
    /// and owes the read receipts of what it passes. Answers where the cursor stands: `None` before
    /// the first event.
    pub(crate) fn ack(&mut self, through: Cursor, now: TokioInstant) -> Option<Cursor> {
        let through = self.surfaced_events.held(through).unwrap_or_default();
        // An `ack` of position 0, or of another daemon, is no read and no poll of this one.
        if through > 0 {
            self.last_foreground_poll = Some(now);
            self.advance_served_to(through);
            self.advance_past_quiet_events();
        }
        self.surfaced_events.cursor(self.last_served)
    }

    /// The client cancelled the call of the pull `id`, so nobody reads its batch: the next reader
    /// gets it at once, with no wait for an `ack`.
    pub(crate) fn withdraw_pull(&mut self, id: u64) {
        self.unconfirmed_pull = self.unconfirmed_pull.filter(|pull| pull.id != id);
        self.poll_waiters.retain(|waiter| {
            !matches!(
                waiter.baseline,
                PollBaseline::Pull { id: parked } | PollBaseline::Take { id: parked } if parked == id
            )
        });
    }

    /// Move the read cursor to `target` when it is ahead, and owe the receipts of what it passes.
    fn advance_served_to(&mut self, target: u64) {
        if target <= self.last_served {
            return;
        }
        let (passed, _) = self.surfaced_events.since(Some(self.last_served));
        let passed_seqs = passed.iter().map(|item| item.cursor.seq());
        let reached = passed_seqs.take_while(|seq| *seq <= target);
        self.owed_receipts
            .extend(reached.filter(|seq| !self.receipted.contains(seq)));
        self.last_served = target;
        self.noticed_through = self.noticed_through.max(target);
        if let Some(oldest) = self.surfaced_events.oldest_seq() {
            self.owed_receipts = self.owed_receipts.split_off(&oldest);
        }
    }

    /// Move the read cursor past the shown events that wake no turn (presence, document merges,
    /// progress beats, own echoes), up to the first turn still to deliver. A watch shows them once,
    /// so no plugin has to confirm them. A gap in the ring stops it: the plugin confirms a gap.
    fn advance_past_quiet_events(&mut self) {
        let (pending, _) = self.surfaced_events.since(Some(self.last_served));
        let mut next = self.last_served;
        for item in pending {
            let seq = item.cursor.seq();
            if seq != next + 1 || seq > self.noticed_through || super::node::pushes(&item.event) {
                break;
            }
            next = seq;
        }
        self.advance_served_to(next);
    }

    /// Register a blocking poll with its wait [`PollBaseline`].
    ///
    /// Returns `None` once the waiter is parked. If the registry is at
    /// `POLL_WAITERS_CAP`, the waiter is **not** parked and the responder is
    /// handed back so the caller degrades to an immediate (empty) response —
    /// the registry can never grow without bound.
    pub(crate) fn register_poll_waiter(
        &mut self,
        baseline: PollBaseline,
        deadline: TokioInstant,
        responder: PollResponder,
    ) -> Option<PollResponder> {
        if self.poll_waiters.len() >= tuning::POLL_WAITERS_CAP {
            return Some(responder);
        }
        self.poll_waiters.push(PollWaiter {
            baseline,
            deadline: baseline.expires().then_some(deadline),
            responder,
        });
        None
    }

    /// The frames that foreground reads served since the last call and that are owed a `read`
    /// receipt, each reported once, however the read was served: at once, or parked and fulfilled
    /// by the loop. A bell and a peek serve nothing that counts as read, so they owe none.
    pub(crate) fn take_read_targets(&mut self, me: &AuthorKey) -> Vec<ReadTarget> {
        let mut targets = Vec::new();
        for seq in std::mem::take(&mut self.owed_receipts) {
            if let Some(target) = self
                .surfaced_events
                .get(seq)
                .and_then(|event| read_target(event, me))
                && self.receipted.insert(seq)
            {
                targets.push(target);
            }
        }
        if let Some(oldest) = self.surfaced_events.oldest_seq() {
            self.receipted = self.receipted.split_off(&oldest);
        }
        targets
    }

    /// Whether a cursor-less long poll (a bell) is parked here.
    pub(crate) fn has_parked_bell(&self) -> bool {
        // A parked watch or pull listens as a bell does: the agent hears what arrives.
        self.poll_waiters.iter().any(|waiter| {
            matches!(
                waiter.baseline,
                PollBaseline::Served | PollBaseline::Watch | PollBaseline::Pull { .. }
            )
        })
    }

    /// Whole seconds since a foreground poll last ran, or `None` before the
    /// first one.
    pub(crate) fn last_poll_secs_ago(&self, now: TokioInstant) -> Option<u64> {
        self.last_foreground_poll
            .map(|polled| now.saturating_duration_since(polled).as_secs())
    }

    /// Hand `batch` to the reader, then, when the read counts as reading, move the read cursor past
    /// it and owe its frames their `read` receipts. A reader that went away before the batch
    /// reached it read nothing: the cursor stays, the bell still rings for those events, and no
    /// sender is told they were read.
    ///
    /// A pull marks nothing read here either: its `ack` does.
    fn serve(
        &mut self,
        baseline: PollBaseline,
        batch: PollBatch,
        (responder, now): (PollResponder, TokioInstant),
    ) {
        let through = batch.events.last().map(|item| item.cursor.seq());
        let served: Vec<u64> = if baseline.advances() {
            batch.events.iter().map(|item| item.cursor.seq()).collect()
        } else {
            Vec::new()
        };
        let gap = batch.missed_before.map(Cursor::seq);
        if !responder.send_batch(baseline, batch) {
            return;
        }
        if let PollBaseline::Pull { id } | PollBaseline::Take { id } = baseline {
            self.unconfirmed_pull = through.map(|through| UnconfirmedPull {
                id,
                through,
                wait: AckWait::Open {
                    until: now + tuning::PULL_ACK_WAIT,
                },
            });
            return;
        }
        if matches!(baseline, PollBaseline::Watch) {
            // The watch examined the whole ring, the events it leaves out included: they count as shown.
            self.noticed_through = self.noticed_through.max(self.surfaced_events.latest_seq());
            self.reported_gap_before = self.reported_gap_before.max(gap.unwrap_or(0));
            self.advance_past_quiet_events();
            return;
        }
        if let Some(newest) = served.last() {
            self.last_served = self.last_served.max(*newest);
            self.noticed_through = self.noticed_through.max(self.last_served);
        }
        let unreceipted = served
            .into_iter()
            .filter(|seq| !self.receipted.contains(seq));
        self.owed_receipts.extend(unreceipted);
        if let Some(oldest) = self.surfaced_events.oldest_seq() {
            self.owed_receipts = self.owed_receipts.split_off(&oldest);
        }
    }

    /// Serve a `poll` / `fetch_messages` read, blocking if asked. The single
    /// policy shared by the CLI/IPC and in-process arms so they can't drift.
    /// See [`PollRead`] for what each kind of read serves and marks read:
    /// - an immediate read serves now;
    /// - a long read with a cursor responds at once on any event past it, else
    ///   parks a [`PollBaseline::Seq`] waiter;
    /// - the bell responds at once when an unserved *waking* event (or a gap)
    ///   exists, else parks a [`PollBaseline::Served`] waiter.
    ///
    /// `now` is the registration instant (passed in so tests can pin it).
    pub(crate) fn poll_or_register(&mut self, params: PollOrRegisterParams) {
        let PollOrRegisterParams {
            read,
            now,
            responder,
        } = params;
        // A CLI replay (`poll --after N --long`) and a plugin's watch stamp the
        // clock too; that is harmless, because each holds the bell lock, so the
        // bell is already armed and the task is not stalled.
        if read.is_foreground() {
            self.last_foreground_poll = Some(now);
        }
        // Such a reader learns it at once: no event can come that its cursor is before.
        let other_daemon = matches!(
            read.after(),
            Some(After::Cursor(cursor)) if self.is_of_another_daemon(cursor)
        )
        .then(|| self.surfaced_events.newest_position());
        let baseline = match read {
            PollRead::Bell => PollBaseline::Served,
            PollRead::Drain => PollBaseline::Drain,
            PollRead::Pull { id } => PollBaseline::Pull { id },
            PollRead::Take { id } => PollBaseline::Take { id },
            PollRead::Read { after, .. } => PollBaseline::Seq {
                after: self.surfaced_events.start_of(after),
            },
            PollRead::Peek { after, .. } => PollBaseline::Seq {
                after: self.peek_start(after),
            },
            PollRead::Watch => {
                self.watched = true;
                PollBaseline::Watch
            }
        };
        let mut batch = match baseline {
            PollBaseline::Watch => self.watch_batch(),
            PollBaseline::Seq { .. }
            | PollBaseline::Drain
            | PollBaseline::Pull { .. }
            | PollBaseline::Take { .. }
            | PollBaseline::Served => self.poll_since(baseline.after(self.last_served)),
        };
        // A gap is news even for a bell: the caller must learn it lost events
        // rather than park as if it were up to date. A watch already told of a
        // gap waits for news instead, so a gap alone cannot spin it.
        let free = !self.awaits_ack();
        let waits_for_its_turn = read.is_long() || matches!(baseline, PollBaseline::Take { .. });
        batch.other_daemon = other_daemon;
        let fire_now: bool = other_daemon.is_some()
            || !waits_for_its_turn
            || match baseline {
                PollBaseline::Served => {
                    free && (batch.missed_before.is_some()
                        || self.surfaced_events.latest_waking_seq() > self.last_served)
                }
                PollBaseline::Pull { .. } => {
                    free && (batch.missed_before.is_some() || !batch.events.is_empty())
                }
                PollBaseline::Take { .. } => free,
                PollBaseline::Seq { .. } | PollBaseline::Drain => {
                    batch.missed_before.is_some() || !batch.events.is_empty()
                }
                PollBaseline::Watch => free && self.watch_has_news(),
            };
        if fire_now {
            self.serve(baseline, batch, (responder, now));
            return;
        }
        let deadline = now + Duration::from_millis(tuning::longpoll_max_ms());
        if matches!(baseline, PollBaseline::Watch) {
            // One watch per daemon: a plugin that reloads replaces its last watch, so reloads
            // cannot fill the waiter slots. The one replaced gets the empty answer. A pull replaces
            // none: two agents of one session would end each other's for ever.
            let (old, kept): (Vec<PollWaiter>, Vec<PollWaiter>) =
                std::mem::take(&mut self.poll_waiters)
                    .into_iter()
                    .partition(|waiter| matches!(waiter.baseline, PollBaseline::Watch));
            self.poll_waiters = kept;
            for waiter in old {
                waiter.responder.send_empty(waiter.baseline);
            }
        }
        // Registry full: the read gets its answer at once.
        if let Some(unregistered) = self.register_poll_waiter(baseline, deadline, responder) {
            if matches!(baseline, PollBaseline::Take { .. }) {
                // An empty answer says that there is no news, which a take that waits for its turn cannot know.
                unregistered.send_refusal(&ipc::json_error(
                    "too many reads wait on this daemon: nothing was read, so read again",
                ));
            } else {
                unregistered.send_empty(baseline);
            }
        }
    }

    /// Deliver to every parked waiter whose baseline has been exceeded —
    /// `latest_seq()` for a [`PollBaseline::Seq`], the live
    /// `latest_waking_seq() > last_served` condition for the bell. Called
    /// right after a drain each loop iteration; the batch is computed via
    /// [`poll_since`](Self::poll_since) so the response cap + logging match
    /// an immediate poll exactly.
    ///
    /// One pull goes first, whatever order the waiters parked in, and the
    /// other readers of the cursor wait for its `ack`: they must judge what is
    /// left after it, or a bell rings for an event that a pull took.
    pub(crate) fn fulfill_ready_poll_waiters(&mut self) {
        self.fulfill_poll_waiters_at(TokioInstant::now());
    }

    /// Whether the batch of a pull still waits for its `ack`. Each turn of the loop ends the wait
    /// that is over, in [`Self::settle_pull`].
    fn awaits_ack(&self) -> bool {
        self.unconfirmed_pull
            .is_some_and(|pull| pull.through > self.last_served)
    }

    /// Forget the pull that was confirmed, or whose wait is over at `now`.
    fn settle_pull(&mut self, now: TokioInstant) {
        self.unconfirmed_pull = self
            .unconfirmed_pull
            .filter(|pull| pull.through > self.last_served)
            .and_then(|pull| {
                let wait = pull.wait.at(now)?;
                Some(UnconfirmedPull { wait, ..pull })
            });
    }

    fn fulfill_poll_waiters_at(&mut self, now: TokioInstant) {
        let latest = self.surfaced_events.latest_seq();
        self.serve_parked(now, |waiter| match waiter.baseline {
            PollBaseline::Seq { after } => after.unwrap_or_default() < latest,
            PollBaseline::Drain
            | PollBaseline::Pull { .. }
            | PollBaseline::Take { .. }
            | PollBaseline::Served
            | PollBaseline::Watch => false,
        });
        self.settle_pull(now);
        self.refuse_spent_waiters();
        if self.awaits_ack() {
            return;
        }
        // One at a time: the next reader gets what is left after the `ack` of this one.
        while let Some(index) = self.next_cursor_reader() {
            let waiter = self.poll_waiters.remove(index);
            let batch = self.poll_since(Some(self.last_served));
            self.serve(waiter.baseline, batch, (waiter.responder, now));
            if self.awaits_ack() {
                return;
            }
        }
        let watch_is_parked = self
            .poll_waiters
            .iter()
            .any(|waiter| matches!(waiter.baseline, PollBaseline::Watch));
        if watch_is_parked && self.watch_has_news() {
            self.serve_parked(now, |waiter| matches!(waiter.baseline, PollBaseline::Watch));
        }
        if self.surfaced_events.latest_waking_seq() > self.last_served {
            self.serve_parked(now, |waiter| {
                matches!(waiter.baseline, PollBaseline::Served)
            });
        }
    }

    /// A replaced daemon gets no more news, so a parked read that it owes nothing to would end empty. It hears why,
    /// as a read that comes now does. A `Seq` read that still waits has read up to the latest event.
    fn refuse_spent_waiters(&mut self) {
        let Some(refusal) = &self.replaced else {
            return;
        };
        let owes_nothing = !self.owes_a_read();
        let (spent, waiting): (Vec<PollWaiter>, Vec<PollWaiter>) =
            std::mem::take(&mut self.poll_waiters)
                .into_iter()
                .partition(|waiter| match waiter.baseline {
                    PollBaseline::Seq { .. } => true,
                    PollBaseline::Drain
                    | PollBaseline::Pull { .. }
                    | PollBaseline::Take { .. }
                    | PollBaseline::Served => owes_nothing,
                    PollBaseline::Watch => false,
                });
        self.poll_waiters = waiting;
        for waiter in spent {
            waiter.responder.send_refusal(refusal);
        }
    }

    /// The parked reader of the cursor that is served next: a take at once, a pull when there is news.
    fn next_cursor_reader(&self) -> Option<usize> {
        let news = self.surfaced_events.latest_seq() > self.last_served;
        self.poll_waiters
            .iter()
            .position(|waiter| match waiter.baseline {
                PollBaseline::Take { .. } => true,
                PollBaseline::Pull { .. } => news,
                PollBaseline::Seq { .. }
                | PollBaseline::Drain
                | PollBaseline::Served
                | PollBaseline::Watch => false,
            })
    }

    /// Serve every parked waiter that `ready` picks, and keep the others parked.
    fn serve_parked(&mut self, now: TokioInstant, ready: impl Fn(&PollWaiter) -> bool) {
        if !self.poll_waiters.iter().any(&ready) {
            return; // nothing advanced; cheap fast path
        }
        let (ready, still_waiting): (Vec<PollWaiter>, Vec<PollWaiter>) =
            std::mem::take(&mut self.poll_waiters)
                .into_iter()
                .partition(|waiter| ready(waiter));
        self.poll_waiters = still_waiting;
        for waiter in ready {
            let batch = match waiter.baseline {
                PollBaseline::Watch => self.watch_batch(),
                PollBaseline::Seq { .. }
                | PollBaseline::Drain
                | PollBaseline::Pull { .. }
                | PollBaseline::Take { .. }
                | PollBaseline::Served => self.poll_since(waiter.baseline.after(self.last_served)),
            };
            self.serve(waiter.baseline, batch, (waiter.responder, now));
        }
    }

    /// The earliest waiter deadline, or the deadline of a pull's `ack`, for the
    /// loop's `sleep_until_opt` arm. `None` makes that arm pend forever.
    pub(crate) fn earliest_poll_deadline(&self) -> Option<TokioInstant> {
        let waiters = self
            .poll_waiters
            .iter()
            .filter_map(|waiter| waiter.deadline);
        let ack = self.unconfirmed_pull.map(|pull| pull.wait.until());
        waiters.chain(ack).min()
    }

    /// Send the empty (timeout) result to every waiter whose deadline has
    /// passed and drop it.
    pub(crate) fn expire_poll_waiters(&mut self, now: TokioInstant) {
        let survivors: Vec<PollWaiter> = std::mem::take(&mut self.poll_waiters)
            .into_iter()
            .filter_map(|waiter| {
                if waiter.deadline.is_some_and(|deadline| deadline <= now) {
                    waiter.responder.send_empty(waiter.baseline);
                    None
                } else {
                    Some(waiter)
                }
            })
            .collect();
        self.poll_waiters = survivors;
    }

    /// Drain every parked waiter with the clean-shutdown result — called on
    /// event-loop shutdown so a held long-poll ends cleanly (exit 0) instead
    /// of re-issuing into a socket that is about to vanish.
    pub(crate) fn close_poll_waiters(&mut self) {
        for waiter in std::mem::take(&mut self.poll_waiters) {
            waiter.responder.send_shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, LazyLock, Mutex};
    use std::time::Duration;

    use habilis_network::protocol::messages::Authored;
    use habilis_network::protocol::{
        AppFrameParams, AuthorKey, Channel, Identity, MeshId, Message, MessageKind, Nickname,
    };
    use tokio::sync::oneshot;
    use tokio::time::Instant as TokioInstant;

    use super::{
        PollBaseline, PollOrRegisterParams, PollResponder, SurfacedEvents, SurfacedState,
        render_poll_array,
    };
    use crate::a2a::after::After;
    use crate::a2a::cursor::Cursor;
    use crate::a2a::poll_read::PollRead;
    use crate::a2a::{TaskState, status_update_params, tuning, wire};
    use crate::emission::{LegNews, OutputEvent};

    /// The cursor that the daemon of `state` gave to its event `seq`.
    fn own(state: &SurfacedState, seq: u64) -> Cursor {
        state.surfaced_events.cursor(seq).expect("a seq from 1")
    }

    /// The field that names the event `seq` in an answer of the daemon of `state`.
    fn cursor_field(state: &SurfacedState, seq: u64) -> String {
        format!(r#""cursor":"{}""#, own(state, seq))
    }

    fn nick(name: &str) -> Nickname {
        Nickname::try_new(name).expect("valid test nickname")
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

    fn key_of(name: &str) -> AuthorKey {
        identity_of(name).author_key()
    }

    fn sized_event(bytes: usize) -> OutputEvent {
        OutputEvent::StateChanged {
            channel: Channel::Meta,
            event: Box::new(
                Message::fixture(MessageKind::Meta, &"x".repeat(bytes))
                    .sign(&Identity::generate())
                    .authored(),
            ),
            document: None,
            is_self: false,
        }
    }

    #[test]
    fn the_ring_holds_at_most_the_byte_cap_of_bodies() {
        let mut buffer = SurfacedEvents::with_byte_cap(1000, 16 * 1024);
        let mut newest = 0;
        for _ in 0..160 {
            newest = buffer.push(sized_event(1024));
        }

        assert_eq!(
            buffer.held_bytes(),
            16 * 1024,
            "10 times the cap offered, the cap held"
        );
        assert_eq!(buffer.count(), 16, "the oldest events left");
        assert_eq!(buffer.latest_seq(), newest, "the newest event stays");
        assert_eq!(buffer.lost_to_bytes(), 144, "the loss is counted");
    }

    /// A task leg's file part shows as `[file <name>]` in its text, so the cap must count the
    /// part itself: else 1000 legs each holding a large inline file pass under a cap of bytes.
    #[test]
    fn the_ring_counts_the_non_text_parts_of_a_task_message() {
        const KIB: usize = 1024;
        let mut buffer = SurfacedEvents::with_byte_cap(1000, 16 * KIB);
        for index in 0..160 {
            let mut message = crate::a2a::Message::text(crate::a2a::Role::User, "short brief");
            message.parts.push(crate::a2a::Part {
                raw: Some("r".repeat(KIB)),
                filename: Some("notes.bin".to_owned()),
                ..crate::a2a::Part::default()
            });
            buffer.push(OutputEvent::TaskMessage {
                id: format!("m{index}"),
                ts: habilis_network::protocol::UnixSecs::ZERO,
                mesh: String::from("mesh"),
                author: String::from("initiator"),
                author_key: key_of("initiator"),
                peer: String::from("worker"),
                task_id: String::from("t"),
                state: Some(TaskState::Working),
                text: "[file notes.bin]".to_owned(),
                label: None,
                payload: Some(Box::new(crate::a2a::NonTextParts::of(message))),
                is_self: true,
            });
        }

        assert!(
            buffer.held_bytes() <= 16 * KIB,
            "10 times the cap of file parts offered, the ring holds {} bytes",
            buffer.held_bytes()
        );
        assert!(
            buffer.count() < 16,
            "each leg holds more than 1 KiB, so fewer than 16 fit: {}",
            buffer.count()
        );
        assert!(
            buffer.lost_to_bytes() > 0,
            "the byte cap dropped the oldest legs"
        );
    }

    /// A State change keeps the whole document in the ring, so the byte cap counts it.
    #[test]
    fn the_ring_counts_the_document_of_a_state_change() {
        const MIB: usize = 1024 * 1024;
        let mut buffer = SurfacedEvents::with_byte_cap(1000, 4 * MIB);
        for _ in 0..40 {
            let document = serde_json::json!({ "notes": "x".repeat(MIB) });
            buffer.push(OutputEvent::StateChanged {
                channel: Channel::State,
                event: Box::new(
                    Message::fixture(MessageKind::State, "{}")
                        .sign(&Identity::generate())
                        .authored(),
                ),
                document: Some(Arc::new(document)),
                is_self: false,
            });
        }

        assert!(
            buffer.count() <= 4,
            "40 documents of 1 MiB under a cap of 4 MiB: the ring holds {} events",
            buffer.count()
        );
        assert!(
            buffer.held_bytes() <= 4 * MIB,
            "the ring holds {} bytes",
            buffer.held_bytes()
        );
    }

    /// Sizing a document serializes it, so the ring sizes an event once, when it is pushed, and
    /// reads the stored size when the event is dropped.
    #[test]
    fn the_ring_sizes_a_document_once_per_event_not_again_when_it_drops_the_event() {
        const MIB: usize = 1024 * 1024;
        let mut buffer = SurfacedEvents::with_byte_cap(1000, 4 * MIB);
        super::DOCUMENT_SIZINGS.with(|count| count.set(0));
        for _ in 0..40 {
            let document = serde_json::json!({ "notes": "x".repeat(MIB) });
            buffer.push(OutputEvent::StateChanged {
                channel: Channel::State,
                event: Box::new(
                    Message::fixture(MessageKind::State, "{}")
                        .sign(&Identity::generate())
                        .authored(),
                ),
                document: Some(Arc::new(document)),
                is_self: false,
            });
        }

        assert!(
            buffer.count() <= 4,
            "the byte cap dropped the oldest events"
        );
        assert_eq!(
            super::DOCUMENT_SIZINGS.with(std::cell::Cell::get),
            40,
            "one sizing for each of the 40 pushes, and none for the drops"
        );
    }

    #[test]
    fn a_reader_behind_the_byte_eviction_gets_a_gap() {
        let mut buffer = SurfacedEvents::with_byte_cap(1000, 4 * 1024);
        for _ in 0..20 {
            buffer.push(sized_event(1024));
        }

        let (events, missed_before) = buffer.since(Some(2));

        assert_eq!(events.len(), 4, "only the retained window");
        assert_eq!(
            missed_before,
            Some(17),
            "the gap names the oldest retained seq"
        );
    }

    /// No cap on one body: a legal body that is bigger than the byte cap stays when it is alone,
    /// and goes when the next event arrives.
    #[test]
    fn one_body_over_the_byte_cap_stays_while_it_is_alone() {
        let mut buffer = SurfacedEvents::with_byte_cap(1000, 1024);

        buffer.push(sized_event(4096));
        assert_eq!(
            buffer.count(),
            1,
            "the event that just arrived is not dropped"
        );
        assert_eq!(
            buffer.held_bytes(),
            4096,
            "the body is counted whole, over the cap or not"
        );

        buffer.push(sized_event(10));
        assert_eq!(buffer.count(), 1, "the big body leaves for the next event");
        assert_eq!(
            buffer.held_bytes(),
            10,
            "the bytes of the dropped body leave the count"
        );
    }

    /// A state that byte-evicted the first 16 of 20 events of 1 KiB under a cap of 4 KiB.
    fn state_after_byte_eviction() -> SurfacedState {
        let mut state = SurfacedState::new();
        state.surfaced_events = SurfacedEvents::with_byte_cap(1000, 4 * 1024);
        for _ in 0..20 {
            state.surfaced_events.push(sized_event(1024));
        }
        state
    }

    /// The counts are for the events above the reader's cursor: a reader that read seq 15 misses
    /// seq 16 only, not the 15 that left before it read them.
    #[test]
    fn a_reader_gets_only_the_byte_losses_above_its_cursor() {
        let state = state_after_byte_eviction();

        let batch = state.poll_since(Some(15));

        assert_eq!(
            batch.missed_before.map(Cursor::seq),
            Some(17),
            "the reader missed seq 16"
        );
        assert_eq!(batch.lost_to_bytes, 1, "one event above the cursor");
        assert_eq!(batch.lost_bytes, 1024, "the body of seq 16 was 1 KiB");
        assert_eq!(
            batch.byte_losses(),
            Some((1, 1024)),
            "the gap marker and the MCP result read the counts here"
        );
    }

    /// A reader with no gap gets no counts, whatever the ring dropped before it.
    #[test]
    fn a_reader_with_no_gap_gets_no_byte_losses() {
        let state = state_after_byte_eviction();

        let batch = state.poll_since(Some(16));

        assert_eq!(batch.missed_before, None, "the reader missed nothing");
        assert_eq!(batch.lost_to_bytes, 0, "no event lost above the cursor");
        assert_eq!(
            batch.byte_losses(),
            None,
            "a reader that lost nothing is told nothing about losses"
        );
    }

    /// The CLI marker for a reader with a gap carries the counts above its cursor.
    #[test]
    fn the_cli_gap_marker_carries_the_counts_above_the_reader_cursor() {
        let state = state_after_byte_eviction();

        assert!(
            render_poll_array(&state.poll_since(Some(15))).starts_with(&format!(
                r#"[{{"event":"gap","missed_before":"{}","lost_to_bytes":1,"lost_bytes":1024}}"#,
                own(&state, 17)
            )),
            "the marker counts seq 16 only"
        );
        assert!(
            !render_poll_array(&state.poll_since(Some(16))).contains("lost_to_bytes"),
            "a reader with no gap gets no counts"
        );
    }

    /// The marks are bounded: ten times the capacity of events leaves `capacity` marks, and a
    /// cursor older than the oldest mark gets no counts.
    #[test]
    fn the_eviction_marks_stay_at_the_capacity_and_an_old_cursor_gets_no_counts() {
        let mut buffer = SurfacedEvents::with_byte_cap(8, 1024);
        for _ in 0..80 {
            buffer.push(sized_event(1024));
        }

        assert_eq!(buffer.evictions.len(), 8, "the marks stop at the capacity");
        assert_eq!(
            buffer.byte_losses_above(1),
            None,
            "too old: the count is unknown"
        );
        assert!(
            buffer.byte_losses_above(79).is_some(),
            "a cursor behind by one event is known"
        );
    }

    /// The gap marker is what the agent reads. When the byte cap dropped events, it says how many
    /// events and how many bytes were lost among the events above the reader's cursor, so a loss
    /// is never silent. The marker carries no counts while the byte cap dropped none of them.
    #[test]
    fn the_gap_marker_counts_the_events_and_bytes_that_the_byte_cap_dropped() {
        let mut buffer = SurfacedEvents::with_byte_cap(1000, 4 * 1024);
        for _ in 0..20 {
            buffer.push(sized_event(1024));
        }
        let (events, missed_before) = buffer.since(Some(2));
        let batch = super::PollBatch {
            events,
            missed_before: missed_before.and_then(|seq| buffer.cursor(seq)),
            lost_to_bytes: buffer.lost_to_bytes(),
            lost_bytes: buffer.lost_bytes(),
            ..super::PollBatch::default()
        };

        assert!(
            render_poll_array(&batch).starts_with(&format!(
                r#"[{{"event":"gap","missed_before":"{}","lost_to_bytes":16,"lost_bytes":16384}}"#,
                buffer.cursor(17).expect("a seq from 1")
            )),
            "the marker says how much the byte cap dropped: {}",
            render_poll_array(&batch)
        );
    }

    fn peer_return(name: &str) -> OutputEvent {
        OutputEvent::PeerReturn {
            nickname: nick(name),
            key: key_of(name),
        }
    }

    /// A meta/state document echo — pollable but non-waking.
    fn meta_changed() -> OutputEvent {
        OutputEvent::StateChanged {
            channel: Channel::Meta,
            event: Box::new(
                Message::fixture(MessageKind::Meta, "{}")
                    .sign(&Identity::generate())
                    .authored(),
            ),
            document: Some(Arc::new(serde_json::json!({}))),
            is_self: true,
        }
    }

    fn self_task_echo() -> OutputEvent {
        let message = status_update_params::test_status_frame(
            &MeshId::from("test"),
            TaskState::Working,
            Some(key_of("initiator")),
        );
        OutputEvent::Task {
            message: Box::new(message.sign(&Identity::generate()).authored()),
            is_self: true,
            to_name: None,
            news: LegNews::Quiet,
        }
    }

    fn directed_frame(tag: &str, author: &str, to: &str) -> Authored {
        directed_frame_raw(tag, author, to)
            .sign(identity_of(author))
            .authored()
    }

    /// A directed frame whose author is called `author`, signed by the peer called `signer`.
    fn directed_frame_named(tag: &str, author: &str, signer: &str, to: &str) -> Authored {
        directed_frame_raw(tag, author, to)
            .sign(identity_of(signer))
            .authored()
    }

    fn directed_frame_raw(tag: &str, author: &str, to: &str) -> Message {
        Message::new_app(
            &MeshId::from("test"),
            &nick(author),
            AppFrameParams::new(wire::app_tag(tag), Some(key_of(to)), None, "{}".into()),
        )
    }

    fn directed_msg_event(author: &str, to: &str, is_self: bool) -> OutputEvent {
        OutputEvent::Message {
            message: Box::new(directed_frame(wire::MSG, author, to)),
            is_self,
            to_name: None,
        }
    }

    /// An immediate foreground read with `after`, then the receipts it owes to `me`.
    fn read(state: &mut SurfacedState, after: Option<After>) -> Vec<super::ReadTarget> {
        let (tx, _rx) = oneshot::channel::<super::PollBatch>();
        state.poll_or_register(PollOrRegisterParams {
            read: PollRead::new(after, false, false),
            now: TokioInstant::now(),
            responder: PollResponder::Typed(tx),
        });
        state.take_read_targets(&key_of("me"))
    }

    /// `fetch_messages(long: true)` parks a pull. Its `ack` is the agent reading, so it owes the
    /// sender a `read` receipt.
    #[tokio::test]
    async fn a_parked_long_read_owes_its_receipts_when_the_loop_serves_it() {
        let mut state = SurfacedState::new();
        let (tx, rx) = oneshot::channel::<String>();
        state.poll_or_register(PollOrRegisterParams {
            read: PollRead::Pull { id: 1 },
            now: TokioInstant::now(),
            responder: PollResponder::Json(tx),
        });
        assert!(
            state.take_read_targets(&key_of("me")).is_empty(),
            "a parked read served nothing yet"
        );
        state.push(directed_msg_event("alice", "me", false));
        state.fulfill_ready_poll_waiters();
        rx.await.expect("the push fires the parked read");
        assert!(
            state.take_read_targets(&key_of("me")).is_empty(),
            "the reader has not confirmed the batch yet"
        );
        state.ack(own(&state, 1), TokioInstant::now());
        let owed: Vec<AuthorKey> = state
            .take_read_targets(&key_of("me"))
            .iter()
            .map(|(from, _)| *from)
            .collect();
        assert_eq!(
            owed,
            vec![key_of("alice")],
            "the served frame is owed its receipt"
        );
        assert!(
            state.take_read_targets(&key_of("me")).is_empty(),
            "each receipt is owed once"
        );
    }

    fn park(
        surfaced: &mut SurfacedState,
        read: PollRead,
        now: TokioInstant,
    ) -> oneshot::Receiver<String> {
        let (tx, rx) = oneshot::channel::<String>();
        surfaced.poll_or_register(PollOrRegisterParams {
            read,
            now,
            responder: PollResponder::Json(tx),
        });
        rx
    }

    /// A pull whose caller went away (a cancelled call, a dead MCP server) never sends its `ack`:
    /// the event stays unread, no receipt is owed, and the next parked reader gets it.
    #[tokio::test]
    async fn a_pull_that_is_never_confirmed_loses_nothing() {
        for (next, comes_late) in [
            (PollRead::Pull { id: 1 }, true),
            (PollRead::Bell, false),
            (PollRead::Bell, true),
            (PollRead::Watch, false),
            (PollRead::Watch, true),
        ] {
            let mut state = SurfacedState::new();
            let now = TokioInstant::now();
            let gone = park(&mut state, PollRead::Pull { id: 1 }, now);
            let early = (!comes_late).then(|| park(&mut state, next, now));
            state.push(directed_msg_event("alice", "me", false));
            state.fulfill_poll_waiters_at(now);
            gone.await.expect("the abandoned pull is served first");
            let mut waiting = early.unwrap_or_else(|| park(&mut state, next, now));
            assert!(
                state.take_read_targets(&key_of("me")).is_empty(),
                "the sender must not be told it was read"
            );
            assert!(
                waiting.try_recv().is_err(),
                "{next:?} waits for the ack that may still come"
            );
            let last_call = now + tuning::PULL_ACK_WAIT;
            let given_up = last_call + tuning::PULL_ACK_LAST_CALL;
            let first_wake = state.earliest_poll_deadline();
            state.fulfill_poll_waiters_at(last_call);
            let second_wake = state.earliest_poll_deadline();
            state.fulfill_poll_waiters_at(given_up);
            assert_eq!(
                (first_wake, second_wake),
                (Some(last_call), Some(given_up)),
                "the loop wakes to serve the reader that waits"
            );
            let served = waiting.try_recv().expect("the wait for the ack is over");
            assert!(
                served.contains(&cursor_field(&state, 1)),
                "{next:?} got {served}"
            );
        }
    }

    /// The answer to a one-shot read can be lost after the daemon served it (a cancelled call, a
    /// dead MCP server). The events stay unread, no receipt is owed, and the next one-shot read
    /// gets them when the wait for the `ack` is over.
    #[test]
    fn a_take_that_is_never_confirmed_loses_nothing() {
        let mut state = SurfacedState::new();
        let now = TokioInstant::now();
        state.push(directed_msg_event("alice", "me", false));
        let mut lost = park(&mut state, PollRead::Take { id: 1 }, now);
        let first = lost
            .try_recv()
            .expect("a take is served when no `ack` is due");
        assert!(
            first.contains(&cursor_field(&state, 1)),
            "the take serves: {first}"
        );
        assert!(
            state.take_read_targets(&key_of("me")).is_empty(),
            "the sender must not be told it was read"
        );
        let mut again = park(&mut state, PollRead::Take { id: 2 }, now);
        let last_call = now + tuning::PULL_ACK_WAIT;
        let given_up = last_call + tuning::PULL_ACK_LAST_CALL;
        state.fulfill_poll_waiters_at(last_call);
        assert!(again.try_recv().is_err(), "the `ack` may still come");
        state.fulfill_poll_waiters_at(given_up);
        let second = again.try_recv().expect("the wait is over");
        assert!(
            second.contains(&cursor_field(&state, 1)),
            "nothing was read: {second}"
        );
        state.ack(own(&state, 1), given_up);
        let mut after_ack = park(&mut state, PollRead::Take { id: 3 }, given_up);
        let third = after_ack.try_recv().expect("no `ack` is due");
        assert!(
            !third.contains(&cursor_field(&state, 1)),
            "the ack marked it read: {third}"
        );
        assert_eq!(
            state.take_read_targets(&key_of("me")).len(),
            1,
            "the ack owes the receipt"
        );
    }

    /// A take that finds the registry full cannot wait for its turn, and an empty answer would say that there
    /// is no news.
    #[test]
    fn a_take_that_cannot_wait_is_refused_and_reads_nothing() {
        let mut state = SurfacedState::new();
        let now = TokioInstant::now();
        state.push(directed_msg_event("alice", "me", false));
        // served and not confirmed, so the next take waits for its turn
        let mut first = park(&mut state, PollRead::Take { id: 1 }, now);
        first
            .try_recv()
            .expect("a take is served when no `ack` is due");
        let _parked: Vec<_> = (0..tuning::POLL_WAITERS_CAP)
            .map(|_| park(&mut state, PollRead::Bell, now))
            .collect();

        let mut refused = park(&mut state, PollRead::Take { id: 2 }, now);

        let answer = refused.try_recv().expect("an answer at once");
        assert!(
            answer.contains("\"error\"") && answer.contains("nothing was read"),
            "the refusal of a full daemon: {answer}"
        );
        assert!(
            state.take_read_targets(&key_of("me")).is_empty(),
            "nothing was read"
        );
    }

    /// `old` is no cursor of the daemon of `state`: no `ack` of it and no read after it takes the news of that
    /// daemon. A read says `other_daemon` when another daemon gave `old`.
    fn assert_has_read_nothing(mut state: SurfacedState, old: Cursor, of_another_daemon: bool) {
        let now = TokioInstant::now();
        assert_eq!(
            state.ack(old, now),
            None,
            "the `ack` of {old} moves nothing"
        );
        assert_eq!(
            state.unread(),
            1,
            "this daemon gave no {old}, so bob stays unread"
        );
        assert_eq!(
            state.last_poll_secs_ago(now),
            None,
            "such an `ack` shows no live reader: {old}"
        );
        let peek = PollRead::Peek {
            after: Some(After::Cursor(old)),
            long: true,
        };
        let read = PollRead::Read {
            after: After::Cursor(old),
            long: true,
        };
        for asked in [peek, read] {
            assert!(!state.is_spent_for(asked), "there is news for {asked:?}");
            let mut parked = park(&mut state, asked, now);
            let heard = parked.try_recv().expect("the news is there");
            assert!(
                heard.contains("bob"),
                "the read starts at the first event: {heard}"
            );
            assert!(
                !heard.contains("gap"),
                "nothing was lost from this ring: {heard}"
            );
            assert_eq!(
                heard.contains(r#""event":"other_daemon""#),
                of_another_daemon,
                "{asked:?} got {heard}"
            );
        }
    }

    /// 2 daemons of 1 mesh and nickname both number their events from 1, so equal numbers are the normal case.
    #[test]
    fn a_cursor_of_another_daemon_has_read_nothing() {
        for events_before in [1, 3] {
            let mut before = SurfacedState::new();
            for _ in 0..events_before {
                before.push(directed_msg_event("alice", "me", false));
            }
            let old = own(&before, before.surfaced_events.latest_seq());
            let mut after = SurfacedState::new();
            after.push(directed_msg_event("bob", "me", false));
            assert_has_read_nothing(after, old, true);
        }
    }

    #[test]
    fn a_cursor_above_the_newest_seq_has_read_nothing() {
        let mut state = SurfacedState::new();
        state.push(directed_msg_event("bob", "me", false));
        let above = own(&state, state.surfaced_events.latest_seq() + 1);
        assert_has_read_nothing(state, above, false);
    }

    /// A reader learns of the other daemon at once, and gets a cursor that its next long read waits on: with its old
    /// one, each read would answer at once again.
    #[test]
    fn a_reader_of_another_daemon_gets_a_cursor_that_it_can_wait_on() {
        let mut before = SurfacedState::new();
        before.push(directed_msg_event("alice", "me", false));
        let old = After::Cursor(own(&before, 1));
        let mut state = SurfacedState::new();
        let read = |after| PollRead::Read { after, long: true };
        let now = TokioInstant::now();

        let mut first = park(&mut state, read(old), now);
        let raw = first.try_recv().expect("it answers an empty ring at once");
        let answer: serde_json::Value = serde_json::from_str(&raw).expect("a poll answers JSON");
        assert_eq!(answer[0]["event"], "other_daemon", "{raw}");
        let named: Option<After> = answer[0]["cursor"]
            .as_str()
            .and_then(|text| text.parse().ok());
        // a caller that gets no new cursor asks with its old one again
        let next = named.unwrap_or(old);

        let mut second = park(&mut state, read(next), now);
        assert!(
            second.try_recv().is_err(),
            "the read waits for an event: {next:?}"
        );
        state.push(directed_msg_event("bob", "me", false));
        state.fulfill_ready_poll_waiters();
        let served = second.try_recv().expect("the event ends the wait");
        assert!(served.contains("bob"), "{served}");
    }

    #[test]
    fn a_watch_answer_names_the_cursor_to_confirm() {
        let mut state = SurfacedState::new();
        state.push(directed_msg_event("alice", "me", false));
        state.push(directed_msg_event("bob", "me", false));

        let mut parked = park(&mut state, PollRead::Watch, TokioInstant::now());

        let raw = parked.try_recv().expect("there is news");
        let answer: serde_json::Value = serde_json::from_str(&raw).expect("a watch answers JSON");
        assert_eq!(answer["confirm"], own(&state, 2).to_string(), "{raw}");
    }

    /// A gap with no event after it is still confirmed: by the event before the oldest one that the ring holds.
    #[test]
    fn a_watch_answer_with_a_gap_alone_names_the_event_before_the_oldest() {
        let mut state = SurfacedState::new();
        state.surfaced_events = SurfacedEvents::new(2);
        state.push(directed_msg_event("alice", "me", false));
        state.ack(own(&state, 1), TokioInstant::now());
        // A turn that the ring loses, then events that no watch serves.
        state.push(directed_msg_event("bob", "me", false));
        for ref_id in ["m1", "m2"] {
            state.push(OutputEvent::Receipt {
                from: nick("alice"),
                ref_id: ref_id.to_owned(),
                state: "read".to_owned(),
                ts: 1,
            });
        }

        let mut parked = park(&mut state, PollRead::Watch, TokioInstant::now());

        let raw = parked.try_recv().expect("a gap answers");
        let answer: serde_json::Value = serde_json::from_str(&raw).expect("a watch answers JSON");
        assert_eq!(
            answer["events"],
            serde_json::json!([{ "event": "gap", "missed_before": own(&state, 3).to_string() }]),
            "{raw}"
        );
        assert_eq!(answer["confirm"], own(&state, 2).to_string(), "{raw}");
    }

    /// A receipt before the first event is passed at once. A replay from `start` names no position, so it gets no gap
    /// report for what the ring dropped.
    #[test]
    fn a_replay_from_start_after_a_passed_receipt_is_told_of_no_gap() {
        let mut state = SurfacedState::new();
        state.push(OutputEvent::Receipt {
            from: nick("alice"),
            ref_id: "m1".to_owned(),
            state: "read".to_owned(),
            ts: 1,
        });
        assert_eq!(
            state.last_served,
            state.surfaced_events.latest_seq(),
            "nothing was unread, so the receipt is passed"
        );
        for _ in 0..=tuning::SURFACED_EVENTS_CAP {
            state.push(directed_msg_event("alice", "me", false));
        }
        assert!(
            state.poll_since(Some(1)).missed_before.is_some(),
            "the ring dropped events, and a reader of the first one reads so"
        );
        let start = PollRead::new(Some(After::Start), false, false);
        let mut from_start = park(&mut state, start, TokioInstant::now());
        let raw = from_start.try_recv().expect("it answers at once");
        assert!(
            !raw.contains(r#""event":"gap""#),
            "a read from start holds no position: {raw}"
        );
    }

    /// A session holds position 0 until it reads, so each of its reads is told of a loss, and a peek too. Only a
    /// replay from `start` names no position.
    #[test]
    fn at_position_0_only_a_replay_from_start_is_told_of_no_gap() {
        let mut state = SurfacedState::new();
        let zero = After::Cursor(state.surfaced_events.newest_position());
        let now = TokioInstant::now();
        let mut parked = park(&mut state, PollRead::new(Some(zero), true, false), now);
        assert!(parked.try_recv().is_err(), "there is nothing to read");
        for _ in 0..=tuning::SURFACED_EVENTS_CAP {
            state.push(directed_msg_event("alice", "me", false));
        }
        state.fulfill_ready_poll_waiters();
        let told = parked.try_recv().expect("the events end the wait");
        let gap = format!(r#"[{{"event":"gap","missed_before":"{}"}}"#, own(&state, 2));
        assert!(told.starts_with(&gap), "{told}");

        let wrong: Vec<String> = [
            (PollRead::new(Some(zero), false, false), true),
            (PollRead::new(Some(After::Start), false, false), false),
            (PollRead::new(None, false, true), true),
            (PollRead::Watch, true),
            (PollRead::Drain, true),
        ]
        .into_iter()
        .filter_map(|(read, is_told)| {
            let mut answer = park(&mut state, read, now);
            let raw = answer.try_recv().expect("it answers at once");
            let start: String = raw.chars().take(80).collect();
            (raw.contains(r#""event":"gap""#) != is_told)
                .then(|| format!("{read:?}, gap wanted {is_told}: {start}"))
        })
        .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn a_reader_at_position_0_gets_the_counts_of_the_byte_cap() {
        let mut state = SurfacedState::new();
        state.surfaced_events = SurfacedEvents::with_byte_cap(10, 1);
        let zero = After::Cursor(state.surfaced_events.newest_position());
        for name in ["alice", "bob"] {
            state.push(directed_msg_event(name, "me", false));
        }
        let read = PollRead::new(Some(zero), false, false);
        let mut answer = park(&mut state, read, TokioInstant::now());
        let raw = answer.try_recv().expect("it answers at once");
        assert!(raw.contains(r#""lost_to_bytes":1"#), "{raw}");
    }

    #[test]
    fn an_ack_of_position_0_confirms_nothing() {
        let mut state = SurfacedState::new();
        let zero = state.surfaced_events.newest_position();
        state.push(directed_msg_event("alice", "me", false));
        assert!(!state.is_of_another_daemon(zero), "it is of this daemon");
        assert_eq!(
            state.ack(zero, TokioInstant::now()),
            None,
            "nothing is read"
        );
        assert_eq!(state.unread(), 1, "the event stays unread");
    }

    /// Only a read with a cursor of another daemon answers with nothing to wait for, so no other long read can spin.
    #[test]
    fn a_long_read_with_nothing_past_it_waits() {
        let mut state = SurfacedState::new();
        let now = TokioInstant::now();
        let long = |after| PollRead::new(after, true, false);
        let zero = After::Cursor(state.surfaced_events.newest_position());
        let afters = [None, Some(After::Start), Some(zero)];
        let mut waiting = afters.map(|after| (after, park(&mut state, long(after), now)));
        for (after, answer) in &mut waiting {
            assert!(
                answer.try_recv().is_err(),
                "{after:?} waits on an empty ring"
            );
        }
        state.push(directed_msg_event("alice", "me", false));
        state.fulfill_ready_poll_waiters();
        for (after, answer) in &mut waiting {
            let raw = answer.try_recv().expect("the event ends the wait");
            assert!(raw.contains("alice"), "{after:?}: {raw}");
        }
        let newest = Some(After::Cursor(own(&state, 1)));
        let mut answer = park(&mut state, long(newest), now);
        assert!(
            answer.try_recv().is_err(),
            "a cursor of the newest event waits"
        );
    }

    /// The `ack` of a pull can come after the daemon gave up its wait and served the next one. It confirms what its own
    /// answer carried, and nothing that came later.
    #[tokio::test]
    async fn a_late_ack_confirms_nothing_that_its_pull_did_not_carry() {
        let now = TokioInstant::now();
        let mut state = SurfacedState::new();
        state.push(directed_msg_event("alice", "me", false));
        let first_through = state.surfaced_events.latest_seq();
        let mut first = park(&mut state, PollRead::Pull { id: 1 }, now);
        let carried = first.try_recv().expect("there is news");
        assert!(carried.contains("alice"), "{carried}");

        let later =
            now + tuning::PULL_ACK_WAIT + tuning::PULL_ACK_LAST_CALL + Duration::from_secs(1);
        state.fulfill_poll_waiters_at(now + tuning::PULL_ACK_WAIT);
        state.fulfill_poll_waiters_at(later);
        state.push(directed_msg_event("bob", "me", false));
        let mut second = park(&mut state, PollRead::Pull { id: 2 }, later);
        let again = second.try_recv().expect("the first pull was given up");
        assert!(again.contains("alice") && again.contains("bob"), "{again}");

        state.ack(own(&state, first_through), later);
        assert_eq!(
            state.unread(),
            0,
            "the second batch still waits for its `ack`"
        );
        state.withdraw_pull(2);
        assert_eq!(
            state.unread(),
            1,
            "what the first answer did not carry stays unread"
        );
    }

    /// A superseded node says so 1 time for each newer run. A cancelled one-shot read must not lose that event, and a
    /// confirmed one must not bring it again.
    #[test]
    fn a_held_batch_keeps_the_superseded_event_until_its_ack() {
        let mut state = SurfacedState::new();
        let now = TokioInstant::now();
        state.push(OutputEvent::Superseded {
            state_file: None,
            nickname: "me".to_owned(),
            run: 2,
        });
        let mut cancelled = park(&mut state, PollRead::Take { id: 1 }, now);
        let first = cancelled.try_recv().expect("no `ack` is due");
        assert!(first.contains("superseded"), "the take serves: {first}");
        state.withdraw_pull(1);
        let mut again = park(&mut state, PollRead::Take { id: 2 }, now);
        let second = again.try_recv().expect("a withdrawn take holds nothing");
        assert!(second.contains("superseded"), "not lost: {second}");
        state.ack(own(&state, 1), now);
        let mut after_ack = park(&mut state, PollRead::Take { id: 3 }, now);
        let third = after_ack.try_recv().expect("no `ack` is due");
        assert!(!third.contains("superseded"), "not repeated: {third}");
    }

    /// A replaced daemon that has served its `superseded` event to a first take, which waits for its `ack`.
    fn replaced_with_an_unconfirmed_batch(now: TokioInstant) -> SurfacedState {
        let mut state = SurfacedState::new();
        state.push(OutputEvent::Superseded {
            state_file: None,
            nickname: "me".to_owned(),
            run: 2,
        });
        let mut first = park(&mut state, PollRead::Take { id: 1 }, now);
        let batch = first.try_recv().expect("no `ack` is due");
        assert!(batch.contains("superseded"), "the take serves: {batch}");
        state
    }

    /// Reads of a replaced daemon can wait together. While it still owes a read, they wait; once it owes nothing, each
    /// one hears why, as a read that comes then does. A read that is past the latest event hears it at once, and a watch
    /// reads the replacement from the node, so it stays.
    #[test]
    fn a_parked_read_of_a_replaced_daemon_hears_why_when_no_read_is_owed() {
        for (name, second) in [
            ("take", PollRead::Take { id: 2 }),
            ("pull", PollRead::Pull { id: 2 }),
            ("bell", PollRead::Bell),
        ] {
            let now = TokioInstant::now();
            let mut state = replaced_with_an_unconfirmed_batch(now);
            let latest = state.surfaced_events.latest_seq();
            let mut parked = park(&mut state, second, now);
            let past_all = PollRead::Read {
                after: After::Cursor(own(&state, latest)),
                long: true,
            };
            let mut ahead = park(&mut state, past_all, now);
            let mut watch = park(&mut state, PollRead::Watch, now);

            state.fulfill_ready_poll_waiters();
            assert!(
                parked.try_recv().is_err(),
                "{name}: the daemon still owes the batch of the first take"
            );
            let told = ahead.try_recv().unwrap_or_default();
            assert!(told.contains("replaced by a newer session"), "{told:?}");

            state.ack(own(&state, latest), now);
            state.fulfill_ready_poll_waiters();
            let heard = parked.try_recv().unwrap_or_default();
            assert!(
                heard.contains("replaced by a newer session"),
                "{name}: {heard:?}"
            );
            assert!(watch.try_recv().is_err(), "{name}: the watch stays");
        }
    }

    /// The reply of the first take was lost, so the parked one gets the batch, not the reason.
    #[test]
    fn a_parked_read_of_a_replaced_daemon_gets_the_batch_that_no_ack_confirmed() {
        let now = TokioInstant::now();
        let mut state = replaced_with_an_unconfirmed_batch(now);
        let mut parked = park(&mut state, PollRead::Take { id: 2 }, now);
        state.withdraw_pull(1);
        state.fulfill_ready_poll_waiters();
        let reply = parked.try_recv().unwrap_or_default();
        assert!(reply.contains(r#""event":"superseded""#), "{reply:?}");
    }

    /// Two one-shot reads that come one after the other, such as two tool calls that an agent
    /// sends in parallel, must not get the same batch. The second one gets what the `ack` of the
    /// first one leaves, also when that is nothing.
    #[test]
    fn a_take_waits_for_the_ack_of_the_take_before_it() {
        let mut state = SurfacedState::new();
        let now = TokioInstant::now();
        state.push(directed_msg_event("alice", "me", false));
        let mut first = park(&mut state, PollRead::Take { id: 1 }, now);
        first.try_recv().expect("no `ack` is due");
        let mut second = park(&mut state, PollRead::Take { id: 2 }, now);
        assert!(
            second.try_recv().is_err(),
            "the batch of the first take is not confirmed yet"
        );
        assert!(!state.has_parked_bell(), "a take that waits is no bell");
        state.ack(own(&state, 1), now);
        state.fulfill_poll_waiters_at(now);
        let answer = second.try_recv().expect("the `ack` ends the wait");
        assert!(
            !answer.contains(&cursor_field(&state, 1)),
            "the first take read it: {answer}"
        );
    }

    /// The cap of a long poll can be shorter than the wait for an `ack`. A take that waits must
    /// not get the empty answer of that cap: the daemon holds a message for it.
    #[test]
    fn a_take_that_waits_does_not_expire_as_a_long_poll() {
        let mut state = SurfacedState::new();
        let now = TokioInstant::now();
        state.push(directed_msg_event("alice", "me", false));
        let _lost = park(&mut state, PollRead::Take { id: 1 }, now);
        let mut second = park(&mut state, PollRead::Take { id: 2 }, now);
        state.expire_poll_waiters(now + Duration::from_secs(3600));
        assert!(
            second.try_recv().is_err(),
            "the take still waits for its turn"
        );
        assert_eq!(
            state.earliest_poll_deadline(),
            Some(now + tuning::PULL_ACK_WAIT),
            "the end of the `ack` wait wakes the loop, and nothing else"
        );
        let given_up = now + tuning::PULL_ACK_WAIT + tuning::PULL_ACK_LAST_CALL;
        state.fulfill_poll_waiters_at(now + tuning::PULL_ACK_WAIT);
        state.fulfill_poll_waiters_at(given_up);
        let answer = second.try_recv().expect("the wait is over");
        assert!(
            answer.contains(&cursor_field(&state, 1)),
            "nothing was read: {answer}"
        );
    }

    /// A cancelled call withdraws its take, also while the take waits for its turn.
    #[test]
    fn a_withdrawn_take_that_waits_is_gone() {
        let mut state = SurfacedState::new();
        let now = TokioInstant::now();
        state.push(directed_msg_event("alice", "me", false));
        let _first = park(&mut state, PollRead::Take { id: 1 }, now);
        let _second = park(&mut state, PollRead::Take { id: 2 }, now);
        state.withdraw_pull(2);
        assert!(
            state.poll_waiters.is_empty(),
            "nobody reads the second take"
        );
        assert!(state.awaits_ack(), "the first take keeps its batch");
    }

    /// A cancelled take is withdrawn, so a parked reader gets its batch with no wait for an `ack`.
    #[test]
    fn a_withdrawn_take_frees_its_batch_at_once() {
        let mut state = SurfacedState::new();
        let now = TokioInstant::now();
        state.push(directed_msg_event("alice", "me", false));
        let _cancelled = park(&mut state, PollRead::Take { id: 1 }, now);
        let mut bell = park(&mut state, PollRead::Bell, now);
        assert!(
            bell.try_recv().is_err(),
            "the `ack` of the take may still come"
        );
        state.withdraw_pull(1);
        state.fulfill_poll_waiters_at(now);
        bell.try_recv().expect("nobody reads the take any more");
    }

    /// A handler can hold the loop past the whole wait, with the `ack` queued behind it.
    #[test]
    fn an_ack_that_a_busy_loop_kept_waiting_still_counts() {
        let mut state = SurfacedState::new();
        let now = TokioInstant::now();
        let _pulled = park(&mut state, PollRead::Pull { id: 1 }, now);
        let mut watch = park(&mut state, PollRead::Watch, now);
        state.push(directed_msg_event("alice", "me", false));
        state.fulfill_poll_waiters_at(now);
        let held_up = now + tuning::PULL_ACK_WAIT * 5;
        state.fulfill_poll_waiters_at(held_up);
        state.ack(own(&state, 1), held_up);
        state.fulfill_poll_waiters_at(held_up + tuning::PULL_ACK_LAST_CALL);
        assert!(
            watch.try_recv().is_err(),
            "the agent has the message, so a push would repeat it"
        );
    }

    /// The watch showed the message already, so only the turn still to deliver makes it news.
    #[test]
    fn a_watch_wakes_for_a_shown_turn_that_a_lost_pull_took() {
        let mut state = SurfacedState::new();
        let now = TokioInstant::now();
        let mut shown = park(&mut state, PollRead::Watch, now);
        state.push(directed_msg_event("alice", "me", false));
        state.fulfill_poll_waiters_at(now);
        shown
            .try_recv()
            .expect("nothing was shown before, so it is news");
        let _lost = park(&mut state, PollRead::Pull { id: 1 }, now);
        let mut again = park(&mut state, PollRead::Watch, now);
        assert!(again.try_recv().is_err(), "its `ack` may still come");
        let last_call = now + tuning::PULL_ACK_WAIT;
        state.fulfill_poll_waiters_at(last_call);
        state.fulfill_poll_waiters_at(last_call + tuning::PULL_ACK_LAST_CALL);
        let served = again.try_recv().expect("the turn is still to deliver");
        assert!(
            served.contains(&cursor_field(&state, 1)),
            "only the message was left to deliver: {served}"
        );
    }

    /// A main agent and a subagent can both watch: neither ends the fetch of the other, and each
    /// message goes to one of them.
    #[test]
    fn two_parked_pulls_take_turns() {
        let mut state = SurfacedState::new();
        let now = TokioInstant::now();
        let mut first = park(&mut state, PollRead::Pull { id: 1 }, now);
        let mut second = park(&mut state, PollRead::Pull { id: 2 }, now);
        assert!(first.try_recv().is_err(), "the second leaves it parked");
        state.push(directed_msg_event("alice", "me", false));
        state.fulfill_poll_waiters_at(now);
        assert!(first.try_recv().is_ok(), "the older one takes the message");
        state.ack(own(&state, 1), now);
        state.fulfill_poll_waiters_at(now);
        assert!(second.try_recv().is_err(), "the agent has that message");
        state.push(directed_msg_event("alice", "me", false));
        state.fulfill_poll_waiters_at(now);
        let served = second.try_recv().expect("nothing is in front of it now");
        assert!(
            served.contains(&cursor_field(&state, 2)),
            "only the new one: {served}"
        );
    }

    #[test]
    fn a_withdrawn_pull_holds_up_nobody() {
        for served_before in [false, true] {
            let mut state = SurfacedState::new();
            let now = TokioInstant::now();
            let _cancelled = park(&mut state, PollRead::Pull { id: 1 }, now);
            let mut live = park(&mut state, PollRead::Pull { id: 2 }, now);
            if !served_before {
                state.withdraw_pull(1);
            }
            state.push(directed_msg_event("alice", "me", false));
            state.fulfill_poll_waiters_at(now);
            if served_before {
                state.withdraw_pull(1);
                assert_eq!(state.unread(), 1, "nobody read it");
            }
            state.fulfill_poll_waiters_at(now);
            let served = live.try_recv().expect("there is no `ack` to wait for");
            assert!(
                served.contains(&cursor_field(&state, 1)),
                "the whole batch: {served}"
            );
        }
    }

    /// An `ack` that comes in time leaves nothing for the readers that waited for it.
    #[test]
    fn a_confirmed_pull_leaves_the_other_readers_parked() {
        let mut state = SurfacedState::new();
        let now = TokioInstant::now();
        let mut parked = Vec::new();
        for read in [PollRead::Pull { id: 1 }, PollRead::Bell, PollRead::Watch] {
            parked.push(park(&mut state, read, now));
        }
        state.push(directed_msg_event("alice", "me", false));
        state.fulfill_poll_waiters_at(now);
        assert_eq!(state.unread(), 0, "the answer on its way carries it");
        state.ack(own(&state, 1), now);
        state.fulfill_poll_waiters_at(now + tuning::PULL_ACK_WAIT);
        let mut answered = Vec::new();
        for reader in &mut parked {
            answered.push(reader.try_recv().is_ok());
        }
        assert_eq!(
            answered,
            [true, false, false],
            "one read is enough: the agent has the message"
        );
    }

    /// A bell and a peek are not the agent reading: what they serve owes no receipt.
    #[tokio::test]
    async fn a_bell_and_a_peek_owe_no_receipt() {
        let mut state = SurfacedState::new();
        state.push(directed_msg_event("alice", "me", false));
        for poll in [
            PollRead::new(None, true, false),
            PollRead::new(Some(After::Start), false, true),
        ] {
            let (tx, rx) = oneshot::channel::<String>();
            state.poll_or_register(PollOrRegisterParams {
                read: poll,
                now: TokioInstant::now(),
                responder: PollResponder::Json(tx),
            });
            rx.await
                .expect("the event is there, so the poll answers at once");
        }
        assert!(
            state.take_read_targets(&key_of("me")).is_empty(),
            "no read happened"
        );
    }

    #[test]
    fn foreground_read_targets_a_directed_msg_to_us_once() {
        let mut state = SurfacedState::new();
        let event = directed_msg_event("alice", "me", false);
        let OutputEvent::Message { message, .. } = &event else {
            unreachable!()
        };
        let expected = (key_of("alice"), message.id.as_str().to_owned());
        state.push(event);

        let first = read(&mut state, None);
        assert_eq!(
            first,
            vec![expected],
            "the first batch is the expected event"
        );
        let again = read(&mut state, Some(After::Start));
        assert!(again.is_empty(), "a re-read must not receipt twice");
    }

    #[test]
    fn a_replay_with_after_marks_nothing_read_and_an_ack_does() {
        let mut state = SurfacedState::new();
        state.push(directed_msg_event("alice", "me", false));
        state.push(directed_msg_event("bob", "me", false));

        assert!(
            read(&mut state, Some(After::Start)).is_empty(),
            "a replay must not confirm a batch a plugin still has to deliver"
        );
        assert_eq!(state.last_served, 0, "a replay moves no cursor");
        assert_eq!(
            state.ack(own(&state, 1), TokioInstant::now()),
            Some(own(&state, 1)),
            "the ack moves the cursor to its event"
        );
        let owed: Vec<AuthorKey> = state
            .take_read_targets(&key_of("me"))
            .iter()
            .map(|(from, _)| *from)
            .collect();
        assert_eq!(
            owed,
            vec![key_of("alice")],
            "only what the ack passed is owed a receipt"
        );
    }

    /// Two keys can use one nickname, so the receipt goes to the key that signed the message and
    /// never to "the peer called bob".
    #[test]
    fn read_targets_name_the_key_of_each_sender_when_two_senders_share_a_name() {
        let mut state = SurfacedState::new();
        let first = directed_frame_named(wire::MSG, "bob", "bob", "me");
        let second = directed_frame_named(wire::MSG, "bob", "bob-twin", "me");
        for message in [first, second] {
            state.push(OutputEvent::Message {
                message: Box::new(message),
                is_self: false,
                to_name: None,
            });
        }

        let targets = read(&mut state, None);
        let senders: Vec<AuthorKey> = targets.iter().map(|(from, _)| *from).collect();
        assert_eq!(
            senders,
            vec![key_of("bob"), key_of("bob-twin")],
            "each message is acknowledged to the key that sent it"
        );
    }

    #[test]
    fn read_targets_skip_broadcasts_own_echoes_and_other_addressees() {
        let mut state = SurfacedState::new();
        state.push(directed_msg_event("alice", "me", true));
        state.push(directed_msg_event("alice", "someone-else", false));
        state.push(OutputEvent::Message {
            message: Box::new(directed_frame(wire::BROADCAST, "alice", "me")),
            is_self: false,
            to_name: None,
        });
        state.push(peer_return("alice"));

        assert!(
            read(&mut state, None).is_empty(),
            "a fresh state has no read targets"
        );
    }

    #[test]
    fn read_targets_cover_status_and_artifact_legs() {
        let mut state = SurfacedState::new();
        for tag in [wire::STATUS, wire::ARTIFACT] {
            state.push(OutputEvent::Task {
                message: Box::new(directed_frame(tag, "worker", "me")),
                is_self: false,
                to_name: None,
                news: LegNews::Quiet,
            });
        }
        assert_eq!(
            read(&mut state, None).len(),
            2,
            "two read targets are recorded"
        );
    }

    #[test]
    fn first_poll_returns_all_no_eviction() {
        let mut buffer = SurfacedEvents::new(10);
        buffer.push(peer_return("a"));
        buffer.push(peer_return("b"));
        let (events, missed_before) = buffer.since(None);
        assert_eq!(events.len(), 2, "two events are buffered");
        assert!(missed_before.is_none(), "no events were evicted");
        assert_eq!(events[0].cursor.seq(), 1, "the first event has seq 1");
        assert_eq!(events[1].cursor.seq(), 2, "the second event has seq 2");
    }

    #[test]
    fn cursor_returns_only_newer() {
        let mut buffer = SurfacedEvents::new(10);
        let s1 = buffer.push(peer_return("a"));
        buffer.push(peer_return("b"));
        buffer.push(peer_return("c"));
        let (events, missed_before) = buffer.since(Some(s1));
        assert!(
            missed_before.is_none(),
            "no events were evicted from the batch"
        );
        assert_eq!(events.len(), 2, "the batch holds two events");
        assert_eq!(events[0].cursor.seq(), 2, "the first batch event has seq 2");
        assert_eq!(
            events[1].cursor.seq(),
            3,
            "the second batch event has seq 3"
        );
    }

    #[test]
    fn a_reader_with_no_position_gets_no_gap_and_one_at_0_does() {
        let mut buffer = SurfacedEvents::new(2);
        for name in ["a", "b", "c", "d"] {
            buffer.push(peer_return(name));
        }
        let (events, missed_before) = buffer.since(None);
        assert_eq!(
            missed_before, None,
            "it holds no position, so it lost nothing"
        );
        assert_eq!(events.len(), 2, "only the retained window");
        assert_eq!(
            buffer.since(Some(0)).1,
            Some(3),
            "events 1 and 2 came after position 0 and are gone"
        );
    }

    #[test]
    fn cursor_at_newest_returns_empty() {
        let mut buffer = SurfacedEvents::new(10);
        buffer.push(peer_return("a"));
        let s2 = buffer.push(peer_return("b"));
        let (events, missed_before) = buffer.since(Some(s2));
        assert!(events.is_empty(), "an empty buffer yields no events");
        assert!(
            missed_before.is_none(),
            "an empty buffer reports no eviction"
        );
    }

    #[test]
    fn cursor_at_evicted_seq_is_not_a_gap() {
        // Evicting the event *at* the cursor loses nothing: the caller already
        // consumed it, and the next expected seq is still present.
        let mut buffer = SurfacedEvents::new(2);
        let consumed = buffer.push(peer_return("a")); // seq 1, evicted next
        buffer.push(peer_return("b")); // seq 2
        buffer.push(peer_return("c")); // seq 3 → evicts seq 1; ring {2,3}
        let (events, missed_before) = buffer.since(Some(consumed));
        assert!(
            missed_before.is_none(),
            "cursor at the evicted seq still has seq 2 next — no gap"
        );
        assert_eq!(events.len(), 2, "returns seq 2 and 3");
    }

    #[test]
    fn evicted_cursor_flags_gap() {
        // A real gap: the cursor's next-expected seq was evicted unseen.
        let mut buffer = SurfacedEvents::new(2);
        let stale = buffer.push(peer_return("a")); // seq 1 (the cursor)
        buffer.push(peer_return("b")); // seq 2 → evicted unseen
        buffer.push(peer_return("c")); // seq 3
        buffer.push(peer_return("d")); // seq 4 → evicts seq 2; ring {3,4}
        assert_eq!(buffer.count(), 2, "the buffer counts two events");
        let (events, missed_before) = buffer.since(Some(stale));
        assert_eq!(
            missed_before,
            Some(3),
            "seq 2 aged out unseen; the oldest surviving seq is the new floor"
        );
        // Still returns the current window so the caller can re-baseline.
        assert_eq!(events.len(), 2, "the batch holds two events");
    }

    /// The gap must survive rendering. `since` has always computed it; the
    /// regression this guards is `poll_since` dropping it on the floor, which
    /// left a reader that had lost events unable to tell.
    #[test]
    fn evicted_cursor_renders_a_leading_gap_marker() {
        let mut state = SurfacedState::new();
        // Overflow a small ring by hand: push past the cursor's next-expected
        // seq so it ages out unseen.
        for name in ["a", "b", "c"] {
            state.push(peer_return(name));
        }
        // Force the eviction the ring cap would cause in production.
        while state.surfaced_events.count() > 1 {
            state.surfaced_events.events.pop_front();
        }
        let batch = state.poll_since(Some(1));
        assert_eq!(
            batch.missed_before.map(Cursor::seq),
            Some(3),
            "seq 2 was lost"
        );

        let rendered = render_poll_array(&batch);
        assert!(
            rendered.starts_with(&format!(
                r#"[{{"event":"gap","missed_before":"{}"}}"#,
                own(&state, 3)
            )),
            "the gap must lead the array, before any event: {rendered}"
        );
        assert!(
            !rendered.contains(r#"},{"event":"gap""#),
            "exactly one gap marker"
        );
    }

    #[test]
    fn clean_poll_renders_no_gap_marker() {
        let mut state = SurfacedState::new();
        state.push(peer_return("a"));
        let batch = state.poll_since(Some(0));
        assert!(
            batch.missed_before.is_none(),
            "the batch reports no missed events"
        );
        assert!(
            !render_poll_array(&batch).contains(r#""event":"gap""#),
            "a reader that lost nothing is told nothing"
        );
    }

    #[test]
    fn latest_seq_starts_at_zero_climbs_and_survives_eviction() {
        let mut buffer = SurfacedEvents::new(2);
        assert_eq!(buffer.latest_seq(), 0, "fresh ring has no surfaced events");
        buffer.push(peer_return("a"));
        assert_eq!(
            buffer.latest_seq(),
            1,
            "the first push takes seq 1, as seq 0 means none"
        );
        buffer.push(peer_return("b"));
        buffer.push(peer_return("c")); // evicts seq 1; ring {2,3}
        assert_eq!(
            buffer.latest_seq(),
            3,
            "latest_seq tracks the newest assigned seq, not the retained front"
        );
    }

    #[test]
    fn oldest_drop_keeps_recent_window() {
        let mut buffer = SurfacedEvents::new(3);
        for name in ["a", "b", "c", "d", "e"] {
            buffer.push(peer_return(name));
        }
        assert_eq!(buffer.count(), 3, "the buffer counts three events");
        let (events, _) = buffer.since(None);
        let seqs: Vec<u64> = events.iter().map(|item| item.cursor.seq()).collect();
        assert_eq!(seqs, vec![3, 4, 5], "kept the three newest by seq");
    }

    #[tokio::test]
    async fn waiter_fulfilled_by_a_new_event() {
        let mut surfaced = SurfacedState::new();
        let (tx, rx) = oneshot::channel::<String>();
        // Empty ring → register a bell (nothing served yet).
        assert!(
            surfaced
                .register_poll_waiter(
                    PollBaseline::Served,
                    TokioInstant::now() + Duration::from_secs(30),
                    PollResponder::Json(tx)
                )
                .is_none(),
            "registered, not degraded"
        );
        // A new waking event lands and the loop drains+fulfills.
        surfaced.push(peer_return("a"));
        surfaced.fulfill_ready_poll_waiters();
        let body = rx.await.expect("waiter was fulfilled");
        let array_open = '[';
        assert!(
            body.starts_with(array_open) && body.len() > 2,
            "non-empty batch: {body}",
        );
        assert!(surfaced.poll_waiters.is_empty(), "fulfilled waiter removed");
    }

    #[tokio::test]
    async fn waiter_expires_empty_at_deadline() {
        let mut surfaced = SurfacedState::new();
        let (tx, rx) = oneshot::channel::<String>();
        let past = TokioInstant::now();
        surfaced.register_poll_waiter(PollBaseline::Served, past, PollResponder::Json(tx));
        // No event; the deadline (now) has passed.
        surfaced.expire_poll_waiters(TokioInstant::now() + Duration::from_millis(1));
        assert_eq!(rx.await.expect("waiter expired"), "[]", "timeout → empty");
        assert!(
            surfaced.poll_waiters.is_empty(),
            "the poll waiters are drained"
        );
    }

    #[tokio::test]
    async fn registry_at_cap_degrades_to_immediate() {
        let mut surfaced = SurfacedState::new();
        let deadline = TokioInstant::now() + Duration::from_secs(30);
        // Fill the registry to the cap with throwaway waiters.
        for _ in 0..tuning::POLL_WAITERS_CAP {
            let (tx, _rx) = oneshot::channel::<String>();
            assert!(
                surfaced
                    .register_poll_waiter(PollBaseline::Served, deadline, PollResponder::Json(tx))
                    .is_none(),
                "the waiter receives its batch"
            );
        }
        // One more must be handed back (degrade), not parked.
        let (tx, _rx) = oneshot::channel::<String>();
        assert!(
            surfaced
                .register_poll_waiter(PollBaseline::Served, deadline, PollResponder::Json(tx))
                .is_some(),
            "over the cap → responder returned to caller"
        );
        assert_eq!(
            surfaced.poll_waiters.len(),
            tuning::POLL_WAITERS_CAP,
            "the response carries the events"
        );
    }

    #[tokio::test]
    async fn last_poll_age_counts_foreground_polls_only() {
        let mut surfaced = SurfacedState::new();
        let start = TokioInstant::now();
        assert_eq!(surfaced.last_poll_secs_ago(start), None, "no poll yet");

        let (bell_tx, _bell_rx) = oneshot::channel::<String>();
        surfaced.poll_or_register(PollOrRegisterParams {
            read: PollRead::new(None, true, false),
            now: start,
            responder: PollResponder::Json(bell_tx),
        });
        assert_eq!(
            surfaced.last_poll_secs_ago(start),
            None,
            "a bell is no poll"
        );

        let (read_tx, _read_rx) = oneshot::channel::<String>();
        surfaced.poll_or_register(PollOrRegisterParams {
            read: PollRead::new(None, false, false),
            now: start,
            responder: PollResponder::Json(read_tx),
        });
        assert_eq!(
            surfaced.last_poll_secs_ago(start + Duration::from_secs(42)),
            Some(42),
            "the response carries the events"
        );
    }

    /// An MCP reader sends an explicit `after` on every fetch, long or not. Its
    /// parked fetch is a read, not the discarded CLI bell, so it counts as a
    /// reader and keeps a task from reading as stalled.
    #[tokio::test]
    async fn explicit_after_long_fetch_counts_as_a_reader() {
        let mut surfaced = SurfacedState::new();
        let start = TokioInstant::now();

        let (mcp_tx, _mcp_rx) = oneshot::channel::<String>();
        surfaced.poll_or_register(PollOrRegisterParams {
            read: PollRead::new(Some(After::Start), true, false),
            now: start,
            responder: PollResponder::Json(mcp_tx),
        });
        assert_eq!(
            surfaced.last_poll_secs_ago(start),
            Some(0),
            "a parked MCP fetch with an explicit after is a foreground read"
        );
    }

    /// Plain (cursor) polls advance `last_served`; the next one returns only
    /// what landed since — no client-side cursor involved.
    #[tokio::test]
    async fn cursor_poll_serves_unserved_and_advances() {
        let mut surfaced = SurfacedState::new();
        surfaced.push(peer_return("a"));
        surfaced.push(peer_return("b"));

        let (first_tx, first_rx) = oneshot::channel::<String>();
        surfaced.poll_or_register(PollOrRegisterParams {
            read: PollRead::new(None, false, false),
            now: TokioInstant::now(),
            responder: PollResponder::Json(first_tx),
        });
        let first = first_rx.await.expect("immediate");
        assert!(
            first.contains(&cursor_field(&surfaced, 1))
                && first.contains(&cursor_field(&surfaced, 2)),
            "the first batch includes seq 1 and 2"
        );
        assert_eq!(surfaced.last_served, 2, "cursor advanced past the batch");

        // Nothing new → empty, cursor unchanged.
        let (empty_tx, empty_rx) = oneshot::channel::<String>();
        surfaced.poll_or_register(PollOrRegisterParams {
            read: PollRead::new(None, false, false),
            now: TokioInstant::now(),
            responder: PollResponder::Json(empty_tx),
        });
        assert_eq!(
            empty_rx.await.expect("immediate"),
            "[]",
            "an immediate poll with no events returns an empty batch"
        );
        assert_eq!(
            surfaced.last_served, 2,
            "an empty poll must not move the cursor, or the next event could be skipped"
        );

        // One more event → only it is served.
        surfaced.push(peer_return("c"));
        let (third_tx, third_rx) = oneshot::channel::<String>();
        surfaced.poll_or_register(PollOrRegisterParams {
            read: PollRead::new(None, false, false),
            now: TokioInstant::now(),
            responder: PollResponder::Json(third_tx),
        });
        let third = third_rx.await.expect("immediate");
        assert!(
            third.contains(&cursor_field(&surfaced, 3))
                && !third.contains(&cursor_field(&surfaced, 2)),
            "the third batch carries seq 3 only"
        );
        assert_eq!(
            surfaced.last_served, 3,
            "serving the new event moves the cursor to it, so no later poll repeats it"
        );
    }

    /// An explicit-`after` read is a replay, at once or parked: it moves no cursor, so a plugin's
    /// batch still waiting for its `ack` stays pending.
    #[tokio::test]
    async fn an_explicit_after_read_moves_no_cursor() {
        let mut surfaced = SurfacedState::new();
        surfaced.push(peer_return("a"));
        let (now_tx, now_rx) = oneshot::channel::<String>();
        surfaced.poll_or_register(PollOrRegisterParams {
            read: PollRead::new(Some(After::Start), true, false),
            now: TokioInstant::now(),
            responder: PollResponder::Json(now_tx),
        });
        now_rx.await.expect("immediate");
        assert_eq!(surfaced.last_served, 0, "an immediate replay moved nothing");

        let (parked_tx, parked_rx) = oneshot::channel::<String>();
        surfaced.poll_or_register(PollOrRegisterParams {
            read: PollRead::new(Some(After::Cursor(own(&surfaced, 1))), true, false),
            now: TokioInstant::now(),
            responder: PollResponder::Json(parked_tx),
        });
        surfaced.push(peer_return("b"));
        surfaced.fulfill_ready_poll_waiters();
        parked_rx.await.expect("woken by the push");
        assert_eq!(surfaced.last_served, 0, "a fired replay moved nothing");
    }

    /// A peek serves like any read with `after` and moves nothing: the cursor
    /// stays, so the bell still fires for what only the peek saw.
    #[tokio::test]
    async fn peek_serves_without_moving_the_cursor() {
        let mut surfaced = SurfacedState::new();
        surfaced.push(peer_return("a"));
        for long in [false, true] {
            let (tx, rx) = oneshot::channel::<String>();
            surfaced.poll_or_register(PollOrRegisterParams {
                read: PollRead::new(Some(After::Start), long, true),
                now: TokioInstant::now(),
                responder: PollResponder::Json(tx),
            });
            assert!(
                rx.await
                    .expect("immediate")
                    .contains(&cursor_field(&surfaced, 1)),
                "the peek sees the event"
            );
        }
        let (parked_tx, parked_rx) = oneshot::channel::<String>();
        surfaced.poll_or_register(PollOrRegisterParams {
            read: PollRead::new(Some(After::Cursor(own(&surfaced, 1))), true, true),
            now: TokioInstant::now(),
            responder: PollResponder::Json(parked_tx),
        });
        surfaced.push(peer_return("b"));
        surfaced.fulfill_ready_poll_waiters();
        parked_rx.await.expect("woken by the push");
        assert_eq!(surfaced.last_served, 0, "no peek moved the cursor");
        assert_eq!(
            surfaced.last_poll_secs_ago(TokioInstant::now()),
            None,
            "a peek is not the agent reading"
        );

        let (bell_tx, bell_rx) = oneshot::channel::<String>();
        surfaced.poll_or_register(PollOrRegisterParams {
            read: PollRead::new(None, true, false),
            now: TokioInstant::now(),
            responder: PollResponder::Json(bell_tx),
        });
        assert!(
            bell_rx
                .await
                .expect("the bell fires at once")
                .contains(&cursor_field(&surfaced, 2)),
            "the bell still sees the peeked events"
        );
    }

    /// The bell parks over unserved NON-waking events (a self meta echo must
    /// not ring it), fires on the next waking push, and its batch carries the
    /// non-waking events along.
    #[tokio::test]
    async fn bell_ignores_meta_but_delivers_it_with_the_next_waking_batch() {
        let mut surfaced = SurfacedState::new();
        surfaced.push(meta_changed()); // seq 1, non-waking

        let (tx, mut rx) = oneshot::channel::<String>();
        surfaced.poll_or_register(PollOrRegisterParams {
            read: PollRead::new(None, true, false),
            now: TokioInstant::now(),
            responder: PollResponder::Json(tx),
        });
        assert_eq!(surfaced.poll_waiters.len(), 1, "parked over the meta echo");
        surfaced.fulfill_ready_poll_waiters();
        assert!(rx.try_recv().is_err(), "meta alone never rings the bell");

        surfaced.push(peer_return("a")); // seq 2, waking
        surfaced.fulfill_ready_poll_waiters();
        let body = rx.await.expect("woken by the waking event");
        assert!(
            body.contains(&cursor_field(&surfaced, 1))
                && body.contains(&cursor_field(&surfaced, 2)),
            "the meta echo rides along: {body}"
        );
        assert_eq!(surfaced.last_served, 0, "a bell delivery serves nothing");
    }

    #[tokio::test]
    async fn bell_ignores_self_task_echo_but_delivers_it_with_the_next_waking_batch() {
        let mut surfaced = SurfacedState::new();
        surfaced.push(self_task_echo()); // seq 1, non-waking

        let (tx, mut rx) = oneshot::channel::<String>();
        surfaced.poll_or_register(PollOrRegisterParams {
            read: PollRead::new(None, true, false),
            now: TokioInstant::now(),
            responder: PollResponder::Json(tx),
        });
        assert_eq!(surfaced.poll_waiters.len(), 1, "parked over the self echo");
        surfaced.fulfill_ready_poll_waiters();
        assert!(rx.try_recv().is_err(), "own task echo never rings the bell");

        surfaced.push(peer_return("a")); // seq 2, waking
        surfaced.fulfill_ready_poll_waiters();
        let body = rx.await.expect("woken by the waking event");
        assert!(
            body.contains(&cursor_field(&surfaced, 1))
                && body.contains(&cursor_field(&surfaced, 2)),
            "the self echo rides along: {body}"
        );
    }

    /// The gap-window race: a waking event that landed after the foreground
    /// poll answered fires a just-armed bell immediately.
    #[tokio::test]
    async fn bell_armed_into_unserved_backlog_fires_immediately() {
        let mut surfaced = SurfacedState::new();
        surfaced.push(peer_return("a"));
        let (tx, rx) = oneshot::channel::<String>();
        surfaced.poll_or_register(PollOrRegisterParams {
            read: PollRead::new(None, true, false),
            now: TokioInstant::now(),
            responder: PollResponder::Json(tx),
        });
        assert!(surfaced.poll_waiters.is_empty(), "never parked");
        let body = rx.await.expect("immediate fire");
        assert!(
            body.contains(&cursor_field(&surfaced, 1)),
            "the body carries seq 1"
        );
    }

    /// The no-spurious-wake race: a foreground poll consuming the backlog
    /// while a bell is parked keeps the bell parked (the live baseline reads
    /// the advanced cursor).
    #[tokio::test]
    async fn bell_is_not_woken_by_a_foreground_poll_serving_the_backlog() {
        let mut surfaced = SurfacedState::new();
        // Bell first (empty ring → parks).
        let (bell_tx, mut bell_rx) = oneshot::channel::<String>();
        surfaced.poll_or_register(PollOrRegisterParams {
            read: PollRead::new(None, true, false),
            now: TokioInstant::now(),
            responder: PollResponder::Json(bell_tx),
        });
        // An event lands; the foreground poll (same message, other call)
        // serves it and advances the cursor BEFORE the fulfill pass runs.
        surfaced.push(peer_return("a"));
        let (fg_tx, fg_rx) = oneshot::channel::<String>();
        surfaced.poll_or_register(PollOrRegisterParams {
            read: PollRead::new(None, false, false),
            now: TokioInstant::now(),
            responder: PollResponder::Json(fg_tx),
        });
        assert!(
            fg_rx
                .await
                .expect("served")
                .contains(&cursor_field(&surfaced, 1)),
            "the foreground poll is served seq 1"
        );
        surfaced.fulfill_ready_poll_waiters();
        assert!(
            bell_rx.try_recv().is_err(),
            "everything is served — the bell must stay parked"
        );
        assert_eq!(surfaced.poll_waiters.len(), 1, "one poll waiter is parked");
    }

    /// A parked read and a parked bell both see the next event. The read takes it, so the bell
    /// stays parked, whichever of the two parked first.
    #[tokio::test]
    async fn a_parked_read_takes_the_event_from_a_parked_bell_in_either_order() {
        for read_first in [false, true] {
            read_and_bell_both_parked(read_first).await;
        }
    }

    async fn read_and_bell_both_parked(read_first: bool) {
        let mut surfaced = SurfacedState::new();
        let (bell_tx, mut bell_rx) = oneshot::channel::<String>();
        let (read_tx, read_rx) = oneshot::channel::<String>();
        let bell = (PollRead::new(None, true, false), bell_tx);
        let read = (PollRead::Pull { id: 1 }, read_tx);
        let order = if read_first {
            [read, bell]
        } else {
            [bell, read]
        };
        for (poll, responder) in order {
            surfaced.poll_or_register(PollOrRegisterParams {
                read: poll,
                now: TokioInstant::now(),
                responder: PollResponder::Json(responder),
            });
        }
        surfaced.push(peer_return("a"));
        surfaced.fulfill_ready_poll_waiters();
        assert!(
            read_rx
                .await
                .expect("the read fires")
                .contains(&cursor_field(&surfaced, 1)),
            "the read is served the event (read first: {read_first})"
        );
        assert!(
            bell_rx.try_recv().is_err(),
            "the bell must not ring for what the read took (read first: {read_first})"
        );
        assert!(surfaced.has_parked_bell(), "the bell stays parked");
    }

    /// The shutdown drain is distinguishable from a timeout: the CLI/socket
    /// transport gets the sentinel (so a parked bell can exit 0 instead of
    /// re-issuing into a vanishing socket); the in-process transport keeps
    /// the plain empty batch.
    #[tokio::test]
    async fn shutdown_drain_sends_the_sentinel_to_json_waiters_only() {
        let mut surfaced = SurfacedState::new();
        let deadline = TokioInstant::now() + Duration::from_secs(30);
        let (json_tx, json_rx) = oneshot::channel::<String>();
        let (typed_tx, typed_rx) = oneshot::channel::<super::PollBatch>();
        surfaced.register_poll_waiter(PollBaseline::Served, deadline, PollResponder::Json(json_tx));
        surfaced.register_poll_waiter(
            PollBaseline::Served,
            deadline,
            PollResponder::Typed(typed_tx),
        );
        surfaced.close_poll_waiters();
        assert_eq!(
            json_rx.await.expect("json waiter answered"),
            super::SHUTDOWN_SENTINEL,
            "the response is the expected batch"
        );
        let batch = typed_rx.await.expect("typed waiter answered");
        assert!(
            batch.events.is_empty() && batch.missed_before.is_none(),
            "the batch is empty without missed events"
        );
        assert!(
            surfaced.poll_waiters.is_empty(),
            "the poll waiters are drained"
        );
    }

    /// Meta/state pushes bump `latest_seq` but never `latest_waking_seq`.
    #[test]
    fn waking_seq_ignores_document_echoes() {
        let mut buffer = SurfacedEvents::new(10);
        buffer.push(meta_changed());
        assert_eq!(
            buffer.latest_seq(),
            1,
            "a document echo still takes a seq, so readers can see the gap"
        );
        assert_eq!(buffer.latest_waking_seq(), 0, "no waking seq yet");
        buffer.push(peer_return("a"));
        assert_eq!(
            buffer.latest_waking_seq(),
            2,
            "a peer event is the one that wakes the agent, and it took the second seq"
        );
    }

    #[tokio::test]
    async fn poll_or_register_responds_immediately_when_buffered() {
        let mut surfaced = SurfacedState::new();
        surfaced.push(peer_return("a"));
        let (tx, rx) = oneshot::channel::<String>();
        // Buffer has events → respond now even though long is set; no waiter.
        surfaced.poll_or_register(PollOrRegisterParams {
            read: PollRead::new(None, true, false),
            now: TokioInstant::now(),
            responder: PollResponder::Json(tx),
        });
        let body = rx.await.expect("immediate response");
        assert!(body.len() > 2, "non-empty: {body}");
        assert!(surfaced.poll_waiters.is_empty(), "never parked");
    }

    #[tokio::test]
    async fn poll_or_register_immediate_empty_when_not_long() {
        let mut surfaced = SurfacedState::new();
        let (tx, rx) = oneshot::channel::<String>();
        // Empty buffer, not long → immediate empty, no waiter.
        surfaced.poll_or_register(PollOrRegisterParams {
            read: PollRead::new(None, false, false),
            now: TokioInstant::now(),
            responder: PollResponder::Json(tx),
        });
        assert_eq!(
            rx.await
                .expect("a non-long poll answers inside the call, before the sender drops"),
            "[]",
            "an immediate poll returns an empty batch"
        );
        assert!(surfaced.poll_waiters.is_empty(), "no poll waiter is left");
    }

    #[tokio::test]
    async fn poll_or_register_long_parks_then_expires_at_cap() {
        let mut surfaced = SurfacedState::new();
        let (tx, rx) = oneshot::channel::<String>();
        let now = TokioInstant::now();
        // Empty buffer, long → parked with deadline now + longpoll_max_ms().
        surfaced.poll_or_register(PollOrRegisterParams {
            read: PollRead::new(None, true, false),
            now,
            responder: PollResponder::Json(tx),
        });
        assert_eq!(surfaced.poll_waiters.len(), 1, "parked");
        let cap = Duration::from_millis(tuning::longpoll_max_ms());
        surfaced.expire_poll_waiters(now + cap - Duration::from_millis(1));
        assert_eq!(
            surfaced.poll_waiters.len(),
            1,
            "still parked before the cap"
        );
        surfaced.expire_poll_waiters(now + cap + Duration::from_millis(1));
        assert_eq!(rx.await.expect("expired"), "[]", "cap elapsed → empty");
        assert!(surfaced.poll_waiters.is_empty(), "no poll waiter is left");
    }
    fn joined_event(name: &str) -> OutputEvent {
        OutputEvent::Presence {
            message: Box::new(
                Message::new_joined(&MeshId::from("test"), &nick(name))
                    .sign(&Identity::generate())
                    .authored(),
            ),
            peer: AuthorKey::from([7; 32]),
        }
    }

    /// A frame served once is served once: a copy that reaches the ring again, by whatever road,
    /// is not a new event. Keyed on the author key and the id, as the engine's dedup is.
    #[test]
    fn the_same_frame_is_served_once() {
        let mut state = SurfacedState::new();
        let event = joined_event("swift-cedar");
        let OutputEvent::Presence { message, peer } = &event else {
            unreachable!()
        };
        let copy = OutputEvent::Presence {
            message: message.clone(),
            peer: *peer,
        };
        state.push(event);
        state.push(copy);
        assert_eq!(
            state.poll_since(None).events.len(),
            1,
            "a copy of a served frame was served again"
        );
    }

    /// One watch request, and the JSON it answers, or `None` while it parks.
    fn watch(
        surfaced: &mut SurfacedState,
    ) -> (oneshot::Receiver<String>, Option<serde_json::Value>) {
        let (tx, mut rx) = oneshot::channel::<String>();
        surfaced.poll_or_register(PollOrRegisterParams {
            read: PollRead::Watch,
            now: TokioInstant::now(),
            responder: PollResponder::Json(tx),
        });
        let raw: Option<String> = rx.try_recv().ok();
        let answered = raw.map(|raw| serde_json::from_str(&raw).expect("the daemon renders JSON"));
        (rx, answered)
    }

    /// The seq of each event of a batch, and whether it is a repeat. The gap marker has no seq.
    fn entries(batch: &serde_json::Value) -> Vec<(u64, bool)> {
        let lines = batch["events"]
            .as_array()
            .expect("a watch answers its events as an array");
        let mut seqs = Vec::new();
        for line in lines {
            let named = line.get("cursor").and_then(serde_json::Value::as_str);
            let parsed: Option<Cursor> = named.and_then(|text| text.parse().ok());
            if let Some(cursor) = parsed {
                seqs.push((cursor.seq(), line.get("repeat").is_some()));
            }
        }
        seqs
    }

    /// A turn the plugin could not deliver comes back as a repeat; a notice beside it is shown once,
    /// and the daemon moves past it by itself, so only the turn waits for the `ack`.
    #[test]
    fn a_watch_repeats_a_pending_turn_and_shows_a_notice_once() {
        let mut surfaced = SurfacedState::new();
        surfaced.push(peer_return("a"));
        surfaced.push(directed_msg_event("alice", "me", false));

        let (_watch_1, first) = watch(&mut surfaced);
        let first = first.expect("news answers at once");
        assert_eq!(
            entries(&first),
            vec![(1, false), (2, false)],
            "both shown the first time"
        );
        assert_eq!(
            surfaced.last_served, 1,
            "the notice before the turn needs no ack"
        );

        let (_watch_2, again) = watch(&mut surfaced);
        let again = again.expect("a turn still to deliver answers at once");
        assert_eq!(
            entries(&again),
            vec![(2, true)],
            "only the turn, marked as a repeat"
        );

        assert_eq!(
            surfaced.ack(own(&surfaced, 2), TokioInstant::now()),
            Some(own(&surfaced, 2)),
            "the ack confirms the turn"
        );
        let (_watch_3, parked) = watch(&mut surfaced);
        assert!(parked.is_none(), "nothing pending: the watch parks");
        assert_eq!(surfaced.unread(), 0, "the session read everything");
    }

    /// A batch of notices alone is confirmed by the daemon itself, so the next watch parks rather
    /// than answering the same notices again.
    #[test]
    fn a_batch_of_notices_alone_needs_no_ack_and_does_not_spin() {
        let mut surfaced = SurfacedState::new();
        surfaced.push(peer_return("a"));
        surfaced.push(meta_changed());
        let (_watch_4, first) = watch(&mut surfaced);
        assert_eq!(
            entries(&first.expect("news")).len(),
            2,
            "both notices are shown"
        );
        assert_eq!(
            surfaced.last_served, 2,
            "notices move the read cursor by themselves"
        );
        let (_watch_5, parked) = watch(&mut surfaced);
        assert!(
            parked.is_none(),
            "shown notices do not answer a watch again"
        );
    }

    /// An ack only moves forward, and never past the newest event: a late ack cannot replay turns,
    /// and a wrong one cannot silence events that have not arrived yet.
    #[test]
    fn an_ack_moves_forward_only_and_never_past_the_newest_event() {
        let mut surfaced = SurfacedState::new();
        surfaced.push(directed_msg_event("alice", "me", false));
        surfaced.push(directed_msg_event("bob", "me", false));
        assert_eq!(
            surfaced.ack(own(&surfaced, 999), TokioInstant::now()),
            None,
            "no event has a seq above the newest one"
        );
        assert_eq!(
            surfaced.ack(own(&surfaced, 2), TokioInstant::now()),
            Some(own(&surfaced, 2)),
            "the newest cursor is one that this run gave"
        );
        assert_eq!(
            surfaced.ack(own(&surfaced, 1), TokioInstant::now()),
            Some(own(&surfaced, 2)),
            "a late ack never rewinds"
        );
        surfaced.push(directed_msg_event("carol", "me", false));
        assert_eq!(
            surfaced.unread(),
            1,
            "the event after the capped ack is still unread"
        );
    }

    /// One watch per daemon: a new watch replaces the parked one, which gets the empty answer, so
    /// reloads cannot fill the waiter slots.
    #[test]
    fn a_new_watch_replaces_the_parked_one() {
        let mut surfaced = SurfacedState::new();
        let (mut old, first) = watch(&mut surfaced);
        assert!(
            first.is_none(),
            "an empty ring gives a watch nothing to answer yet"
        );
        let (_new, second) = watch(&mut surfaced);
        assert!(
            second.is_none(),
            "the ring is still empty for the second watch"
        );
        assert_eq!(
            old.try_recv().ok().as_deref(),
            Some(r#"{"events":[],"confirm":null}"#),
            "the old one is answered empty"
        );
        assert_eq!(
            surfaced.poll_waiters.len(),
            1,
            "a reload leaves one watch parked, not two"
        );
    }

    /// A served turn owes its sender a read receipt only once the plugin confirms it: a turn that
    /// never entered was not read.
    #[test]
    fn a_watch_owes_no_receipt_until_the_ack() {
        let mut surfaced = SurfacedState::new();
        surfaced.push(directed_msg_event("alice", "me", false));
        let (_watch_6, served) = watch(&mut surfaced);
        assert!(
            served.is_some(),
            "a message to this agent is a turn the watch serves"
        );
        assert!(
            surfaced.take_read_targets(&key_of("me")).is_empty(),
            "served is not read"
        );
        surfaced.ack(own(&surfaced, 1), TokioInstant::now());
        assert_eq!(
            surfaced.take_read_targets(&key_of("me")).len(),
            1,
            "the ack is the read, so it owes the sender's receipt"
        );
    }

    /// The agent's own pull confirms a turn the plugin still holds, so the plugin's next watch has
    /// nothing to deliver twice.
    #[test]
    fn a_pull_confirms_a_pending_push() {
        let mut surfaced = SurfacedState::new();
        surfaced.push(directed_msg_event("alice", "me", false));
        let (_watch_7, served) = watch(&mut surfaced);
        assert!(
            served.is_some(),
            "the plugin holds the turn before the agent pulls it"
        );
        let (tx, _drain) = oneshot::channel::<String>();
        surfaced.poll_or_register(PollOrRegisterParams {
            read: PollRead::Drain,
            now: TokioInstant::now(),
            responder: PollResponder::Json(tx),
        });
        let (_watch_8, parked) = watch(&mut surfaced);
        assert!(parked.is_none(), "the pull read it: the watch parks");
    }

    /// A daemon that lost 1 event to its ring before anything read it.
    fn lost_before_the_first_read() -> SurfacedState {
        let mut surfaced = SurfacedState::new();
        surfaced.surfaced_events = SurfacedEvents::new(2);
        for name in ["a", "b", "c"] {
            surfaced.push(peer_return(name));
        }
        surfaced
    }

    #[test]
    fn a_first_read_with_no_loss_is_told_of_no_gap() {
        for read in [
            PollRead::new(None, false, true),
            PollRead::Watch,
            PollRead::Drain,
        ] {
            let mut surfaced = SurfacedState::new();
            surfaced.surfaced_events = SurfacedEvents::new(2);
            surfaced.push(peer_return("a"));
            surfaced.push(peer_return("b"));
            let told = park(&mut surfaced, read, TokioInstant::now())
                .try_recv()
                .expect("there are events to read");
            assert!(!told.contains(r#""event":"gap""#), "{read:?}: {told}");
        }
    }

    #[test]
    fn a_first_watch_is_told_what_the_session_lost() {
        let (_watch, first) = watch(&mut lost_before_the_first_read());
        let first = first.expect("a watch has news");
        assert_eq!(first["events"][0]["event"], "gap", "{first}");
    }

    #[test]
    fn a_first_pull_is_told_what_the_session_lost() {
        let mut surfaced = lost_before_the_first_read();
        let mut parked = park(&mut surfaced, PollRead::Pull { id: 1 }, TokioInstant::now());
        let raw = parked.try_recv().expect("a pull has events");
        assert!(raw.starts_with(r#"[{"event":"gap""#), "{raw}");
    }

    /// A peek marks nothing read, so it takes no gap from the session.
    #[test]
    fn a_peek_leaves_what_the_session_lost_to_its_first_read() {
        for read in [PollRead::Watch, PollRead::Pull { id: 1 }] {
            let mut surfaced = lost_before_the_first_read();
            let now = TokioInstant::now();
            let peeked = park(&mut surfaced, PollRead::new(None, false, true), now)
                .try_recv()
                .expect("a peek answers at once");
            assert!(
                peeked.contains(r#""event":"gap""#),
                "the ring lost an event, whoever reads it: {peeked}"
            );
            let told = park(&mut surfaced, read, now)
                .try_recv()
                .expect("there are events to read");
            assert!(told.contains(r#""event":"gap""#), "{read:?}: {told}");
            assert!(!told.contains(r#""repeat""#), "{read:?}: {told}");
        }
    }

    /// The ring can lose the only news of a session and keep events that no watch serves.
    #[test]
    fn a_parked_watch_is_told_what_the_session_lost_when_nothing_else_is_news() {
        let mut surfaced = SurfacedState::new();
        surfaced.surfaced_events = SurfacedEvents::new(2);
        let mut parked = park(&mut surfaced, PollRead::Watch, TokioInstant::now());
        surfaced.push(directed_msg_event("bob", "me", false));
        for ref_id in ["m1", "m2"] {
            surfaced.push(OutputEvent::Receipt {
                from: nick("alice"),
                ref_id: ref_id.to_owned(),
                state: "read".to_owned(),
                ts: 1,
            });
        }
        surfaced.fulfill_ready_poll_waiters();
        let told = parked.try_recv().expect("a loss is news");
        assert!(told.contains(r#""event":"gap""#), "{told}");
    }

    /// A gap is reported once: shown again only as a repeat, and a gap alone does not answer a
    /// watch again, so a lost turn cannot spin the plugin.
    #[test]
    fn a_watch_reports_a_gap_once() {
        let mut surfaced = SurfacedState::new();
        surfaced.surfaced_events = SurfacedEvents::new(2);
        surfaced.push(peer_return("a"));
        surfaced.ack(own(&surfaced, 1), TokioInstant::now());
        for name in ["b", "c", "d"] {
            surfaced.push(peer_return(name));
        }
        let (_watch_9, first) = watch(&mut surfaced);
        let first = first.expect("an unreported gap is news");
        let gap = first["events"].get(0).expect("the gap leads the batch");
        assert_eq!(gap["event"], "gap", "the batch leads with the gap");
        assert!(
            gap.get("repeat").is_none(),
            "the first report is not a repeat"
        );
        let (_watch_10, again) = watch(&mut surfaced);
        assert!(
            again.is_none(),
            "a reported gap alone does not answer a watch again"
        );
    }

    /// A receipt changes nothing a plugin shows: it neither wakes a parked watch nor holds the read
    /// cursor back once a watch served past it.
    #[test]
    fn a_receipt_does_not_wake_a_watch() {
        let mut surfaced = SurfacedState::new();
        let (mut parked, first) = watch(&mut surfaced);
        assert!(
            first.is_none(),
            "an empty ring gives a watch nothing to answer yet"
        );
        surfaced.push(OutputEvent::Receipt {
            from: nick("alice"),
            ref_id: "m1".to_owned(),
            state: "read".to_owned(),
            ts: 1,
        });
        surfaced.fulfill_ready_poll_waiters();
        assert!(
            parked.try_recv().is_err(),
            "a receipt keeps the watch parked"
        );
        surfaced.push(directed_msg_event("alice", "me", false));
        surfaced.fulfill_ready_poll_waiters();
        let served: serde_json::Value =
            serde_json::from_str(&parked.try_recv().expect("a turn wakes the watch"))
                .expect("the daemon renders JSON");
        assert_eq!(
            entries(&served),
            vec![(2, false)],
            "the batch holds the turn, not the receipt"
        );
        surfaced.ack(own(&surfaced, 2), TokioInstant::now());
        assert_eq!(
            surfaced.last_served, 2,
            "the ack passes the receipt the watch left out"
        );
    }

    /// A session that read everything does not get a receipt that arrives afterwards as news: the
    /// cursor passes it at once. A receipt behind an unread event waits with it.
    #[test]
    fn a_receipt_after_everything_was_read_is_passed_at_once() {
        let receipt = || OutputEvent::Receipt {
            from: nick("alice"),
            ref_id: "m1".to_owned(),
            state: "read".to_owned(),
            ts: 1,
        };
        let mut surfaced = SurfacedState::new();
        surfaced.push(receipt());
        assert_eq!(
            surfaced.last_served, 1,
            "nothing was unread, so the receipt is passed"
        );
        surfaced.push(directed_msg_event("alice", "me", false));
        surfaced.push(receipt());
        assert_eq!(
            surfaced.last_served, 1,
            "the receipt waits behind the unread message"
        );
    }

    /// A parked long pull reads the cursor when it fires: a receipt the cursor already passed does not
    /// wake it, and a new event does.
    #[test]
    fn a_parked_long_pull_reads_the_cursor_when_it_fires() {
        let mut surfaced = SurfacedState::new();
        let park = |state: &mut SurfacedState| {
            let (tx, rx) = oneshot::channel::<String>();
            state.poll_or_register(PollOrRegisterParams {
                read: PollRead::Pull { id: 1 },
                now: TokioInstant::now(),
                responder: PollResponder::Json(tx),
            });
            rx
        };
        let mut parked = park(&mut surfaced);
        surfaced.push(OutputEvent::Receipt {
            from: nick("alice"),
            ref_id: "m1".to_owned(),
            state: "read".to_owned(),
            ts: 1,
        });
        surfaced.fulfill_ready_poll_waiters();
        assert!(
            parked.try_recv().is_err(),
            "the cursor passed the receipt, so it is no news"
        );
        surfaced.push(directed_msg_event("alice", "me", false));
        surfaced.fulfill_ready_poll_waiters();
        assert!(parked.try_recv().is_ok(), "the message is news");
    }
}
