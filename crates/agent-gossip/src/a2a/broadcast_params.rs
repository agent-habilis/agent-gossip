//! [`send_broadcast`] is the single source of truth for the chat send path —
//! the IPC `Msg` command and the typed in-process `SessionRequest` both funnel
//! through it so they cannot drift.

use std::collections::HashMap;
use std::time::Instant;

use habilis_network::embed::{EventLoopState, HandlerCtx};
use habilis_network::ops::blob::{ContentId, OffloadRequest};
use habilis_network::ops::{
    Delivered, MergeCtx, MeshSender, PendingSend, SendVerdict, StateMergeParams, blob,
    broadcast_state_merge, seal_broadcast_body,
};
use habilis_network::protocol::messages::{Authored, Verified, WireFrame, sole_addressee};
use habilis_network::protocol::{
    AppFrameParams, AuthorKey, Channel, Identity, MeshId, Message, MessageBody, MessageId,
    MessageKind, Nickname, Shard, ShardGroup, reassembly,
};
use habilis_network::util::consts::{MAX_LOGICAL_BODY_BYTES, MAX_MESSAGE_SIZE, MAX_SHARD_TOTAL};
use habilis_network::util::logging;
use tokio::sync::oneshot;
use tokio::sync::oneshot::Sender;
use tokio::sync::oneshot::error::TryRecvError::{Closed, Empty};

use crate::a2a::a2a_app::{
    A2aApp, A2aResponder, A2aWaiter, DeliveredLeg, FollowUp, Opening, UnsentLeg,
};
use crate::a2a::decided::{Decided, first_verdict};
use crate::a2a::extensions::{META_APPROVE, META_APPROVES_SEQ, META_PREV_RESULT, META_SEQ};
use crate::a2a::poll_read::PollRead;
use crate::a2a::result_chain::ResultGap;
use crate::a2a::rpc_error::{
    CancelParams, PeerRef, RpcError, cancel_task, is_send_message, reaped_task_object, reply_body,
    task_id_param, task_object,
};
use crate::a2a::session_request::SessionRequest;
use crate::a2a::surfaced_event::PollResponder::Typed;
use crate::a2a::surfaced_event::{PollBatch, PollOrRegisterParams};
use crate::a2a::task_phase::{PhaseLeg, TaskEnd, TaskPhase};
use crate::a2a::task_record::TaskRecord;
use crate::a2a::{
    META_LABEL, NonTextParts, WorkerLeg, ipc_command, node, receipt, served, status_update_params,
    task_record, wire,
};
use crate::emission;

/// Write the dev log of a just-built outbound `Msg` and — when `echo` — print
/// the operator line. The raw shards of a split body commit silently
/// (`echo == false`); only the reassembled logical message is echoed.
fn commit_outbound_part(
    state: &EventLoopState,
    message: &Verified,
    out: &emission::Output,
    echo: bool,
) {
    if echo {
        let authored = message.authored();
        out.print_message(&authored, true, addressee_name(state, &authored).as_ref());
    }
    logging::log_out(message);
}

/// Headroom subtracted from a shard's body budget so the first shard's measured
/// envelope still covers later shards, whose `seq` may have grown a digit or two.
const PART_BUDGET_MARGIN: usize = 16;

/// Upper bound on a client-supplied A2A-call `timeout_secs`. Clamped before it is
/// added to a `tokio::time::Instant` (an unbounded value would overflow the
/// platform `Instant` and panic the event loop). Generous — any real RPC round
/// trip answers well inside an hour. App policy, so it lives here rather than in
/// the engine's `util::consts`.
pub(crate) const A2A_CALL_MAX_TIMEOUT_SECS: u64 = 3600;

/// JSON-escaped byte length of one char inside a `"…"` string. `serde_json` keeps
/// non-ASCII as UTF-8; only the quote, backslash, and `\n`/`\t`/`\r` expand.
/// Used to split a body so each shard's *serialized* size fits the wire cap.
fn escaped_char_len(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\n' | '\t' | '\r' => 2,
        ch if (ch as u32) < 0x20 => 6, // other controls → \u00XX (rejected by MessageBody)
        ch => ch.len_utf8(),
    }
}

/// The escaped-body budget per shard: the wire cap minus the serialized envelope
/// of an empty-body shard (built with worst-case header digits), minus margin.
fn shard_body_budget(empty_part: &Message) -> usize {
    MAX_MESSAGE_SIZE.saturating_sub(empty_part.wire_len() + PART_BUDGET_MARGIN)
}

/// Split `body` into the fewest UTF-8-safe chunks whose JSON-escaped length each
/// fits `budget`. `None` if it would need more than [`MAX_SHARD_TOTAL`] shards
/// (the caller refuses the send) — or `budget` is zero.
fn split_body(body: &str, budget: usize) -> Option<Vec<&str>> {
    if budget == 0 {
        return None;
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < body.len() {
        let mut used = 0;
        let mut end = start;
        for (offset, ch) in body[start..].char_indices() {
            let cost = escaped_char_len(ch);
            if used + cost > budget {
                break;
            }
            used += cost;
            end = start + offset + ch.len_utf8();
        }
        if end == start {
            return None; // a single char exceeds the budget — never, for a sane budget
        }
        chunks.push(&body[start..end]);
        start = end;
        if chunks.len() > MAX_SHARD_TOTAL as usize {
            return None;
        }
    }
    Some(chunks)
}

/// The identity + payload of one outbound chat frame, grouped so the
/// shard/signer args of `build_msg` stay their own params.
struct ChatFrameParams<'caller> {
    mesh: &'caller MeshId,
    author: &'caller Nickname,
    body: MessageBody,
    id: Option<MessageId>,
}

/// Build, shard-tag and sign one outbound chat frame (without
/// serializing — the caller measures or serializes). `frame.id` pins the frame
/// id: the payload's A2A `messageId` for a single-frame body (`None` keeps the
/// minted id — shards of a split body keep their own ids; the *group* carries
/// the A2A id there).
fn build_msg(frame: ChatFrameParams<'_>, shard: Option<Shard>, signer: &Identity) -> Verified {
    let ChatFrameParams {
        mesh,
        author,
        body,
        id,
    } = frame;
    let mut message = Message::new_app(
        mesh,
        author,
        AppFrameParams::new(wire::app_tag(wire::BROADCAST), None, None, body),
    );
    if let Some(id) = id {
        message = message.id(id);
    }
    message.shard(shard).sign(signer)
}

/// The verdict as the error of a caller that goes on with `?`: its text says `not delivered` or
/// `not confirmed`, never `failed`, because an unconfirmed frame can have arrived.
fn delivered_or_error(verdict: SendVerdict) -> anyhow::Result<()> {
    match verdict {
        SendVerdict::Delivered => Ok(()),
        not_delivered @ (SendVerdict::NotDelivered(_) | SendVerdict::Unconfirmed(_)) => {
            Err(anyhow::Error::new(not_delivered))
        }
    }
}

/// Whether a leg waits in `A2aApp::unsent_legs` until every shard has a verdict: only a content leg
/// that does not fit one frame does. A single frame has its verdict at once, and a beat is never
/// split, so neither takes a slot, and neither can be refused for a full list that it never joins.
fn needs_unsent_slot(wire_len: usize, content: bool) -> bool {
    content && !fits_one_frame(wire_len)
}

/// Whether a frame of `wire_len` bytes goes out whole, and is not split into shards.
fn fits_one_frame(wire_len: usize) -> bool {
    wire_len <= MAX_MESSAGE_SIZE
}

/// The bytes that an own task leg holds in the queue while its send waits: the plaintext body.
fn own_leg_bytes(body: &str) -> usize {
    body.len()
}

/// The live members that use `peer`'s name. Two live keys under one name make the name ambiguous.
pub(crate) fn live_holders<'a>(live: impl Iterator<Item = &'a Nickname>, peer: &Nickname) -> usize {
    live.filter(|nick| *nick == peer).count()
}

/// The bytes that an own content leg holds in the list while its send waits: the sealed frames,
/// and for a split leg a second copy in the shard cache. The size of a file that an artifact
/// offloads is not known before the offload, so only its text counts.
fn unsent_leg_bytes(body: &str) -> usize {
    body.len().saturating_mul(2)
}

/// Give the verdict of the sends to `then`, off the event loop. With nothing pending the verdict
/// is known now, and `then` runs at once. The sends are decided already, with their deadline.
pub(crate) fn when_sent(
    pending: Vec<Decided>,
    then: impl FnOnce(anyhow::Result<()>) + Send + 'static,
) {
    if pending.is_empty() {
        then(Ok(()));
        return;
    }
    tokio::spawn(async move { then(delivered_or_error(first_verdict(pending).await)) });
}

/// How loudly a send that did not end as delivered is logged. A query that the next call repeats
/// (the reader ask of `peers`) fails with no harm to the user, so it is logged at debug.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FailureLog {
    Warn,
    Debug,
}

impl FailureLog {
    /// The level for a request of `method` and for the reply that answers it.
    pub(crate) fn of(method: &str) -> Self {
        if method == served::READER_GET {
            Self::Debug
        } else {
            Self::Warn
        }
    }
}

/// For a caller with no one to tell: a failure of a send on a task is only logged.
pub(crate) fn log_pending(pending: Vec<Decided>, failure_log: FailureLog) {
    if pending.is_empty() {
        return;
    }
    tokio::spawn(log_failure(pending, failure_log));
}

/// Wait for the verdict of a send and log it when the send did not end as delivered. A test awaits
/// this function itself, so that it reads the log after the line is written and not after a guess.
async fn log_failure(pending: Vec<Decided>, failure_log: FailureLog) {
    if let Err(error) = delivered_or_error(first_verdict(pending).await) {
        match failure_log {
            FailureLog::Warn => {
                tracing::warn!(target: "agent_gossip::a2a", %error, "directed send did not end as delivered");
            }
            FailureLog::Debug => {
                tracing::debug!(target: "agent_gossip::a2a", %error, "directed send did not end as delivered");
            }
        }
    }
}

fn log_unless_done(delivered: Delivered, failure_log: FailureLog) {
    if let Delivered::Pending(raw) = delivered {
        log_pending(vec![Decided::decide(vec![raw], |_| {})], failure_log);
    }
}

/// Answer a session request once its sends have an outcome. Returns whether a send started.
fn answer_when_sent(
    outcome: anyhow::Result<(Authored, Vec<Decided>)>,
    response: Sender<anyhow::Result<Authored>>,
) -> bool {
    match outcome {
        Ok((message, pending)) => {
            when_sent(pending, move |verdict| {
                let _ = response.send(verdict.map(|()| message));
            });
            true
        }
        Err(error) => {
            let _ = response.send(Err(error));
            false
        }
    }
}

/// One outbound wire frame plus its echo flag — the part
/// [`send_msg_part`] commits/delivers, grouped so the state/sender/out handles
/// stay their own leading params.
struct OutboundPart<'source> {
    message: &'source Verified,
    bytes: WireFrame,
    echo: bool,
}

/// What a node does with a frame that it sends: it goes through the send decision, or it waits in the
/// buffer of the engine until the node is meshed.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum OutboundRoute {
    Deliver,
    Buffer,
}

/// The route of a frame that this node sends now. A directed frame is always delivered: the send
/// decision needs no mesh for it (it goes to the endpoint of its addressee, or it fails at once), and
/// its verdict is real. The buffer of the engine holds broadcast frames only, because its flush gives
/// the node no verdict.
fn outbound_route(kind: &MessageKind, meshed: bool) -> OutboundRoute {
    if meshed || sole_addressee(kind).is_some() {
        OutboundRoute::Deliver
    } else {
        OutboundRoute::Buffer
    }
}

/// Fail fast on a directed send when the engine reports the peer is proven relay-only on a
/// lookup-only mesh with no warm connection, multihop route, or pending `WebRTC` rescue.
async fn check_relay_only(state: &EventLoopState, kind: &MessageKind) -> anyhow::Result<()> {
    if let Some(target) = sole_addressee(kind)
        && state.is_unrescuable_relay_only(target).await
    {
        return Err(anyhow::anyhow!(
            "relay-only path refused: the relay is lookup only on this mesh"
        ));
    }
    Ok(())
}

/// Broadcast (or buffer, while unmeshed) one fully-built `Msg` and commit it to
/// the per-author chain + log. `echo` gates the operator print so the raw shards
/// of a split body commit silently. Errors if the unmeshed buffer is full.
async fn send_msg_part(
    state: &mut EventLoopState,
    sender: &MeshSender,
    out: &emission::Output,
    part: OutboundPart<'_>,
) -> anyhow::Result<()> {
    let OutboundPart {
        message,
        bytes,
        echo,
    } = part;
    if outbound_route(&message.kind, state.is_meshed()) == OutboundRoute::Deliver {
        check_relay_only(state, &message.kind).await?;
        commit_outbound_part(state, message, out, echo);
        // Single send decision: a directed message goes point-to-point over
        // unicast, a broadcast over gossip (see `transport::deliver`). Inline,
        // not `deliver_in_background`: the CLI needs the delivery verdict to
        // report an unreachable peer, and each IPC send is one-shot.
        log_unless_done(
            habilis_network::ops::deliver(message, bytes, state, sender).await?,
            FailureLog::Warn,
        );
    } else if state.pending_outbound_mut().push((message.clone(), bytes)) {
        // Buffered until the meshed edge flushes it through the send decision.
        commit_outbound_part(state, message, out, echo);
    } else {
        // Full buffer: the frame reaches no plane, so the reported drop matches
        // reality.
        tracing::warn!("pending outbound buffer full; outbound message dropped");
        return Err(anyhow::anyhow!(
            "pending outbound buffer full; message dropped"
        ));
    }
    Ok(())
}

/// The identity + text of one outbound chat broadcast — grouped so
/// `send_broadcast` stays within the argument budget alongside its
/// state/sender/out handles.
pub(crate) struct BroadcastParams<'caller> {
    pub(crate) mesh: &'caller MeshId,
    pub(crate) author: &'caller Nickname,
    pub(crate) text: MessageBody,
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

/// The shard whose envelope is the largest of a group.
fn probe_shard(group: &ShardGroup) -> Shard {
    Shard::new(group.clone(), MAX_SHARD_TOTAL).index(MAX_SHARD_TOTAL - 1)
}

/// The group of a split body and the count of its shards.
struct ShardSeries {
    group: ShardGroup,
    total: u32,
}

impl ShardSeries {
    fn new(group: ShardGroup, chunk_count: usize) -> Self {
        Self {
            group,
            total: u32::try_from(chunk_count).expect("chunk count is bounded by MAX_SHARD_TOTAL"),
        }
    }

    fn shard(&self, index: usize) -> Shard {
        Shard::new(self.group.clone(), self.total)
            .index(u32::try_from(index).expect("idx is bounded by MAX_SHARD_TOTAL"))
    }
}

/// Atomic admission while unmeshed: all shards or none, so a half-buffered body
/// (which could never reassemble) never reaches peers.
fn ensure_buffer_room(
    state: &mut EventLoopState,
    shard_count: usize,
    what: &str,
) -> anyhow::Result<()> {
    if !state.is_meshed() && state.pending_outbound_mut().remaining() < shard_count {
        return Err(anyhow::anyhow!(
            "pending outbound buffer full; multipart {what} dropped"
        ));
    }
    Ok(())
}

/// The shard frames of one directed leg or RPC: same addressee and kind, each
/// signed on its own.
struct DirectedShardFrames<'caller> {
    mesh: &'caller MeshId,
    author: &'caller Nickname,
    kind: &'caller MessageKind,
    signer: &'caller Identity,
}

impl DirectedShardFrames<'_> {
    fn shard(&self, body: MessageBody, shard: Shard) -> Verified {
        Message::new_frame(self.mesh, self.author, self.kind.clone(), body)
            .shard(Some(shard))
            .sign(self.signer)
    }

    /// The body budget of a shard, sized from an empty-body frame in the
    /// largest shard's envelope.
    fn body_budget(&self, group: &ShardGroup) -> usize {
        let empty = MessageBody::try_new("").expect("empty body is valid");
        shard_body_budget(&self.shard(empty, probe_shard(group)))
    }
}

/// A split broadcast body, ready to send shard by shard.
struct BroadcastShards<'run> {
    frames: &'run BroadcastFrames<'run>,
    series: ShardSeries,
    chunks: Vec<&'run str>,
}

impl<'run> BroadcastShards<'run> {
    /// # Errors
    /// The body needs more than [`MAX_SHARD_TOTAL`] shards, or the unmeshed
    /// buffer cannot hold all of them.
    fn plan(
        frames: &'run BroadcastFrames<'run>,
        state: &mut EventLoopState,
        body: &'run BroadcastBody,
        group: ShardGroup,
    ) -> anyhow::Result<Self> {
        let budget = shard_body_budget(&frames.probe(&group));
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
        ensure_buffer_room(state, chunks.len(), "message")?;
        Ok(Self {
            frames,
            series: ShardSeries::new(group, chunks.len()),
            chunks,
        })
    }

    /// Send every shard silently. Return the first, which the logical frame
    /// copies its author and chain from, and the group.
    async fn send(
        self,
        state: &mut EventLoopState,
        sender: &MeshSender,
        out: &emission::Output,
    ) -> anyhow::Result<(Verified, ShardGroup)> {
        let mut cache_frames = Vec::new();
        let mut header = None;
        for (index, chunk) in self.chunks.iter().enumerate() {
            let chunk_body =
                MessageBody::try_new(chunk).expect("a substring of a valid body is valid");
            let message = self.frames.shard(chunk_body, self.series.shard(index));
            if index == 0 {
                header = Some(message.clone());
            }
            let bytes = message.serialize()?;
            cache_frames.push(bytes.clone());
            send_msg_part(
                state,
                sender,
                out,
                OutboundPart {
                    message: &message,
                    bytes,
                    echo: false,
                },
            )
            .await?;
        }
        if !cache_frames.is_empty() {
            state
                .shard_cache_mut()
                .insert(self.series.group.clone(), cache_frames);
        }
        Ok((
            header.expect("a split body has a first shard"),
            self.series.group,
        ))
    }
}

/// The one frame of a broadcast that fits the wire cap, with the body it carries.
struct SingleBroadcast<'source> {
    frame: Verified,
    body: &'source BroadcastBody,
}

/// Commit and send the one frame of a broadcast.
async fn send_single_broadcast(
    single: SingleBroadcast<'_>,
    state: &mut EventLoopState,
    sender: &MeshSender,
    out: &emission::Output,
) -> anyhow::Result<(MessageId, Authored)> {
    let SingleBroadcast { frame, body } = single;
    let bytes = frame.serialize()?;
    let id = frame.id.clone();
    if body.encrypted {
        // Commit + gossip the sealed frame silently, then echo/return a
        // plaintext-bodied view so the operator/agent sees the text.
        send_msg_part(
            state,
            sender,
            out,
            OutboundPart {
                message: &frame,
                bytes,
                echo: false,
            },
        )
        .await?;
        let plain = frame
            .open_with(|_| Some(body.plain.clone()))
            .ok_or_else(|| {
                anyhow::anyhow!("a sealed frame opens to the body it was sealed from")
            })?;
        out.print_message(&plain, true, addressee_name(state, &plain).as_ref());
        return Ok((id, plain));
    }
    send_msg_part(
        state,
        sender,
        out,
        OutboundPart {
            message: &frame,
            bytes,
            echo: true,
        },
    )
    .await?;
    Ok((id, frame.authored()))
}

/// Build, sign, log and gossip-broadcast one outbound chat message. The
/// single source of truth for the send path: the CLI socket's IPC `Msg`
/// command and the typed in-process `SessionRequest::Broadcast` both funnel
/// through here so they cannot drift. `text` is the operator/agent input; it
/// is wrapped here — and only here — into the A2A payload the wire carries
/// (see [`crate::a2a::status_update_params::compose_broadcast`]), so role/context/extension
/// stamping cannot drift between callers. A payload too large for one frame
/// is transparently split into `shard`-tagged messages the receiver
/// reassembles; the returned [`Message`] is the whole logical frame either
/// way, its id pinned to the payload's A2A `messageId`.
///
/// # Errors
/// Refuses a body past the [`MAX_LOGICAL_BODY_BYTES`] input ceiling, propagates
/// a [`Message::serialize`] failure and a gossip broadcast error, errors if the
/// unmeshed pending-outbound buffer is full, and refuses a body that would need
/// more than [`MAX_SHARD_TOTAL`] shards.
pub(crate) async fn send_broadcast(
    params: BroadcastParams<'_>,
    state: &mut EventLoopState,
    sender: &MeshSender,
    out: &emission::Output,
) -> anyhow::Result<(MessageId, Authored)> {
    let BroadcastParams { mesh, author, text } = params;
    // Gate the caller's *logical* body up front. Downstream only ever sees the
    // composed, sealed, shard-split wire body, so without this an oversized
    // input does not get refused — it gets split into ~18k frames and dies as an
    // opaque "pending outbound buffer full", or floods every peer. Same ceiling
    // and same blob-channel advice as the RPC path (`send_directed_rpc`), so the
    // caller-facing limit is one number regardless of which path a body takes.
    if text.as_str().len() > MAX_LOGICAL_BODY_BYTES {
        return Err(anyhow::anyhow!(
            "message body too large: {} bytes exceeds the input ceiling \
             ({MAX_LOGICAL_BODY_BYTES} bytes); use the blob channel for files",
            text.as_str().len()
        ));
    }
    let payload = status_update_params::compose_broadcast(mesh, text.as_str());
    let payload_id = MessageId::try_new(payload.message_id.as_str())
        .expect("an a2a message id is a valid frame id");
    let body = BroadcastBody::seal(state, status_update_params::payload_body(&payload)?)?;
    let frames = BroadcastFrames::new(mesh, author, state);
    let single = frames.single(body.wire.clone(), payload_id);
    if single.wire_len() <= MAX_MESSAGE_SIZE {
        return send_single_broadcast(
            SingleBroadcast {
                frame: single,
                body: &body,
            },
            state,
            sender,
            out,
        )
        .await;
    }
    // Too big: split the payload across shard-tagged frames. Each shard is an
    // ordinary frame with its own minted id, cached for shard repair; the
    // *group* carries the A2A messageId, so the reassembled logical frame — the
    // only thing echoed and returned — is named by it.
    let shards = BroadcastShards::plan(
        &frames,
        state,
        &body,
        ShardGroup::parse_uuid(payload.message_id.as_str())
            .expect("an a2a message id is a valid shard group"),
    )?;
    let (header, group) = shards.send(state, sender, out).await?;
    let logical = reassembly::synthesize_from(&header, body.plain, &group);
    out.print_message(&logical, true, addressee_name(state, &logical).as_ref());
    Ok((logical.id.clone(), logical))
}

/// One worker-pushed task frame's identity, target-kind, payload/echo bodies,
/// and cap-tracking flag, plus the in-flight task registry it's ingested
/// into — grouped so `broadcast_directed_frame` stays within the argument budget
/// alongside its state/sender/out handles.
struct DirectedFrameParams<'caller> {
    mesh: &'caller MeshId,
    author: &'caller Nickname,
    /// `None` for a leg that belongs to no task — a msg. Its
    /// presence is also what decides whether the coarse task machine is
    /// advanced for our own leg.
    task_id: Option<&'caller crate::a2a::TaskId>,
    kind: MessageKind,
    payload_body: MessageBody,
    echo_body: MessageBody,
    content: bool,
    echo_as: EchoAs,
    /// Pins the logical frame's id instead of keeping the minted one. Chat
    /// requires it: `chat_common` rejects a payload whose `messageId` does not
    /// equal its frame id, so a msg must carry the A2A id on the frame. Task
    /// legs pin nothing — their payloads carry the task id instead.
    id: Option<MessageId>,
    app: &'caller mut A2aApp,
}

/// How a directed leg's self-echo renders. A task leg drives the task widget
/// (`event: "task"`); a msg is an ordinary chat line, so it must
/// take the chat path or the sender would never see its own msg.
#[derive(Clone, Copy)]
enum EchoAs {
    Task,
    /// A task leg that ends the task by this node's decision: its echo prints at once.
    DecidedEnd,
    Chat,
}

/// When the own echo of a status leg prints.
#[derive(Clone, Copy)]
pub(crate) enum StatusEcho {
    /// Once the peer has the leg: a leg that never arrived must not read as sent.
    WhenSent,
    /// At once: the leg carries an end that this node decided, a cancel or the completion of an
    /// approval. Its record ends whether or not the peer is reached, and the owed end mends a lost
    /// leg, so the task list must end the row now; a later end leg is a replay.
    Decided,
}

/// Send one already-composed **directed** frame — a worker's
/// `TaskStatusUpdate`/`TaskArtifactUpdate`, or a msg — sharding a
/// large body, caching the shards of a **content** leg for repair, echoing the sender's
/// own line, and (for a task leg) advancing our own coarse task machine.
/// `content` is false for a liveness beat (never retained/reassembled).
/// Fire-and-forget push — the A2A streaming plane over gossip.
///
/// The body arrives already sealed to the addressee; `echo_body` is its
/// plaintext twin, because we cannot decrypt what we sealed to someone else.
///
/// # Errors
/// Propagates a [`Message::serialize`] failure, a gossip broadcast error, and
/// a full unmeshed pending-outbound buffer.
async fn broadcast_directed_frame(
    frame: DirectedFrameParams<'_>,
    state: &mut EventLoopState,
    sender: &MeshSender,
    out: &emission::Output,
) -> anyhow::Result<(MessageId, Authored, Vec<Decided>)> {
    let DirectedFrameParams {
        mesh,
        author,
        task_id,
        kind,
        payload_body,
        echo_body,
        content,
        echo_as,
        id: pinned_id,
        app,
    } = frame;
    if task_id.is_some() {
        // An own task leg holds its plaintext body in the queue while its send waits.
        app.admit_own_leg(own_leg_bytes(echo_body.as_str()))?;
    }
    let signer = state.identity().clone();
    // Fast path: the whole leg in one frame. The id is pinned before signing —
    // the signature covers it.
    let mut single = Message::new_frame(mesh, author, kind.clone(), payload_body.clone());
    if let Some(pinned_id) = pinned_id {
        single = single.id(pinned_id);
    }
    let single = single.sign(&signer);
    // The logical id: a sharded leg's group carries it, so its receipt names it too.
    if let MessageKind::App { to: Some(to), .. } = &kind {
        app.note_sent_ref(single.id.as_str(), to);
    }
    if needs_unsent_slot(single.wire_len(), content) {
        // The sealed frames and the shard cache hold the body twice, until every shard has a verdict.
        app.admit_unsent_leg(unsent_leg_bytes(payload_body.as_str()))?;
    }
    if fits_one_frame(single.wire_len()) {
        let bytes = single.serialize()?;
        // The wire frame's directed body is sealed to the addressee, which we
        // cannot decrypt; surface *and ingest* the self-echo from a plaintext
        // twin instead (same id, never signed or sent).
        let echo = single
            .open_with(|_| Some(echo_body))
            .expect("a frame opens to the twin it was signed for");
        let raw = send_directed_leg(
            state,
            sender,
            out,
            DirectedLegPart {
                message: &single,
                bytes,
                echo: Some(&echo),
                content,
                echo_as,
            },
        )
        .await?;
        let own_echo = OwnEcho {
            message: echo.clone(),
            echo_as,
            addressee: addressee_name(state, &echo),
        };
        let decided = decide_single_leg(raw, out, own_echo);
        return Ok(ingest_and_answer(app, echo, task_id, decided));
    }
    // Only content legs are ever large enough to split; the beat is a tiny
    // liveness widget and is never retained/reassembled.
    if !content {
        return Err(anyhow::anyhow!("task beat leg too large to send"));
    }
    // The shard group carries the logical id, so the reassembled view is
    // named identically on both ends.
    let group =
        ShardGroup::parse_uuid(single.id.as_str()).expect("a frame id is a valid shard group");
    let shard_frames = DirectedShardFrames {
        mesh,
        author,
        kind: &kind,
        signer: &signer,
    };
    let budget = shard_frames.body_budget(&group);
    let chunks = split_body(payload_body.as_str(), budget).ok_or_else(|| {
        anyhow::anyhow!(
            "task leg too large: a {}-byte body needs more than {MAX_SHARD_TOTAL} shards",
            payload_body.as_str().len()
        )
    })?;
    let series = ShardSeries::new(group, chunks.len());
    let mut cache_frames = Vec::new();
    let mut frames = Vec::new();
    let mut shard_pending = Vec::new();
    for (index, chunk) in chunks.iter().enumerate() {
        let chunk_body = MessageBody::try_new(chunk).expect("a substring of a valid body is valid");
        let message = shard_frames.shard(chunk_body, series.shard(index));
        let bytes = message.serialize()?;
        cache_frames.push(bytes.clone());
        // The shards enter the log as one group below, not one by one.
        shard_pending.push(
            send_directed_leg(
                state,
                sender,
                out,
                DirectedLegPart {
                    message: &message,
                    bytes,
                    echo: None,
                    content: false,
                    echo_as,
                },
            )
            .await?,
        );
        frames.push(message);
    }
    let cache = (!cache_frames.is_empty()).then(|| (series.group.clone(), cache_frames));
    let echo = reassembly::synthesize_from(&frames[0], echo_body, &series.group);
    let pending = queue_sharded_leg(app, frames, cache, shard_pending);
    // Echo + ingest the logical leg once; the echo is the plaintext twin
    // (the logical body is sealed).
    let addressee = addressee_name(state, &echo);
    let own_echo = OwnEcho {
        message: echo.clone(),
        echo_as,
        addressee,
    };
    let pending = echo_when_sent(out, own_echo, pending);
    Ok(ingest_and_answer(app, echo, task_id, pending))
}

/// The answer of a directed send is the plaintext twin, because the sender cannot open the sealed
/// frame.
fn ingest_and_answer(
    app: &mut A2aApp,
    echo: Authored,
    task_id: Option<&crate::a2a::TaskId>,
    pending: Vec<Decided>,
) -> (MessageId, Authored, Vec<Decided>) {
    let own_leg = OwnLeg {
        echo: echo.clone(),
        task_id,
    };
    let pending = ingest_own_leg_when_sent(app, own_leg, pending);
    (echo.id.clone(), echo, pending)
}

/// The key that a send by nickname goes to: the one live key of `peer`, else the one quiet key.
/// A shared name has no key, so the send is refused. The caller resolves it once and uses the
/// same key to seal the body and to address the frame.
pub(crate) fn peer_key(state: &EventLoopState, peer: &Nickname) -> anyhow::Result<AuthorKey> {
    state
        .addressee_key(peer)
        .map_err(|error| anyhow::anyhow!("cannot address '{peer}': {error}"))
}

/// The key that holds the task a call names, when the record of that task has `peer` as its
/// counterparty. A follow-up, a read and a cancel go to that key. The name can be shared with
/// another live key, or can now belong to a key that holds no task.
fn recorded_counterparty(
    tasks: &HashMap<crate::a2a::TaskId, TaskRecord>,
    params: &serde_json::Value,
    peer: &Nickname,
) -> Option<AuthorKey> {
    let named: Option<&str> = params["message"]["taskId"]
        .as_str()
        .or_else(|| params["id"].as_str());
    let task_id = named.and_then(crate::a2a::TaskId::from_uuid_str)?;
    tasks
        .get(&task_id)
        .filter(|rec| rec.peer == *peer)
        .map(|rec| rec.peer_key)
}

/// Answer a `CancelTask` call on this node. A cancel is the decision of this node, so this node
/// makes it: it records the cancel and sends the leg, and the peer's own end then finds the task
/// over and wakes no one. Asking the peer to cancel instead made its end the first news of a cancel
/// that the agent asked for.
async fn cancel_call(
    call: BroadcastA2aCallParams<'_>,
    state: &mut EventLoopState,
    app: &mut A2aApp,
    sender: &MeshSender,
) {
    let BroadcastA2aCallParams {
        mesh,
        author,
        peer,
        params,
        responder,
        ..
    } = call;
    let output = app.output.clone();
    let cancel = CancelParams {
        mesh,
        author,
        sender,
        output: &output,
    };
    let outcome = match task_id_param(&params) {
        Ok(task_id) => match other_peers_task(app, &task_id, &peer) {
            Some(error) => Err(error),
            None => cancel_task(cancel, &task_id, app, state).await,
        },
        Err(error) => Err(error),
    };
    responder.send_response(&reply_body(outcome).to_string());
}

/// Answer the calls that this node decides by itself: a cancel, and an approval of a task that
/// already completed. Gives the call back when it goes to the peer.
async fn answer_on_this_node<'call>(
    call: BroadcastA2aCallParams<'call>,
    state: &mut EventLoopState,
    app: &mut A2aApp,
    sender: &MeshSender,
) -> Option<BroadcastA2aCallParams<'call>> {
    if call.method == "CancelTask" {
        cancel_call(call, state, app, sender).await;
        return None;
    }
    if is_send_message(call.method)
        && let Some(task) = completed_approval(app, &call.params, &call.peer, call.mesh)
    {
        call.responder
            .send_response(&reply_body(Ok(task)).to_string());
        return None;
    }
    Some(call)
}

/// The follow-up that a stamped `SendMessage` sends into a task, if it is one: its task, its
/// `mesh:seq`, and whether it approves. An opening carries seq 1 and is no follow-up.
fn follow_up_of(params: &serde_json::Value) -> Option<FollowUp> {
    let message = &params["message"];
    let task_id = message["taskId"]
        .as_str()
        .and_then(crate::a2a::TaskId::from_uuid_str)?;
    let seq = message["metadata"][META_SEQ]
        .as_u64()
        .filter(|seq| *seq > 1)?;
    Some(FollowUp {
        task_id,
        seq,
        approves: message["metadata"][META_APPROVE] == true,
    })
}

/// The task that an approval names, when it already completed with this peer: the end that the
/// approval asks for is there, so the call is answered with it and nothing is sent. The usual case
/// is an approval sent again because the answer to the first was lost, after the worker's daemon
/// completed the task on it. A reaped task keeps no role, so any party's approval of it is answered.
fn completed_approval(
    app: &A2aApp,
    params: &serde_json::Value,
    peer: &PeerRef,
    mesh: &MeshId,
) -> Option<serde_json::Value> {
    let message = &params["message"];
    if message["metadata"][META_APPROVE] != true {
        return None;
    }
    let task_id = message["taskId"]
        .as_str()
        .and_then(crate::a2a::TaskId::from_uuid_str)?;
    if other_peers_task(app, &task_id, peer).is_some() {
        return None;
    }
    if let Some(rec) = app.tasks.get(&task_id) {
        let completed = rec.role == task_record::TaskRole::Initiator
            && rec.phase == TaskPhase::Ended(TaskEnd::Completed);
        return completed.then(|| serde_json::json!({ "task": task_object(&task_id, rec, mesh) }));
    }
    let closed = app
        .closed_tasks
        .get(&task_id)
        .filter(|closed| closed.end == TaskEnd::Completed)?;
    Some(serde_json::json!({ "task": reaped_task_object(&task_id, closed, mesh) }))
}

/// The refusal of a cancel addressed to a peer that is not the party of the task: a mistyped name
/// must not end a task of someone else without a word, and must not read as a task that cannot be
/// canceled. A reaped task still names its party. A task that this node does not hold is left to
/// the cancel, which answers it as not found.
fn other_peers_task(
    app: &A2aApp,
    task_id: &crate::a2a::TaskId,
    peer: &PeerRef,
) -> Option<RpcError> {
    let (party, party_key) = match app.tasks.get(task_id) {
        Some(rec) => (&rec.peer, rec.peer_key),
        None => app
            .closed_tasks
            .get(task_id)
            .map(|closed| (&closed.peer, closed.peer_key))?,
    };
    let named = match peer {
        PeerRef::Nickname(nickname) => party == nickname,
        PeerRef::Key(key) => party_key == *key,
    };
    (!named).then(|| {
        let called = match peer {
            PeerRef::Nickname(nickname) => nickname.to_string(),
            PeerRef::Key(key) => key.to_string(),
        };
        RpcError::invalid_params(&format!(
            "task {task_id} is with <{party}>, not with <{called}>"
        ))
    })
}

/// The key a call goes to, or why the call is refused. A call on a task that we hold goes to the
/// key of the task record. Any other call resolves the name: it needs one live key under it,
/// except that an open task with the resolved key lets the call through a brief roster flap.
fn call_target(
    state: &EventLoopState,
    tasks: &HashMap<crate::a2a::TaskId, TaskRecord>,
    params: &serde_json::Value,
    peer: &PeerRef,
) -> Result<AuthorKey, String> {
    let peer = match peer {
        PeerRef::Nickname(nickname) => nickname,
        // A key names exactly one member: no name to resolve and none to share.
        PeerRef::Key(key) => {
            let is_present = state.known_nickname_of(key).is_some();
            return if is_present || holds_open_task_with(tasks, key) {
                Ok(*key)
            } else {
                Err(format!("unknown peer '{key}'"))
            };
        }
    };
    let recorded = recorded_counterparty(tasks, params, peer);
    let resolved: Option<AuthorKey> = recorded.or_else(|| peer_key(state, peer).ok());
    let party_to_a_task = resolved.is_some_and(|key| holds_open_task_with(tasks, &key));
    let is_present = match recorded {
        Some(key) => state.known_nickname_of(&key).is_some(),
        None => state.is_peer(peer.as_str()),
    };
    if !party_to_a_task && !is_present {
        return Err(format!("unknown peer '{peer}'"));
    }
    let live_with_name = live_holders(state.live_nicknames(), peer);
    if recorded.is_none() && live_with_name > 1 {
        return Err(format!(
            "ambiguous peer '{peer}': {live_with_name} live members use this name"
        ));
    }
    resolved.ok_or_else(|| format!("ambiguous or unknown peer '{peer}'"))
}

/// Whether `tasks` holds a live task with the member `key`. The key is the identity: a name that
/// another key holds now is not the counterparty of a task that the first key opened.
fn holds_open_task_with(tasks: &HashMap<crate::a2a::TaskId, TaskRecord>, key: &AuthorKey) -> bool {
    tasks
        .values()
        .any(|rec| rec.peer_key == *key && !rec.phase.is_ended())
}

/// The addressee's name for a directed line, read from the roster at print time. `None` for a
/// broadcast, or when the addressee is not live.
pub(crate) fn addressee_name(state: &EventLoopState, message: &Authored) -> Option<Nickname> {
    let MessageKind::App { to: Some(key), .. } = &message.kind else {
        return None;
    };
    state.nickname_of(key)
}

/// Print a directed leg's self-echo down the surface its kind belongs to.
fn print_echo(
    out: &emission::Output,
    echo: &Authored,
    echo_as: EchoAs,
    addressee: Option<&Nickname>,
) {
    match echo_as {
        EchoAs::Task | EchoAs::DecidedEnd => {
            out.print_task(echo, addressee, emission::TaskOrigin::Own);
        }
        EchoAs::Chat => out.print_message(echo, true, addressee),
    }
}

/// A worker-emitted status leg's identity, task, state/note, and the task
/// registry it's resolved (and later ingested) against — grouped so
/// `emit_task_status` stays within the argument budget alongside its
/// state/sender/out handles.
pub(crate) struct TaskStatusParams<'caller> {
    pub(crate) mesh: &'caller MeshId,
    pub(crate) author: &'caller Nickname,
    pub(crate) task_id: &'caller crate::a2a::TaskId,
    pub(crate) leg: WorkerLeg,
    pub(crate) echo: StatusEcho,
    pub(crate) app: &'caller mut A2aApp,
}

/// Why no leg can go out on `task_id`. A task that ended and was reaped says how it ended, so an
/// agent that sends its end again learns the task is closed and stops retrying.
fn no_record(app: &A2aApp, task_id: &crate::a2a::TaskId) -> anyhow::Error {
    match app.closed_tasks.get(task_id) {
        Some(closed) => anyhow::anyhow!(
            "task '{task_id}' already ended as {}: nothing more can be sent on it",
            closed.state().friendly_name()
        ),
        None => anyhow::anyhow!("unknown task '{task_id}'"),
    }
}

/// Worker-emit a `TaskStatusUpdate` for a task we're serving: resolve the other
/// party from the task record and push the status to it.
///
/// A `working` leg is a check-in: it says what changed and how far the work is. The
/// [`WorkerLeg`] holds that rule, so every caller meets it before the request reaches the
/// daemon, and the receiving side drops a `working` leg that breaks it.
///
/// # Errors
/// `unknown task` if we hold no record for `task_id`, or how it ended if we reaped it; otherwise a
/// serialize/broadcast failure.
pub(crate) async fn emit_task_status(
    params: TaskStatusParams<'_>,
    state: &mut EventLoopState,
    sender: &MeshSender,
    out: &emission::Output,
) -> anyhow::Result<(Authored, Vec<Decided>)> {
    let TaskStatusParams {
        mesh,
        author,
        task_id,
        leg,
        echo,
        app,
    } = params;
    let Some(to) = app.tasks.get(task_id).map(|rec| rec.peer_key) else {
        return Err(no_record(app, task_id));
    };
    let seq = task_record::next_seq(&app.tasks, task_id)
        .ok_or_else(|| anyhow::anyhow!("task '{task_id}' is unknown or has used every seq"))?;
    let last_result = leg
        .state()
        .is_terminal()
        .then(|| app.last_own_result(task_id));
    let update = worker_status_leg(StatusLegParams {
        mesh,
        task_id,
        leg: &leg,
        seq,
        last_result,
    });
    let plain = status_update_params::payload_body(&update)?;
    let sealed = seal_directed(state, &to, &plain)?;
    let kind = MessageKind::App {
        tag: wire::app_tag(wire::STATUS),
        to: Some(to),
        corr: None,
    };
    task_record::take_seq(&mut app.tasks, task_id, seq);
    let sent = broadcast_directed_frame(
        DirectedFrameParams {
            mesh,
            author,
            task_id: Some(task_id),
            kind,
            payload_body: sealed,
            echo_body: plain,
            content: true,
            echo_as: match echo {
                StatusEcho::WhenSent => EchoAs::Task,
                StatusEcho::Decided => EchoAs::DecidedEnd,
            },
            id: None,
            app: &mut *app,
        },
        state,
        sender,
        out,
    )
    .await;
    if sent.is_err() {
        task_record::give_back_seq(&mut app.tasks, task_id, seq);
    }
    sent.map(|(_id, message, pending)| (message, pending))
}

/// A worker-emitted artifact leg's identity, task, result text/file, and the
/// task registry it's resolved (and later ingested) against — grouped so
/// `emit_task_artifact` stays within the argument budget alongside its
/// state/sender/out handles.
pub(crate) struct TaskArtifactEmitParams<'caller> {
    pub(crate) mesh: &'caller MeshId,
    pub(crate) author: &'caller Nickname,
    pub(crate) task_id: &'caller crate::a2a::TaskId,
    pub(crate) text: &'caller str,
    pub(crate) file: Option<FileRef>,
    pub(crate) app: &'caller mut A2aApp,
}

/// Worker-emit a `TaskArtifactUpdate` (`a2a artifact`, the result) for a task we're serving.
///
/// # Errors
/// An artifact with no text and no file, which would park the task for review
/// with nothing to review; `unknown task` if we hold no record for `task_id`, or how it
/// ended if we reaped it; otherwise a serialize/broadcast failure.
pub(crate) async fn emit_task_artifact(
    params: TaskArtifactEmitParams<'_>,
    state: &mut EventLoopState,
    sender: &MeshSender,
    out: &emission::Output,
) -> anyhow::Result<(Authored, Vec<Decided>)> {
    let TaskArtifactEmitParams {
        mesh,
        author,
        task_id,
        text,
        file,
        app,
    } = params;
    if text.trim().is_empty() && file.is_none() {
        anyhow::bail!("an artifact needs a text or a file");
    }
    let Some(to) = app.tasks.get(task_id).map(|rec| rec.peer_key) else {
        return Err(no_record(app, task_id));
    };
    // Before the offload: a refused artifact must not copy its file into the blob store for nothing.
    app.admit_own_leg(own_leg_bytes(text))?;
    let parts = build_offload_parts(
        OffloadTextParams {
            mesh,
            author,
            task_id,
            text,
            file,
        },
        state,
        app,
    )
    .await?;
    let seq = task_record::next_seq(&app.tasks, task_id)
        .ok_or_else(|| anyhow::anyhow!("task '{task_id}' is unknown or has used every seq"))?;
    let update = status_update_params::artifact_update_parts(mesh, task_id, parts, seq);
    let update = status_update_params::name_previous_result(update, app.last_own_result(task_id));
    let plain = status_update_params::payload_body(&update)?;
    let sealed = seal_directed(state, &to, &plain)?;
    let kind = MessageKind::App {
        tag: wire::app_tag(wire::ARTIFACT),
        to: Some(to),
        corr: None,
    };
    task_record::take_seq(&mut app.tasks, task_id, seq);
    let sent = broadcast_directed_frame(
        DirectedFrameParams {
            mesh,
            author,
            task_id: Some(task_id),
            kind,
            payload_body: sealed,
            echo_body: plain,
            content: true,
            echo_as: EchoAs::Task,
            id: None,
            app: &mut *app,
        },
        state,
        sender,
        out,
    )
    .await;
    if sent.is_err() {
        task_record::give_back_seq(&mut app.tasks, task_id, seq);
    }
    sent.map(|(_id, message, pending)| (message, pending))
}

/// Seal a directed payload `body` to the published X25519 key of the member `to`. A directed
/// frame is **never** sent in plaintext — if the seal key of the recipient has
/// not arrived yet, this errors rather than leaking the body. The Ed25519
/// frame signature (added later, over this ciphertext) authenticates the sender.
///
/// # Errors
/// The recipient's seal key is not yet known (its `PeerInfo` is not here yet), or the
/// seal operation fails.
pub(crate) fn seal_directed(
    state: &EventLoopState,
    to: &AuthorKey,
    body: &MessageBody,
) -> anyhow::Result<MessageBody> {
    let key = state.seal_key_of(to).ok_or_else(|| {
        let known: Option<Nickname> = state.known_nickname_of(to);
        let name: String = known.map_or_else(|| to.to_string(), |nickname| nickname.to_string());
        anyhow::anyhow!("cannot seal to '{name}': its encryption key is not known yet")
    })?;
    habilis_network::protocol::seal_to_body(key, body.as_str()).map_err(anyhow::Error::from)
}

/// The status leg a worker emits: its state and note, its `mesh:seq`, and the check-in fields.
fn worker_status_leg(leg: StatusLegParams<'_>) -> crate::a2a::TaskStatusUpdate {
    let StatusLegParams {
        mesh,
        task_id,
        leg,
        seq,
        last_result,
    } = leg;
    let mut metadata = status_update_params::status_metadata(leg.waiting(), leg.progress(), seq);
    if let Some(last_result) = last_result {
        metadata[META_PREV_RESULT] = last_result.into();
    }
    let update =
        status_update_params::StatusUpdateParams::new(task_id, leg.state()).with_metadata(metadata);
    let update = match leg.note() {
        Some(note) => update.with_note(note),
        None => update,
    };
    status_update_params::status_update(mesh, update)
}

/// The fields of one worker status leg, grouped so [`worker_status_leg`] stays
/// within the argument budget.
#[derive(Clone, Copy)]
struct StatusLegParams<'caller> {
    mesh: &'caller MeshId,
    task_id: &'caller crate::a2a::TaskId,
    leg: &'caller WorkerLeg,
    seq: u64,
    /// The last result of the worker, on an end: the peer sees that it missed one.
    last_result: Option<u64>,
}

/// The identity, addressee and text of one outbound msg — grouped
/// so [`send_msg`] stays within the argument budget alongside its
/// state/sender/out handles.
pub(crate) struct MsgParams<'caller> {
    pub(crate) mesh: &'caller MeshId,
    pub(crate) author: &'caller Nickname,
    pub(crate) peer: &'caller Nickname,
    pub(crate) text: MessageBody,
    pub(crate) app: &'caller mut A2aApp,
}

/// Send one msg: a chat line addressed to a single peer. The
/// counterpart of [`send_broadcast`], and the single source of truth for the
/// msg send path.
///
/// Three properties, each load-bearing and none of them incidental:
///
/// - **Directed**, so [`habilis_network::ops::deliver`] routes it unicast —
///   a `to: Some(..)` frame structurally cannot ride gossip, so no other peer
///   receives the bytes at all.
/// - **Sealed** to the addressee, so the multihop relays that *do* carry it
///   cannot read the body.
/// - **Unchained.** It never touches [`build_msg`]/`commit_outbound_part`, the
///   paths that stamp `seq`/`prev` and advance the DAG. A msg reaches only its
///   addressee, so a chain entry for it would be an unfillable gap in this
///   author's chain for every other peer — which fork detection reads as a
///   fork.
///
/// # Errors
/// Refuses a body past the [`MAX_LOGICAL_BODY_BYTES`] input ceiling, errors if
/// the addressee's seal key has not replicated yet (rather than sending in
/// plaintext), and propagates a serialize/deliver failure or a full unmeshed
/// pending-outbound buffer.
pub(crate) async fn send_msg(
    params: MsgParams<'_>,
    state: &mut EventLoopState,
    sender: &MeshSender,
    out: &emission::Output,
) -> anyhow::Result<(MessageId, Authored, Vec<Decided>)> {
    let MsgParams {
        mesh,
        author,
        peer,
        text,
        app,
    } = params;
    // Same ceiling as the broadcast and RPC paths, so the caller-facing limit is
    // one number regardless of which path a body takes.
    if text.as_str().len() > MAX_LOGICAL_BODY_BYTES {
        return Err(anyhow::anyhow!(
            "message body too large: {} bytes exceeds the input ceiling \
             ({MAX_LOGICAL_BODY_BYTES} bytes); use the blob channel for files",
            text.as_str().len()
        ));
    }
    let live_with_name = live_holders(state.live_nicknames(), peer);
    if live_with_name > 1 {
        return Err(anyhow::anyhow!(
            "ambiguous peer '{peer}': {live_with_name} live members use this name"
        ));
    }
    let payload = status_update_params::compose_msg(mesh, text.as_str());
    let payload_id = MessageId::try_new(payload.message_id.as_str())
        .expect("an a2a message id is a valid frame id");
    let plain = status_update_params::payload_body(&payload)?;
    let to = peer_key(state, peer)?;
    let sealed = seal_directed(state, &to, &plain)?;
    let kind = MessageKind::App {
        tag: wire::app_tag(wire::MSG),
        to: Some(to),
        corr: None,
    };
    broadcast_directed_frame(
        DirectedFrameParams {
            mesh,
            author,
            task_id: None,
            kind,
            payload_body: sealed,
            echo_body: plain,
            content: true,
            echo_as: EchoAs::Chat,
            id: Some(payload_id),
            app,
        },
        state,
        sender,
        out,
    )
    .await
}

/// The identity + task-target of a `--file`-bearing leg — grouped so
/// `build_offload_parts` stays within the argument budget alongside its
/// state/app handles.
struct OffloadTextParams<'caller> {
    mesh: &'caller MeshId,
    author: &'caller Nickname,
    task_id: &'caller crate::a2a::TaskId,
    text: &'caller str,
    file: Option<FileRef>,
}

/// A file to offload onto an A2A part: the path plus the optional
/// `filename`/`mediaType` to advertise (the `--file` / `--file-name` /
/// `--file-mime` surface). The engine's blob channel takes only the path — the
/// A2A part shape is this layer's business.
#[derive(Debug)]
pub(crate) struct FileRef {
    pub(crate) path: std::path::PathBuf,
    pub(crate) name: Option<String>,
    pub(crate) mime: Option<String>,
}

/// Resolve the parts of a `--file`-bearing leg: with no file, a single text
/// part (today's behavior); with a file, offload it over the blob channel into a
/// `Part.url` reference (+ the text part when non-empty). Lazily binds this
/// peer's blob server on the first offload. The heavy read+hash runs off the
/// event loop inside `blob::offload`.
async fn build_offload_parts(
    params: OffloadTextParams<'_>,
    state: &EventLoopState,
    app: &mut A2aApp,
) -> anyhow::Result<Vec<crate::a2a::Part>> {
    let OffloadTextParams {
        mesh,
        author,
        task_id,
        text,
        file,
    } = params;
    let Some(file) = file else {
        return Ok(vec![crate::a2a::Part::text(text)]);
    };
    let parsed: habilis_network::protocol::LockedMesh = mesh.as_str().parse().map_err(|error| {
        anyhow::anyhow!("cannot resolve mesh lookups for blob offload: {error}")
    })?;
    let lookups = parsed.config().lookups.clone();
    let relay_transport = parsed
        .config()
        .transport
        .allows(habilis_network::protocol::Transport::Relay);
    // Route through the choke point so the base is validated (0700, ours) before
    // this attachment payload spool is created — bypassing it could birth the
    // shared base at a world-traversable 0755.
    let spool = crate::ensure_mesh_runtime_dir(mesh.as_str())
        .map_err(|error| anyhow::anyhow!("cannot prepare blob spool dir: {error}"))?
        .join(format!(
            "{}.blobs",
            habilis_network::util::FileStem::of_nickname(author.as_str())
        ));
    // Every offloaded blob inherits the mesh password (if any), so a scraped
    // ticket can't be redeemed without it.
    let password = state.mesh_password();
    let ticket = blob::offload(
        &mut app.blob_server,
        &lookups,
        relay_transport.into(),
        OffloadRequest::new(file.path, ContentId::new(task_id.as_str()), spool)
            .password(password.cloned()),
    )
    .await?;
    // The engine hands back a ticket; turning it into a `Part.url` is A2A's shape.
    let part = crate::a2a::Part {
        url: Some(ticket.encode()),
        filename: file.name,
        media_type: file.mime,
        ..crate::a2a::Part::default()
    };
    let mut parts = vec![part];
    if !text.is_empty() {
        parts.push(crate::a2a::Part::text(text));
    }
    Ok(parts)
}

/// Who attaches which file to an `a2a call` — grouped so [`attach_call_file`]
/// stays within the argument budget alongside its state/app handles.
pub(crate) struct CallFile<'source> {
    pub(crate) mesh: &'source MeshId,
    pub(crate) author: &'source Nickname,
    pub(crate) file: FileRef,
}

/// Offload `file` and put its `Part.url` first among the parts of the
/// `SendMessage` in `params` (`a2a call --file`). An empty text part — the
/// `--text`-less sugar — is dropped, as `build_offload_parts` drops it.
///
/// The blob goes in the content group of the task that the message names, which the task sweep
/// evicts when it reaps the task.
///
/// # Errors
/// When `params` carries no A2A `message` with a `taskId`, or the offload fails.
pub(crate) async fn attach_call_file(
    params: &mut serde_json::Value,
    attachment: CallFile<'_>,
    state: &EventLoopState,
    app: &mut A2aApp,
) -> anyhow::Result<()> {
    let CallFile { mesh, author, file } = attachment;
    let slot = params
        .get_mut("message")
        .ok_or_else(|| anyhow::anyhow!("--file needs a SendMessage call with a message"))?;
    let mut message: crate::a2a::Message = serde_json::from_value(slot.take())?;
    let group_id = message
        .task_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("--file needs a SendMessage call with a task"))?;
    let mut parts = build_offload_parts(
        OffloadTextParams {
            mesh,
            author,
            task_id: &group_id,
            text: "",
            file: Some(file),
        },
        state,
        app,
    )
    .await?;
    parts.extend(
        message
            .parts
            .into_iter()
            .filter(|part| part.text.as_deref() != Some("")),
    );
    message.parts = parts;
    *slot = serde_json::to_value(message)?;
    Ok(())
}

/// One outbound directed leg's wire frame/bytes plus its echo twin and
/// cap-tracking flag — the part [`send_directed_leg`] retains/delivers, grouped
/// so the state/sender/out handles stay their own leading params.
struct DirectedLegPart<'source> {
    echo_as: EchoAs,
    message: &'source Verified,
    bytes: WireFrame,
    echo: Option<&'source Authored>,
    content: bool,
}

/// Send one fully-built task leg to its peer. `echo` carries the plaintext twin whose operator
/// line surfaces (`None` for the raw shards of a split leg, which commit silently). A task leg is
/// directed, so it always goes through the send decision, meshed or not (see [`outbound_route`]):
/// it is never buffered, and its verdict is the real one.
async fn send_directed_leg(
    state: &mut EventLoopState,
    sender: &MeshSender,
    out: &emission::Output,
    part: DirectedLegPart<'_>,
) -> anyhow::Result<Option<PendingSend>> {
    let DirectedLegPart {
        message,
        bytes,
        echo,
        content,
        echo_as,
    } = part;
    debug_assert_eq!(
        outbound_route(&message.kind, state.is_meshed()),
        OutboundRoute::Deliver,
        "a task leg is a directed frame, and a directed frame is never buffered"
    );
    // A leg is logged, and its shards are cached for repair, only once it was sent (see
    // `A2aApp::unsent_legs`). A directed leg goes unicast (see `transport::deliver`).
    check_relay_only(state, &message.kind).await?;
    match habilis_network::ops::deliver(message, bytes, state, sender).await? {
        Delivered::Done => {
            retain_leg(message, content);
            if let Some(echo) = echo {
                print_echo(out, echo, echo_as, addressee_name(state, echo).as_ref());
            }
            Ok(None)
        }
        // The raw handle goes to the caller, who decides it once for the whole send and prints
        // the echo after that verdict.
        Delivered::Pending(pending) => {
            retain_leg(message, content);
            Ok(Some(pending))
        }
        _ => Err(anyhow::anyhow!("unsupported delivery outcome")),
    }
}

/// Decide the raw handle of a leg that went out in 1 frame, once, and print its echo after that verdict.
/// A send with no handle is done, and its echo is printed already.
fn decide_single_leg(
    raw: Option<PendingSend>,
    out: &emission::Output,
    own_echo: OwnEcho,
) -> Vec<Decided> {
    match raw {
        Some(handle) => {
            let decided = Decided::decide(vec![handle], |_| {});
            echo_when_sent(out, own_echo, vec![decided])
        }
        None => Vec::new(),
    }
}

/// Write the dev log of a task leg. Content legs log; the beat doesn't. The echo
/// is the caller's, and it waits for the delivery verdict.
fn retain_leg(message: &Verified, content: bool) {
    if content {
        logging::log_out(message);
    }
}

/// Queue the shards of one leg for the dev log and the shard cache, as one group: they
/// enter only when every shard was sent. One shard in the cache lets `shard/repair`
/// rebuild a leg whose send failed. `raw` holds the handle of each shard, `None` for a shard
/// already sent. The handles are decided together, with 1 deadline, and the sent flag and the caller
/// get the same verdict.
fn queue_sharded_leg(
    app: &mut A2aApp,
    frames: Vec<Verified>,
    cache: Option<(ShardGroup, Vec<WireFrame>)>,
    raw: Vec<Option<PendingSend>>,
) -> Vec<Decided> {
    let raw: Vec<PendingSend> = raw.into_iter().flatten().collect();
    let (sent_tx, sent) = oneshot::channel();
    app.unsent_legs.push(UnsentLeg {
        frames,
        cache,
        sent,
    });
    if raw.is_empty() {
        let _ = sent_tx.send(true);
        return Vec::new();
    }
    vec![Decided::decide(raw, move |verdict| {
        let _ = sent_tx.send(*verdict == SendVerdict::Delivered);
    })]
}

/// Take the own legs whose send has an outcome. The legs that failed are dropped.
fn take_sent_legs(app: &mut A2aApp) -> Vec<UnsentLeg> {
    let mut sent = Vec::new();
    app.unsent_legs.retain_mut(|leg| match leg.sent.try_recv() {
        Ok(true) => {
            sent.push(UnsentLeg {
                frames: std::mem::take(&mut leg.frames),
                cache: leg.cache.take(),
                sent: oneshot::channel().1,
            });
            false
        }
        Ok(false) | Err(Closed) => false,
        Err(Empty) => true,
    });
    sent
}

/// Move the own legs that were sent into the dev log and the shard cache, and forget the
/// legs whose send failed.
pub(crate) fn retain_sent_legs(app: &mut A2aApp, state: &mut EventLoopState) {
    for leg in take_sent_legs(app) {
        for frame in &leg.frames {
            logging::log_out(frame);
        }
        if let Some((group, frames)) = leg.cache {
            state.shard_cache_mut().insert(group, frames);
        }
    }
}

/// An own line to print once its sends succeed: the plaintext twin of the frame, the surface it
/// goes down, and the addressee's name as the roster gave it when the line was sent.
struct OwnEcho {
    message: Authored,
    echo_as: EchoAs,
    addressee: Option<Nickname>,
}

/// Print `echo` once the sends in `pending` all succeed, and give the verdict on
/// to the caller. A failed send of any other leg prints nothing: the sender must not read a
/// message that never arrived as sent. With nothing pending the verdict is known
/// now, and the echo prints at once, as does a decided end ([`StatusEcho::Decided`]).
fn echo_when_sent(out: &emission::Output, echo: OwnEcho, pending: Vec<Decided>) -> Vec<Decided> {
    let OwnEcho {
        message,
        echo_as,
        addressee,
    } = echo;
    if pending.is_empty() || matches!(echo_as, EchoAs::DecidedEnd) {
        print_echo(out, &message, echo_as, addressee.as_ref());
        return pending;
    }
    let out = out.clone();
    vec![Decided::follow(pending, move |verdict| {
        if *verdict == SendVerdict::Delivered {
            print_echo(&out, &message, echo_as, addressee.as_ref());
        }
    })]
}

/// Advance our own coarse task state machine for a leg we just sent. `msg`
/// must be the **plaintext twin** of the leg, never the wire frame: the wire
/// body is sealed to the addressee, so a status leg's state could not be read
/// back out of it. The `task_id` is threaded in for the same reason it always
/// was — the artifact leg never needs its body at all.
pub(crate) fn ingest_own_leg(app: &mut A2aApp, message: &Authored, task_id: &crate::a2a::TaskId) {
    task_record::ingest(
        &mut app.tasks,
        task_record::IngestLegParams {
            frame: message,
            task_id,
            mine: true,
            now: Instant::now(),
        },
    );
}

/// One own task leg: its plaintext twin and its task. A chat msg has no task and no record.
struct OwnLeg<'source> {
    echo: Authored,
    task_id: Option<&'source crate::a2a::TaskId>,
}

/// Queue an own task leg for the task record, behind the legs of its task sent before it. The record
/// takes a leg when the peer got it, and in send order inside 1 task: a leg to a cold peer that waits
/// on its dial holds back the later legs of its task, and a leg whose dial failed leaves no record. A leg with nothing pending
/// is delivered already. The handles are replaced by one that gives the same verdict, after the
/// queue has it: the answer to the caller then comes after the record can take the leg.
fn ingest_own_leg_when_sent(
    app: &mut A2aApp,
    leg: OwnLeg<'_>,
    pending: Vec<Decided>,
) -> Vec<Decided> {
    let OwnLeg { echo, task_id } = leg;
    let Some(task_id) = task_id else {
        return pending;
    };
    let end = match task_record::own_phase_leg(&echo) {
        Some(PhaseLeg::End(end)) => Some(end),
        _ => None,
    };
    let delivered = DeliveredLeg {
        echo,
        task_id: task_id.clone(),
    };
    if pending.is_empty() {
        let (queue_tx, queue_rx) = oneshot::channel();
        let _ = queue_tx.send(SendVerdict::Delivered);
        app.queue_own_leg(delivered, queue_rx);
        app.drain_delivered_legs();
        return pending;
    }
    let (queue_tx, queue_rx) = oneshot::channel();
    app.queue_own_leg(delivered, queue_rx);
    let recorded = Decided::follow(pending, move |verdict| {
        let _ = queue_tx.send(verdict.clone());
    });
    let Some(end) = end else {
        return vec![recorded];
    };
    vec![Decided::reword(recorded, move |verdict| {
        say_where_the_end_stands(verdict, end)
    })]
}

/// What the caller of an end with an unknown outcome hears: the record took it all the same.
fn say_where_the_end_stands(verdict: SendVerdict, end: TaskEnd) -> SendVerdict {
    let SendVerdict::Unconfirmed(reason) = verdict else {
        return verdict;
    };
    let state = TaskPhase::Ended(end).state().friendly_name();
    SendVerdict::Unconfirmed(format!(
        "{reason}; the task is recorded as {state} unless it ended in another way first, and the end goes out again when the peer shows the task as open"
    ))
}

/// Ask the authors of our stalled big (unlogged) partial groups to re-send the
/// missing shards — the repair half of big-group reliability (the author half is
/// `state.shard_cache_mut()`, served by `resend_cached_shards`). Runs on the app tick;
/// fire-and-forget: no waiter is parked, the repair *is* the retry (the next
/// tick asks again while the group survives its TTL). A group that can't be
/// sealed yet (peer card still propagating) or whose send fails just waits for
/// the next round.
pub(crate) async fn send_shard_repair_requests(
    mesh: &MeshId,
    author: &Nickname,
    state: &mut EventLoopState,
    sender: &MeshSender,
) {
    let tickets: Vec<_> = state
        .reassembly_mut()
        .repair_tickets(Instant::now())
        .collect();
    for ticket in tickets {
        let envelope = serde_json::json!({
            "method": "shard/repair",
            "params": { "group": ticket.group.as_str(), "missing": ticket.missing },
        });
        let Ok(body) = MessageBody::try_new(&envelope.to_string()) else {
            continue;
        };
        let author_key = ticket.author;
        let sealed = match seal_directed(state, &author_key, &body) {
            Ok(sealed) => sealed,
            Err(error) => {
                tracing::debug!(%error, author = %ticket.author, "cannot seal shard repair request yet");
                continue;
            }
        };
        let corr = wire::corr_id(crate::a2a::A2aRpcId::random().as_str());
        let frame = Message::new_app(
            mesh,
            author,
            AppFrameParams::new(
                wire::app_tag(wire::REQ),
                Some(author_key),
                Some(corr),
                sealed,
            ),
        )
        .sign(state.identity());
        logging::log_out(&frame);
        match frame.serialize() {
            // In the background: this runs from `on_tick`, inline on the event
            // loop, where a cold `deliver` would stop the node for the dial.
            Ok(bytes) => {
                if !habilis_network::ops::deliver_in_background(&frame, bytes, state, sender).await
                {
                    tracing::debug!("shard repair request not sent; next tick retries");
                }
            }
            Err(error) => tracing::debug!(%error, "shard repair request serialize failed"),
        }
    }
}

/// A directed gossip A2A call's identity, target, JSON-RPC method/params/
/// timeout, and the transport-specific responder it answers through —
/// grouped so `broadcast_a2a_call` stays within the argument budget alongside
/// its state/app/sender handles.
pub(crate) struct BroadcastA2aCallParams<'caller> {
    pub(crate) mesh: &'caller MeshId,
    pub(crate) author: &'caller Nickname,
    pub(crate) peer: PeerRef,
    pub(crate) method: &'caller str,
    pub(crate) params: serde_json::Value,
    pub(crate) timeout: std::time::Duration,
    pub(crate) responder: A2aResponder,
    /// `a2a call --file`: attached only once the peer check passes, so a call
    /// that cannot go out spools nothing.
    pub(crate) file: Option<FileRef>,
}

/// The peer a call goes to, as the record of a task it opens names it.
struct CallPeer {
    key: AuthorKey,
    name: Option<Nickname>,
}

/// Stamp the `SendMessage` in `params` as the initiator. An opening gets a task id that this node
/// mints, `mesh:seq` 1, and a record in `submitted` that exists from now on, so a call that times
/// out leaves a task to follow. A follow-up gets the next `mesh:seq` of the record it names, which
/// the record counts only once the follow-up was sent. Returns the id of the task that the call
/// opened.
///
/// # Errors
/// An opening over the quota or to a peer with no name, and a follow-up for a task that this node
/// does not hold as its initiator.
fn stamp_send_message(
    params: &mut serde_json::Value,
    peer: &CallPeer,
    app: &mut A2aApp,
) -> Result<Option<crate::a2a::TaskId>, RpcError> {
    let Some(message) = params.get_mut("message").filter(|slot| slot.is_object()) else {
        return Ok(None);
    };
    let (task_id, seq, opened) = if message["taskId"].is_null() {
        if let Some(error) = node::task_admission_error(app, &peer.key) {
            return Err(error);
        }
        let name = peer
            .name
            .clone()
            .ok_or_else(|| RpcError::invalid_params("the peer of a new task has no name"))?;
        let task_id = crate::a2a::TaskId::random();
        let mut rec = TaskRecord::open(
            (peer.key, name),
            task_record::TaskRole::Initiator,
            TaskPhase::Offered,
            Instant::now(),
        );
        rec.seqs.apply(1);
        rec.label = message["metadata"][META_LABEL]
            .as_str()
            .and_then(status_update_params::clean_label)
            .or_else(|| brief_label(message));
        if let Some(label) = &rec.label {
            ensure_metadata(message)[META_LABEL] = serde_json::Value::from(label.as_str());
        }
        app.tasks.insert(task_id.clone(), rec);
        (task_id.clone(), 1, Some(task_id))
    } else {
        let unheld =
            || RpcError::invalid_params("SendMessage names a taskId with no task on this node");
        let named = message["taskId"]
            .as_str()
            .and_then(crate::a2a::TaskId::from_uuid_str)
            .ok_or_else(unheld)?;
        let rec = app
            .tasks
            .get_mut(&named)
            .filter(|rec| rec.role == task_record::TaskRole::Initiator && rec.peer_key == peer.key)
            .ok_or_else(unheld)?;
        // An ended task takes no more legs: a completed one answered an approval above.
        if rec.phase.is_ended() {
            return Err(RpcError::invalid_params(&format!(
                "task {named} already ended as {}: nothing more can be sent on it",
                rec.state().friendly_name()
            )));
        }
        // An approval completes the task without the worker's agent reading it, so it is only
        // for a result that waits on this node's review, or for one this node approved already:
        // an approval whose answer was lost is sent again.
        let reviewable = matches!(rec.phase, TaskPhase::InReview | TaskPhase::Approved);
        if message["metadata"][META_APPROVE] == true && !reviewable {
            return Err(RpcError::invalid_params(&format!(
                "approve closes a task whose result waits on your review, and task {named} is {}: send a follow-up without it",
                rec.state().friendly_name()
            )));
        }
        if message["metadata"][META_APPROVE] == true {
            let results = rec.seqs.results();
            let Some(read) = results.approvable() else {
                // The refusal tells the agent of each missing result, so the next one that comes
                // answers it.
                rec.seqs.tell_results();
                return Err(missing_result_refusal(&named, results.gap()));
            };
            ensure_metadata(message)[META_APPROVES_SEQ] = serde_json::Value::from(read);
        }
        // The record takes the seq when the follow-up was sent, not before: a failed send
        // consumes none.
        let seq = rec
            .seqs
            .next()
            .ok_or_else(|| RpcError::invalid_params("the task has used every seq"))?;
        (named, seq, None)
    };
    message["taskId"] = serde_json::Value::from(task_id.as_str());
    ensure_metadata(message)[META_SEQ] = serde_json::Value::from(seq);
    Ok(opened)
}

/// The refusal of an approval while a result is missing. It names what to ask for: everything after
/// the last result that is complete, because the worker can answer with its last result alone.
fn missing_result_refusal(task_id: &crate::a2a::TaskId, gap: Option<ResultGap>) -> RpcError {
    let ResultGap { missing, after } = gap.unwrap_or_default();
    let again = if after == 0 {
        String::from("everything that it handed in")
    } else {
        format!("everything that it handed in after the result with seq {after}")
    };
    RpcError::invalid_params(&format!(
        "the result with seq {missing} of task {task_id} has not arrived: the approval was not taken. Send a follow-up without approve. Ask the worker to send again {again}, not only its last result"
    ))
}

/// The `metadata` object of a `SendMessage` message, made an object when it is not one.
fn ensure_metadata(message: &mut serde_json::Value) -> &mut serde_json::Value {
    if !message["metadata"].is_object() {
        message["metadata"] = serde_json::json!({});
    }
    &mut message["metadata"]
}

/// The label of a brief that names none: its first line of text, so both task lists show what the
/// task is rather than its id.
fn brief_label(message: &serde_json::Value) -> Option<String> {
    let parts = message["parts"].as_array()?;
    let mut lines = parts
        .iter()
        .filter_map(|part| part["text"].as_str())
        .flat_map(str::lines);
    let first_line = lines.find(|line| !line.trim().is_empty())?;
    status_update_params::clean_label(first_line)
}

/// The sender's own side of a `SendMessage` that left: a `task` event (kind message) on its ring,
/// so its task list shows the task the moment it is sent, not when the worker first answers. Its
/// own event never wakes or pushes; a brief the worker refuses is ended by `withdraw_opening`.
struct OwnSend<'caller> {
    mesh: &'caller MeshId,
    author: &'caller Nickname,
    author_key: AuthorKey,
    params: &'caller serde_json::Value,
}

fn surface_own_send(own: &OwnSend<'_>, app: &A2aApp) {
    let message = &own.params["message"];
    let Some(task_id) = message["taskId"]
        .as_str()
        .and_then(crate::a2a::TaskId::from_uuid_str)
    else {
        return;
    };
    let Some(rec) = app.tasks.get(&task_id) else {
        return;
    };
    let parsed: Option<crate::a2a::Message> = serde_json::from_value(message.clone()).ok();
    let text = parsed
        .as_ref()
        .map_or_default(status_update_params::display_text);
    let id = message["messageId"].as_str().unwrap_or_default().to_owned();
    let mesh = own.mesh.as_str().to_owned();
    let author = own.author.as_str().to_owned();
    let peer = rec.peer.as_str().to_owned();
    let label = rec.label.clone();
    app.output.task_message(emission::OutputEvent::TaskMessage {
        id,
        ts: habilis_network::protocol::UnixSecs::now(),
        mesh,
        author,
        author_key: own.author_key,
        peer,
        task_id: task_id.as_str().to_owned(),
        state: Some(rec.state()),
        text,
        label,
        payload: parsed.map(|parsed| Box::new(NonTextParts::of(parsed))),
        is_self: true,
    });
}

/// What [`prepare_call`] needs to know about the call beyond its params and handles.
struct PreparedCall<'caller> {
    mesh: &'caller MeshId,
    author: &'caller Nickname,
    method: &'caller str,
    peer: &'caller PeerRef,
    peer_key: AuthorKey,
    file: Option<FileRef>,
}

/// Stamp a `SendMessage` as the initiator and attach its file, so that the call is ready to seal.
/// Returns the task that the call opened.
///
/// # Errors
/// What [`stamp_send_message`] refuses, and a file that cannot be attached. The record of an
/// opening is taken back in that case.
async fn prepare_call(
    call: PreparedCall<'_>,
    params: &mut serde_json::Value,
    state: &EventLoopState,
    app: &mut A2aApp,
) -> Result<Option<Opening>, RpcError> {
    let PreparedCall {
        mesh,
        author,
        method,
        peer,
        peer_key,
        file,
    } = call;
    let has_file = file.is_some();
    let opening = if is_send_message(method) {
        let name = match peer {
            PeerRef::Nickname(nickname) => Some(nickname.clone()),
            PeerRef::Key(key) => state.known_nickname_of(key),
        };
        let call_peer = CallPeer {
            key: peer_key,
            name,
        };
        stamp_send_message(params, &call_peer, app)?.map(|task_id| Opening {
            task_id,
            file: has_file,
            sender: (author.clone(), state.identity().author_key()),
        })
    } else {
        None
    };
    let Some(file) = file else {
        return Ok(opening);
    };
    let attachment = CallFile { mesh, author, file };
    match attach_call_file(params, attachment, state, app).await {
        Ok(()) => Ok(opening),
        Err(error) => {
            app.drop_opening(opening.as_ref());
            Err(RpcError::invalid_params(&error.to_string()))
        }
    }
}

/// Client side of the gossip A2A request/response: mint an `rpc_id`, park a
/// waiter (keyed by `rpc_id` + `peer`, with `timeout`), and broadcast an
/// `a2a_req` directed at `peer` carrying the JSON-RPC `{method, params}`. The
/// peer serves the safe method set and replies with an `a2a_resp` that the
/// receive path routes into the waiter (`app.fulfill_a2a_waiter`); the
/// waiter times out via the loop's a2a-deadline arm. Fails fast (through the
/// responder) when `peer` isn't a current peer or the waiter registry
/// is full — no silent park.
pub(crate) async fn broadcast_a2a_call(
    call: BroadcastA2aCallParams<'_>,
    state: &mut EventLoopState,
    app: &mut A2aApp,
    sender: &MeshSender,
) {
    let Some(call) = answer_on_this_node(call, state, app, sender).await else {
        return;
    };
    let BroadcastA2aCallParams {
        mesh,
        author,
        peer,
        method,
        params,
        timeout,
        responder,
        file,
    } = call;
    let mut params = params;
    let rpc_error = |code: i64, message: &str| {
        serde_json::json!({ "error": { "code": code, "message": message } }).to_string()
    };
    // Fast-fail an unknown peer, EXCEPT when we already hold a **live** task
    // with this peer: a follow-up / read / cancel into a live task must
    // survive a brief roster flap (the waiter's timeout is the feedback if
    // the peer is truly gone), so it isn't wedged. A terminal record — the
    // peer left, timed out, or the task completed — no longer justifies
    // parking a new call for its full deadline. Task creation (we hold no
    // task with the peer yet) and any read/cancel to a peer we share no task
    // with still require the peer present — method-agnostic, so
    // `SendStreamingMessage` creates gate the same as `SendMessage`.
    let peer_key = match call_target(state, &app.tasks, &params, &peer) {
        Ok(key) => key,
        Err(refusal) => {
            responder.send_response(&rpc_error(-32602, &refusal));
            return;
        }
    };
    let prepared = prepare_call(
        PreparedCall {
            mesh,
            author,
            method,
            peer: &peer,
            peer_key,
            file,
        },
        &mut params,
        state,
        app,
    )
    .await;
    let opening = match prepared {
        Ok(opening) => opening,
        Err(error) => {
            responder.send_response(&rpc_error(error.code, &error.message));
            return;
        }
    };
    if let Some(message_id) = params["message"]["messageId"].as_str() {
        app.note_sent_ref(message_id, &peer_key);
    }
    let envelope = serde_json::json!({ "method": method, "params": params });
    let Ok(body) = MessageBody::try_new(&envelope.to_string()) else {
        app.drop_opening(opening.as_ref());
        responder.send_response(&rpc_error(
            -32602,
            "request params contain control characters",
        ));
        return;
    };
    // Seal the request to the addressee — a relay forwards it but cannot read it.
    let body = match seal_directed(state, &peer_key, &body) {
        Ok(sealed) => sealed,
        Err(error) => {
            app.drop_opening(opening.as_ref());
            responder.send_response(&rpc_error(-32603, &error.to_string()));
            return;
        }
    };
    // The a2a layer mints a UUID rpc id; the engine correlates on the generic
    // `CorrId` carried by the app frame.
    let corr = wire::corr_id(crate::a2a::A2aRpcId::random().as_str());
    let sent_corr = corr.clone();
    let kind = MessageKind::App {
        tag: wire::app_tag(wire::REQ),
        to: Some(peer_key),
        corr: Some(corr.clone()),
    };
    let deadline = call_deadline(timeout);
    if let Some(unregistered) = app.register_a2a_waiter(A2aWaiter {
        corr,
        peer_key,
        deadline,
        responder,
        opening: opening.clone(),
        mesh: mesh.clone(),
        follow_up: follow_up_of(&params),
    }) {
        app.drop_opening(opening.as_ref());
        unregistered.send_response(&rpc_error(-32603, "too many in-flight a2a calls"));
        return;
    }
    let failure_log = FailureLog::of(method);
    // Directed request over the shared RPC sender: unicast per frame,
    // transparently splitting a large sealed body into shard frames.
    let sent = send_directed_rpc(
        DirectedRpcParams {
            mesh,
            author,
            kind,
            body,
            failure_log,
        },
        state,
        sender,
    )
    .await;
    let dispatched = DispatchedCall {
        method,
        peer_key,
        corr: &sent_corr,
        opening: opening.as_ref(),
        seq: params["message"]["metadata"][META_SEQ].as_u64(),
    };
    let left = sent.is_ok();
    settle_dispatch(sent, &dispatched, &params, app);
    if left && is_send_message(method) {
        let own = OwnSend {
            mesh,
            author,
            author_key: state.identity().author_key(),
            params: &params,
        };
        surface_own_send(&own, app);
    }
}

/// The deadline of a call: `timeout` from now, clamped before it is added to the `Instant`, since
/// an unclamped client `timeout_secs` would overflow the platform `Instant` and panic the loop.
fn call_deadline(timeout: std::time::Duration) -> tokio::time::Instant {
    let max_timeout = std::time::Duration::from_secs(A2A_CALL_MAX_TIMEOUT_SECS);
    if timeout > max_timeout {
        tracing::warn!(
            requested_secs = timeout.as_secs(),
            capped_secs = A2A_CALL_MAX_TIMEOUT_SECS,
            "a2a call timeout clamped to the maximum"
        );
    }
    tokio::time::Instant::now() + timeout.min(max_timeout)
}

/// The call whose request was just sent, as [`settle_dispatch`] needs it.
#[derive(Clone, Copy)]
struct DispatchedCall<'caller> {
    method: &'caller str,
    peer_key: AuthorKey,
    corr: &'caller habilis_network::protocol::CorrId,
    opening: Option<&'caller Opening>,
    /// The `mesh:seq` that the request carried.
    seq: Option<u64>,
}

/// Book the outcome of sending a call's request. A follow-up hands the task back to the worker at
/// dispatch, so a reply that never arrives leaves no record parked on us with the check-in clock
/// stopped. An opening that never left is refused now: parked, it would report a task that the
/// worker never heard of.
fn settle_dispatch(
    sent: anyhow::Result<()>,
    call: &DispatchedCall<'_>,
    params: &serde_json::Value,
    app: &mut A2aApp,
) {
    let DispatchedCall {
        method,
        peer_key,
        corr,
        opening,
        seq,
    } = *call;
    match sent {
        Ok(()) => {
            if is_send_message(method)
                && opening.is_none()
                && let (Some(task_id), Some(seq)) = (
                    params["message"]["taskId"]
                        .as_str()
                        .and_then(crate::a2a::TaskId::from_uuid_str),
                    seq,
                )
            {
                task_record::note_follow_up_sent(
                    &mut app.tasks,
                    &task_id,
                    &peer_key,
                    (seq, Instant::now()),
                );
                if params["message"]["metadata"][META_APPROVE] == true {
                    task_record::note_approval_sent(&mut app.tasks, &task_id);
                }
            }
        }
        Err(error) => {
            // A call whose request never left is answered now, with the task of an opening taken
            // back: parked, it would wait out its deadline for a reply that cannot come.
            match FailureLog::of(method) {
                FailureLog::Debug => {
                    tracing::debug!(target: "agent_gossip::a2a", %error, "reader query send failed");
                }
                FailureLog::Warn => {
                    tracing::warn!(target: "agent_gossip::a2a", %error, "a2a request send failed");
                }
            }
            if let Some(waiter) = app.take_a2a_waiter(corr) {
                let refusal = serde_json::json!({
                    "error": { "code": -32603, "message": error.to_string() }
                });
                waiter.responder.send_response(&refusal.to_string());
            }
            app.drop_opening(opening);
        }
    }
}

/// A directed RPC frame's identity, kind, and body — the fields
/// `send_directed_rpc` needs beyond its state/sender handles.
pub(crate) struct DirectedRpcParams<'caller> {
    pub(crate) mesh: &'caller MeshId,
    pub(crate) author: &'caller Nickname,
    pub(crate) kind: MessageKind,
    pub(crate) body: MessageBody,
    pub(crate) failure_log: FailureLog,
}

/// Send one directed RPC frame (an `App` request/response), transparently
/// splitting a sealed body too large for one frame into shard-tagged frames —
/// each an ordinary directed frame riding unicast, so the RPC plane is
/// size-transparent like chat and task legs. RPC
/// frames are plumbing (never cached for repair); the shards reassemble
/// only in the receiver's dedicated store, and a big group is served from the
/// sender-side `ShardCache` (an engine internal) through the `shard/repair`
/// RPC.
///
/// # Errors
/// Propagates a serialize/deliver failure and refuses a body past the input
/// ceiling or the receiver's per-group reassembly budget.
pub(crate) async fn send_directed_rpc(
    params: DirectedRpcParams<'_>,
    state: &mut EventLoopState,
    sender: &MeshSender,
) -> anyhow::Result<()> {
    let DirectedRpcParams {
        mesh,
        author,
        kind,
        body,
        failure_log,
    } = params;
    let signer = state.identity().clone();
    check_relay_only(state, &kind).await?;
    let single = Message::new_frame(mesh, author, kind.clone(), body.clone()).sign(&signer);
    if single.wire_len() <= MAX_MESSAGE_SIZE {
        logging::log_out(&single);
        let bytes = single.serialize()?;
        log_unless_done(
            habilis_network::ops::deliver(&single, bytes, state, sender).await?,
            failure_log,
        );
        return Ok(());
    }
    // The RPC body is already sealed — gate on the sealed length of the largest
    // logical body, so the caller-facing limit stays `MAX_LOGICAL_BODY_BYTES`.
    if body.as_str().len() > habilis_network::ops::sealed_body_len_bound(MAX_LOGICAL_BODY_BYTES) {
        return Err(anyhow::anyhow!(
            "rpc body too large: {} sealed bytes exceeds the input ceiling \
             ({MAX_LOGICAL_BODY_BYTES} raw bytes); use the blob channel for files",
            body.as_str().len()
        ));
    }
    let group = ShardGroup::parse_uuid(crate::a2a::A2aRpcId::random().as_str())
        .expect("a freshly minted uuid is a valid shard group");
    let shard_frames = DirectedShardFrames {
        mesh,
        author,
        kind: &kind,
        signer: &signer,
    };
    let chunks = split_body(body.as_str(), shard_frames.body_budget(&group)).ok_or_else(|| {
        anyhow::anyhow!("rpc body too large: needs more than {MAX_SHARD_TOTAL} shards")
    })?;
    let series = ShardSeries::new(group, chunks.len());
    let mut cache_frames = Vec::new();
    for (index, chunk) in chunks.iter().enumerate() {
        let chunk_body = MessageBody::try_new(chunk).expect("a substring of a valid body is valid");
        let message = shard_frames.shard(chunk_body, series.shard(index));
        logging::log_out(&message);
        let bytes = message.serialize()?;
        cache_frames.push(bytes.clone());
        log_unless_done(
            habilis_network::ops::deliver(&message, bytes, state, sender).await?,
            failure_log,
        );
    }
    if !cache_frames.is_empty() {
        state.shard_cache_mut().insert(series.group, cache_frames);
    }
    Ok(())
}

/// The identity and handles a session request is served through.
#[derive(Clone, Copy)]
struct SessionScope<'caller> {
    mesh: &'caller MeshId,
    author: &'caller Nickname,
    sender: &'caller MeshSender,
    output: &'caller emission::Output,
}

/// Broadcast one chat body and give the outcome to the requester. Returns
/// whether the broadcast went out.
async fn session_broadcast(
    body: MessageBody,
    response: Sender<anyhow::Result<Authored>>,
    scope: SessionScope<'_>,
    state: &mut EventLoopState,
) -> bool {
    let params = BroadcastParams {
        mesh: scope.mesh,
        author: scope.author,
        text: body,
    };
    let outcome = send_broadcast(params, state, scope.sender, scope.output)
        .await
        .map(|(_id, message)| message);
    let sent_ok = outcome.is_ok();
    let _ = response.send(outcome);
    sent_ok
}

/// The fields of a [`SessionRequest::Msg`].
struct SessionMsg(Nickname, MessageBody, Sender<anyhow::Result<Authored>>);

async fn session_msg(
    request: SessionMsg,
    scope: SessionScope<'_>,
    app: &mut A2aApp,
    state: &mut EventLoopState,
) -> bool {
    let SessionMsg(to, body, response) = request;
    let outcome = send_msg(
        MsgParams {
            mesh: scope.mesh,
            author: scope.author,
            peer: &to,
            text: body,
            app,
        },
        state,
        scope.sender,
        scope.output,
    )
    .await;
    answer_when_sent(
        outcome.map(|(_id, message, pending)| (message, pending)),
        response,
    )
}

/// A status leg that the worker's agent asked for, through MCP, the CLI or an in-process session:
/// judged on the task's phase before it is sent. The daemon's own legs (a cancel, the completion
/// on an approval) go to [`emit_task_status`] directly.
///
/// # Errors
/// The refusal of [`agent_leg_refusal`], and the errors of [`emit_task_status`].
pub(crate) async fn emit_agent_task_status(
    params: TaskStatusParams<'_>,
    state: &mut EventLoopState,
    sender: &MeshSender,
    out: &emission::Output,
) -> anyhow::Result<(Authored, Vec<Decided>)> {
    let leg = task_record::status_phase_leg(params.leg.state(), params.leg.waiting());
    if let Some(refusal) = agent_leg_refusal(params.app, params.task_id, leg) {
        return Err(refusal);
    }
    emit_task_status(params, state, sender, out).await
}

/// A result that the worker's agent asked for, judged as [`emit_agent_task_status`] judges a status.
///
/// # Errors
/// The refusal of [`agent_leg_refusal`], and the errors of [`emit_task_artifact`].
pub(crate) async fn emit_agent_task_artifact(
    params: TaskArtifactEmitParams<'_>,
    state: &mut EventLoopState,
    sender: &MeshSender,
    out: &emission::Output,
) -> anyhow::Result<(Authored, Vec<Decided>)> {
    if let Some(refusal) = agent_leg_refusal(params.app, params.task_id, PhaseLeg::Result) {
        return Err(refusal);
    }
    emit_task_artifact(params, state, sender, out).await
}

/// Why the agent may not send `leg` on `task_id`: the task is one this node opened, or the leg has
/// no place in a phase that the own legs still in flight can leave. A task with no record is
/// left to the emitter, which says whether it ended or was never known.
fn agent_leg_refusal(
    app: &mut A2aApp,
    task_id: &crate::a2a::TaskId,
    leg: PhaseLeg,
) -> Option<anyhow::Error> {
    let rec = app.tasks.get(task_id)?;
    if rec.role == task_record::TaskRole::Initiator {
        return Some(anyhow::anyhow!(
            "task '{task_id}' is one you opened: task_status and task_artifact are its worker's; send yours with a2a_call"
        ));
    }
    let why = app.reachable_phases(task_id)?.worker_refusal(leg)?;
    Some(anyhow::anyhow!("task '{task_id}': {why}"))
}

/// The fields of a [`SessionRequest::TaskStatus`].
struct SessionTaskStatus(
    crate::a2a::TaskId,
    WorkerLeg,
    Sender<anyhow::Result<Authored>>,
);

async fn session_task_status(
    request: SessionTaskStatus,
    scope: SessionScope<'_>,
    app: &mut A2aApp,
    state: &mut EventLoopState,
) -> bool {
    let SessionTaskStatus(task_id, leg, response) = request;
    let outcome = emit_agent_task_status(
        TaskStatusParams {
            mesh: scope.mesh,
            author: scope.author,
            task_id: &task_id,
            leg,
            echo: StatusEcho::WhenSent,
            app,
        },
        state,
        scope.sender,
        scope.output,
    )
    .await;
    answer_when_sent(outcome, response)
}

/// The fields of a [`SessionRequest::TaskArtifact`].
struct SessionTaskArtifact(
    crate::a2a::TaskId,
    String,
    Option<FileRef>,
    Sender<anyhow::Result<Authored>>,
);

async fn session_task_artifact(
    request: SessionTaskArtifact,
    scope: SessionScope<'_>,
    app: &mut A2aApp,
    state: &mut EventLoopState,
) -> bool {
    let SessionTaskArtifact(task_id, text, file, response) = request;
    let outcome = emit_agent_task_artifact(
        TaskArtifactEmitParams {
            mesh: scope.mesh,
            author: scope.author,
            task_id: &task_id,
            text: &text,
            file,
            app,
        },
        state,
        scope.sender,
        scope.output,
    )
    .await;
    answer_when_sent(outcome, response)
}

/// The fields of a [`SessionRequest::Poll`].
struct SessionPoll(Option<u64>, bool, Sender<PollBatch>);

/// Same policy as the CLI/IPC `Poll` arm: respond now if events are buffered,
/// else (with `long`) park a typed waiter the loop fulfills/expires. A parked
/// waiter broadcasts nothing, so this never reports a send.
async fn session_poll(
    request: SessionPoll,
    context: &HandlerCtx<'_>,
    app: &mut A2aApp,
    state: &mut EventLoopState,
) {
    let SessionPoll(after, long, response) = request;
    app.surfaced.poll_or_register(PollOrRegisterParams {
        read: PollRead::new(after, long, false),
        now: tokio::time::Instant::now(),
        responder: Typed(response),
    });
    receipt::send_read_receipts(app, state, context).await;
}

/// The fields of a [`SessionRequest::A2aCall`].
struct SessionA2aCall(
    Nickname,
    String,
    serde_json::Value,
    std::time::Duration,
    Sender<serde_json::Value>,
);

async fn session_a2a_call(
    request: SessionA2aCall,
    scope: SessionScope<'_>,
    app: &mut A2aApp,
    state: &mut EventLoopState,
) {
    let SessionA2aCall(peer, method, params, timeout, response) = request;
    broadcast_a2a_call(
        BroadcastA2aCallParams {
            mesh: scope.mesh,
            author: scope.author,
            peer: PeerRef::Nickname(peer),
            method: &method,
            params,
            timeout,
            responder: A2aResponder::Typed(response),
            file: None,
        },
        state,
        app,
        scope.sender,
    )
    .await;
}

/// A merge into one channel document and the requester's answer.
struct SessionMerge(Channel, serde_json::Value, Sender<anyhow::Result<()>>);

/// Merge into a channel document and broadcast it. Returns whether the merge
/// went out.
async fn session_merge(
    request: SessionMerge,
    scope: SessionScope<'_>,
    state: &mut EventLoopState,
) -> bool {
    let SessionMerge(channel, merge, response) = request;
    let merge_ctx = MergeCtx::new(scope.mesh, scope.author, scope.sender, scope.output);
    let outcome =
        broadcast_state_merge(state, StateMergeParams::new(merge_ctx, channel, merge)).await;
    let sent = outcome.is_ok();
    let _ = response.send(outcome.map_err(anyhow::Error::from));
    sent
}

/// One typed in-process request plus the identity + app state it's served
/// against — grouped so `handle_session_request` stays within the argument
/// budget alongside its state/sender/output handles.
pub(crate) struct SessionRequestParams<'caller> {
    pub(crate) request: SessionRequest,
    pub(crate) mesh: &'caller MeshId,
    pub(crate) author: &'caller Nickname,
    pub(crate) app: &'caller mut A2aApp,
}

/// Raw injection (adversarial only): the bytes go on the wire exactly as given. Nothing parses
/// them and nothing re-signs them, so the receiver's own checks decide what happens to them. A
/// failure to broadcast is the caller's error.
#[cfg(feature = "adversarial")]
async fn inject_raw_frame(bytes: bytes::Bytes, sender: &MeshSender) -> anyhow::Result<()> {
    sender
        .broadcast(WireFrame::fixture_raw(bytes))
        .await
        .map_err(|err| anyhow::anyhow!("injected frame did not broadcast: {err}"))
}

/// Handle one typed in-process [`SessionRequest`] (in-process). `Send`
/// broadcasts via the shared helper and echoes the canonical [`Message`]
/// back on the oneshot; `Poll` returns the join-horizon-filtered buffer.
/// Returns `true` if anything was broadcast so the caller can refresh
/// `last_sent_at` (mirrors `handle_ipc_command`).
pub(crate) async fn handle_session_request(
    params: SessionRequestParams<'_>,
    state: &mut EventLoopState,
    context: &HandlerCtx<'_>,
    output: &emission::Output,
) -> bool {
    let SessionRequestParams {
        request,
        mesh,
        author,
        app,
    } = params;
    let scope = SessionScope {
        mesh,
        author,
        sender: context.sender,
        output,
    };
    app.drain_delivered_legs();
    retain_sent_legs(app, state);
    match request {
        SessionRequest::Broadcast { body, response } => {
            session_broadcast(body, response, scope, state).await
        }
        SessionRequest::Msg { to, body, response } => {
            session_msg(SessionMsg(to, body, response), scope, app, state).await
        }
        SessionRequest::Poll {
            after,
            long,
            response,
        } => {
            session_poll(SessionPoll(after, long, response), context, app, state).await;
            false
        }
        SessionRequest::TaskStatus {
            task_id,
            leg,
            response,
        } => {
            let fields = SessionTaskStatus(task_id, leg, response);
            session_task_status(fields, scope, app, state).await
        }
        SessionRequest::TaskArtifact {
            task_id,
            text,
            file,
            response,
        } => {
            let fields = SessionTaskArtifact(task_id, text, file, response);
            session_task_artifact(fields, scope, app, state).await
        }
        SessionRequest::Peers { response } => {
            let _ = response.send(state.roster_snapshot());
            false
        }
        SessionRequest::StateMerge { merge, response } => {
            session_merge(SessionMerge(Channel::State, merge, response), scope, state).await
        }
        SessionRequest::StateGet { response } => {
            let _ = response.send(state.view(Channel::State));
            false
        }
        SessionRequest::MetaMerge { merge, response } => {
            session_merge(SessionMerge(Channel::Meta, merge, response), scope, state).await
        }
        #[cfg(feature = "test-node")]
        SessionRequest::OwnKey { response } => {
            let _ = response.send(state.identity().author_key());
            false
        }
        SessionRequest::MetaGet { response } => {
            let _ = response.send(ipc_command::meta_view(state));
            false
        }
        // The round carries the responder, and the engine delivers the RTT rows
        // through it at the deadline. The IPC `Ping` handler passes no responder
        // and emits the `ping_report` event instead.
        SessionRequest::Ping { response } => {
            habilis_network::ops::start_ping_round(state, context, Some(response)).await;
            true
        }
        SessionRequest::A2aCall {
            peer,
            method,
            params: rpc_params,
            timeout,
            response,
        } => {
            let fields = SessionA2aCall(peer, method, rpc_params, timeout, response);
            session_a2a_call(fields, scope, app, state).await;
            true
        }
        // Raw injection (adversarial only): broadcast the bytes verbatim, no
        // signing or chain stamping — a malicious/crafted message on the wire.
        #[cfg(feature = "adversarial")]
        SessionRequest::InjectRaw { bytes, response } => {
            // The bytes go on the wire as given; see `inject_raw_frame`.
            let outcome = inject_raw_frame(bytes, scope.sender).await;
            let _ = response.send(outcome);
            false
        }
        // Simulated stream end (adversarial only): indistinguishable from
        // the real `None` arm as far as the event loop is concerned.
        #[cfg(feature = "adversarial")]
        SessionRequest::SeverGossip => {
            state.sever_gossip();
            tracing::warn!("gossip stream severed (adversarial); heal arm will resubscribe");
            false
        }
        #[cfg(feature = "adversarial")]
        SessionRequest::ShardsResent { response } => {
            let _ = response.send(app.shards_resent);
            false
        }
        #[cfg(feature = "adversarial")]
        SessionRequest::TaskProbe(probe) => {
            app.serve_task_probe(probe);
            false
        }
        #[cfg(feature = "adversarial")]
        SessionRequest::SealKeyOf { key, response } => {
            let _ = response.send(state.seal_key_of(&key).copied());
            false
        }
        // Reassembly accounting snapshot (adversarial only) for the
        // shard-budget tripwires.
        #[cfg(feature = "adversarial")]
        SessionRequest::ReassemblyStats { response } => {
            let _ = response.send(state.reassembly_mut().stats());
            false
        }
    }
}

#[cfg(test)]
mod split_body_tests {
    use habilis_network::util::consts::MAX_SHARD_TOTAL;

    use super::{escaped_char_len, split_body};

    #[test]
    fn escaped_len_counts_json_escapes() {
        assert_eq!(
            escaped_char_len('a'),
            1,
            "a plain ascii char counts one byte"
        );
        assert_eq!(
            escaped_char_len('"'),
            2,
            "a quote counts as two escape bytes"
        );
        assert_eq!(
            escaped_char_len('\\'),
            2,
            "a backslash counts as two escape bytes"
        );
        assert_eq!(
            escaped_char_len('\n'),
            2,
            "a newline counts as two escape bytes"
        );
        assert_eq!(
            escaped_char_len('世'),
            3,
            "kept as 3-byte UTF-8, not \\u-escaped"
        );
    }

    #[test]
    fn chunks_concatenate_back_and_respect_budget() {
        let body = "0123456789".repeat(6); // 60 ASCII bytes
        let chunks = split_body(&body, 16).expect("60 bytes at budget 16 fits in MAX shards");
        assert!(chunks.len() > 1, "the body must actually split");
        assert!(
            chunks.len() <= MAX_SHARD_TOTAL as usize,
            "the shard count stays within the protocol maximum"
        );
        assert_eq!(chunks.concat(), body, "chunks reassemble to the original");
        for chunk in &chunks {
            let escaped: usize = chunk.chars().map(escaped_char_len).sum();
            assert!(escaped <= 16, "each chunk's escaped length fits the budget");
        }
    }

    #[test]
    fn splits_multibyte_on_char_boundaries() {
        let body = "héllo🌍".repeat(8); // 2-byte é and 4-byte emoji
        let chunks = split_body(&body, 8).expect("fits in MAX shards");
        assert_eq!(chunks.concat(), body, "no char is split mid-codepoint");
        assert!(
            chunks.iter().all(|chunk| !chunk.is_empty()),
            "no shard is empty"
        );
    }

    #[test]
    fn refuses_a_body_needing_too_many_parts() {
        // One byte per shard would need one shard per byte; a body one byte past
        // `MAX_SHARD_TOTAL` therefore needs more than the cap and is refused.
        let body = "x".repeat(MAX_SHARD_TOTAL as usize + 1);
        assert!(
            split_body(&body, 1).is_none(),
            "a body of one shard is not split"
        );
    }
}

#[cfg(test)]
mod echo_when_sent_tests {
    use habilis_network::protocol::messages::Authored;
    use habilis_network::protocol::{
        AuthorKey, MeshId, Message, MessageBody, MessageKind, Nickname,
    };
    use tokio::sync::mpsc::UnboundedReceiver;
    use tokio::sync::oneshot;

    use super::{EchoAs, OwnEcho, PendingSend, SendVerdict, echo_when_sent};
    use crate::a2a::decided::{Decided, first_verdict};
    use crate::a2a::wire;
    use crate::emission;
    use crate::output_event::OutputEvent;

    fn echo() -> Authored {
        echo_raw()
            .sign(&habilis_network::protocol::Identity::generate())
            .authored()
    }

    fn echo_raw() -> Message {
        Message::new_frame(
            &MeshId::from("test"),
            &Nickname::from("alice"),
            MessageKind::app_to(wire::MSG, AuthorKey::from([0xb0; 32]), None),
            MessageBody::try_new("hi").expect("valid body"),
        )
    }

    fn echoes(events: &mut UnboundedReceiver<OutputEvent>) -> usize {
        std::iter::from_fn(|| events.try_recv().ok())
            .filter(|event| matches!(event, OutputEvent::Message { is_self: true, .. }))
            .count()
    }

    #[tokio::test]
    async fn a_delivered_send_prints_the_echo() {
        let (out, mut events) = emission::capture_events::capture_events();
        let (verdict_tx, verdict_rx): (_, PendingSend) = oneshot::channel();

        let own_echo = OwnEcho {
            message: echo(),
            echo_as: EchoAs::Chat,
            addressee: None,
        };
        let decided = Decided::decide(vec![verdict_rx], |_| {});
        let pending = echo_when_sent(&out, own_echo, vec![decided]);
        verdict_tx
            .send(SendVerdict::Delivered)
            .expect("receiver is held");
        let outcome = first_verdict(pending).await;

        assert_eq!(
            outcome,
            SendVerdict::Delivered,
            "the echo task passes the verdict on unchanged"
        );

        assert_eq!(echoes(&mut events), 1, "one echo is sent");
    }

    #[tokio::test]
    async fn a_failed_send_prints_no_echo_and_passes_the_error_on() {
        let (out, mut events) = emission::capture_events::capture_events();
        let (verdict_tx, verdict_rx): (_, PendingSend) = oneshot::channel();

        let own_echo = OwnEcho {
            message: echo(),
            echo_as: EchoAs::Chat,
            addressee: None,
        };
        let decided = Decided::decide(vec![verdict_rx], |_| {});
        let pending = echo_when_sent(&out, own_echo, vec![decided]);
        verdict_tx
            .send(SendVerdict::NotDelivered("unicast dial failed".to_owned()))
            .expect("receiver is held");
        let verdict = first_verdict(pending).await;

        assert_eq!(
            verdict,
            SendVerdict::NotDelivered("unicast dial failed".to_owned()),
            "the caller still sees the failure"
        );
        assert_eq!(echoes(&mut events), 0, "no echo follows a failure");
    }

    /// A cancel or the completion of an approval ends the record whether or not the peer is
    /// reached, so its echo prints before the verdict, once, and a failed send does not take it back.
    #[tokio::test]
    async fn a_decided_end_prints_its_echo_before_the_verdict() {
        let (out, mut events) = emission::capture_events::capture_events();
        let (verdict_tx, verdict_rx): (_, PendingSend) = oneshot::channel();

        let status = Message::new_frame(
            &MeshId::from("test"),
            &Nickname::from("alice"),
            MessageKind::app_to(wire::STATUS, AuthorKey::from([0xb0; 32]), None),
            MessageBody::try_new("{}").expect("valid body"),
        )
        .sign(&habilis_network::protocol::Identity::generate())
        .authored();
        let own_echo = OwnEcho {
            message: status,
            echo_as: EchoAs::DecidedEnd,
            addressee: None,
        };
        let decided = Decided::decide(vec![verdict_rx], |_| {});
        let pending = echo_when_sent(&out, own_echo, vec![decided]);
        verdict_tx
            .send(SendVerdict::NotDelivered("unicast dial failed".to_owned()))
            .expect("receiver is held");
        let verdict = first_verdict(pending).await;

        assert_eq!(
            verdict,
            SendVerdict::NotDelivered("unicast dial failed".to_owned()),
            "the caller still sees the failure, which the owed end mends"
        );
        let task_echoes = std::iter::from_fn(|| events.try_recv().ok())
            .filter(|event| matches!(event, OutputEvent::Task { is_self: true, .. }))
            .count();
        assert_eq!(
            task_echoes, 1,
            "the task list ends the row once, at the call"
        );
    }
}

#[cfg(test)]
mod sharded_leg_tests {
    use habilis_network::protocol::messages::Verified;
    use habilis_network::protocol::{
        AuthorKey, MeshId, Message, MessageBody, MessageKind, Nickname,
    };
    use tokio::sync::oneshot;

    use super::{
        MAX_MESSAGE_SIZE, OwnLeg, PendingSend, SendVerdict, delivered_or_error,
        ingest_own_leg_when_sent, needs_unsent_slot, queue_sharded_leg, take_sent_legs,
    };
    use crate::a2a::a2a_app::{A2aApp, UnsentLeg};
    use crate::a2a::decided::{Decided, first_verdict};
    use crate::a2a::{tuning, wire};

    fn shard(text: &str) -> Verified {
        shard_raw(text).sign(&habilis_network::protocol::Identity::generate())
    }

    fn shard_raw(text: &str) -> Message {
        Message::new_frame(
            &MeshId::from("test"),
            &Nickname::from("alice"),
            MessageKind::app_to(wire::MSG, AuthorKey::from([0xb0; 32]), None),
            MessageBody::try_new(text).expect("valid body"),
        )
    }

    fn verdict(outcome: SendVerdict) -> PendingSend {
        let (verdict_tx, verdict_rx) = oneshot::channel();
        verdict_tx.send(outcome).expect("receiver is held");
        verdict_rx
    }

    #[test]
    fn only_a_content_leg_that_does_not_fit_one_frame_takes_a_slot() {
        assert!(
            needs_unsent_slot(MAX_MESSAGE_SIZE + 1, true),
            "a content leg that must be split waits for the verdict of every shard"
        );
        assert!(
            !needs_unsent_slot(MAX_MESSAGE_SIZE, true),
            "a content leg of one frame has its verdict at once, so a full list cannot refuse it"
        );
        assert!(
            !needs_unsent_slot(MAX_MESSAGE_SIZE + 1, false),
            "a beat is never split, so it takes no slot"
        );
    }

    #[tokio::test]
    async fn a_sharded_leg_with_one_failed_shard_enters_no_log() {
        let mut app = A2aApp::new();
        let pending = vec![
            Some(verdict(SendVerdict::Delivered)),
            Some(verdict(SendVerdict::NotDelivered("dial failed".to_owned()))),
        ];

        let handles = queue_sharded_leg(&mut app, vec![shard("a"), shard("b")], None, pending);
        assert_eq!(
            first_verdict(handles).await,
            SendVerdict::NotDelivered("dial failed".to_owned()),
            "one lost shard makes the receiver unable to reassemble the whole payload"
        );

        let logged: usize = take_sent_legs(&mut app)
            .iter()
            .map(|leg| leg.frames.len())
            .sum();
        assert_eq!(logged, 0, "no shard of a failed leg may enter the log");
    }

    #[tokio::test]
    async fn a_leg_whose_send_task_ended_without_a_verdict_is_dropped() {
        let mut app = A2aApp::new();
        let (sent_tx, sent) = oneshot::channel::<bool>();
        drop(sent_tx);
        app.unsent_legs.push(UnsentLeg {
            frames: vec![shard("a")],
            cache: None,
            sent,
        });

        assert!(
            take_sent_legs(&mut app).is_empty(),
            "nothing enters the log"
        );
        assert!(app.unsent_legs.is_empty(), "the leg is not kept waiting");
    }

    #[tokio::test]
    async fn a_sharded_leg_whose_shards_were_all_sent_enters_the_log_whole() {
        let mut app = A2aApp::new();
        let pending = vec![None, Some(verdict(SendVerdict::Delivered))];

        let handles = queue_sharded_leg(&mut app, vec![shard("a"), shard("b")], None, pending);
        assert_eq!(
            first_verdict(handles).await,
            SendVerdict::Delivered,
            "every shard has a verdict, so the leg can enter the log"
        );

        let logged: usize = take_sent_legs(&mut app)
            .iter()
            .map(|leg| leg.frames.len())
            .sum();
        assert_eq!(logged, 2, "two shards are logged");
    }

    fn verdict_after(delay: std::time::Duration) -> PendingSend {
        let (verdict_tx, verdict_rx) = oneshot::channel();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = verdict_tx.send(SendVerdict::Delivered);
        });
        verdict_rx
    }

    /// The limit is for the whole leg, not for each send in it: the first shard answers late and
    /// the second never does.
    #[tokio::test(start_paused = true)]
    async fn the_timeout_covers_all_the_shards_of_a_leg_together() {
        let mut app = A2aApp::new();
        let (_held, silent) = oneshot::channel::<SendVerdict>();
        let late = verdict_after(std::time::Duration::from_secs(60));
        let handles = queue_sharded_leg(
            &mut app,
            vec![shard("a"), shard("b")],
            None,
            vec![Some(late), Some(silent)],
        );
        let limit = tuning::SEND_BACKSTOP + std::time::Duration::from_secs(5);

        let outcome = tokio::time::timeout(limit, first_verdict(handles)).await;

        assert!(
            matches!(outcome, Ok(SendVerdict::Unconfirmed(_))),
            "the leg must end unconfirmed at the limit, not at the limit of each shard"
        );
    }

    /// The layers of one leg wrap each other's verdict. When the caller was told that the leg
    /// failed, the shard cache must not keep it: a repair ask would send a leg that the user thinks is lost.
    #[tokio::test(start_paused = true)]
    async fn a_leg_that_the_caller_was_told_failed_is_not_logged_by_a_late_shard() {
        let mut app = A2aApp::new();
        let early = verdict_after(std::time::Duration::from_secs(50));
        let late = verdict_after(std::time::Duration::from_secs(130));
        let inner = queue_sharded_leg(
            &mut app,
            vec![shard("a"), shard("b")],
            None,
            vec![Some(early), Some(late)],
        );
        let task = crate::a2a::TaskId::from("550e8400-e29b-41d4-a716-446655440000");
        let outer = ingest_own_leg_when_sent(
            &mut app,
            OwnLeg {
                echo: shard("echo").authored(),
                task_id: Some(&task),
            },
            inner,
        );
        let limit = tuning::SEND_BACKSTOP + std::time::Duration::from_secs(5);

        let outcome = tokio::time::timeout(limit, first_verdict(outer)).await;
        tokio::time::sleep(std::time::Duration::from_secs(100)).await;

        assert!(
            matches!(outcome, Ok(SendVerdict::Unconfirmed(_))),
            "the caller must hear that the leg is not confirmed at the limit"
        );
        assert!(
            take_sent_legs(&mut app).is_empty(),
            "a leg that the caller was told failed must not enter the log"
        );
    }

    #[test]
    fn the_error_of_a_verdict_says_what_the_node_knows() {
        assert!(
            delivered_or_error(SendVerdict::Delivered).is_ok(),
            "a caller that goes on with ? continues after a delivered frame"
        );
        let not_delivered = delivered_or_error(SendVerdict::NotDelivered("no dial".to_owned()))
            .expect_err("only a delivered frame is no error")
            .to_string();
        let not_confirmed = delivered_or_error(SendVerdict::Unconfirmed("no answer".to_owned()))
            .expect_err("an unconfirmed frame is still no success")
            .to_string();

        assert_eq!(
            not_delivered, "not delivered: no dial",
            "a frame that the peer never took says so, and a resend is safe"
        );
        assert_eq!(
            not_confirmed, "not confirmed: no answer",
            "an unconfirmed frame is not said to have failed, because the peer can hold it"
        );
    }

    /// The raw handle of a send, decided: what a layer above the decision holds.
    fn decided(outcome: SendVerdict) -> Vec<Decided> {
        vec![Decided::decide(vec![verdict(outcome)], |_| {})]
    }

    /// The record takes a leg that the peer confirmed, and an end with an unknown outcome. A leg that
    /// is no end and was not confirmed stays out. Its resend is a new leg, and it enters the record
    /// when the peer confirms it.
    #[tokio::test]
    async fn a_leg_that_is_not_confirmed_stays_out_of_the_record_and_its_resend_enters_it() {
        let mut app = A2aApp::new();
        let task = crate::a2a::TaskId::from("550e8400-e29b-41d4-a716-446655440000");
        let own_leg = |text: &str| OwnLeg {
            echo: shard(text).authored(),
            task_id: Some(&task),
        };

        let first = ingest_own_leg_when_sent(
            &mut app,
            own_leg("first"),
            decided(SendVerdict::Unconfirmed("no answer".to_owned())),
        );
        assert_eq!(
            first_verdict(first).await,
            SendVerdict::Unconfirmed("no answer".to_owned()),
            "the caller hears the verdict that the send had"
        );
        assert!(
            app.take_delivered_legs().is_empty(),
            "a leg that the peer did not confirm must not advance the record"
        );

        let resend =
            ingest_own_leg_when_sent(&mut app, own_leg("resend"), decided(SendVerdict::Delivered));
        assert_eq!(
            first_verdict(resend).await,
            SendVerdict::Delivered,
            "the peer confirmed the resend"
        );
        assert_eq!(
            app.take_delivered_legs().len(),
            1,
            "the resend that the peer confirmed enters the record"
        );
    }

    /// A peer that confirmed is a peer that confirmed, at any instant of the window: a `Delivered` that
    /// is read exactly at the deadline is `Delivered` for the caller, and the leg enters the record
    /// that it advances.
    #[tokio::test(start_paused = true)]
    async fn a_delivered_that_is_read_at_the_deadline_is_delivered_and_recorded() {
        let mut app = A2aApp::new();
        let task = crate::a2a::TaskId::from("550e8400-e29b-41d4-a716-446655440000");
        let own = OwnLeg {
            echo: shard("at-the-deadline").authored(),
            task_id: Some(&task),
        };
        let handles = ingest_own_leg_when_sent(&mut app, own, decided(SendVerdict::Delivered));

        tokio::time::advance(tuning::SEND_BACKSTOP).await;

        assert_eq!(
            first_verdict(handles).await,
            SendVerdict::Delivered,
            "the peer confirmed, and the caller hears it"
        );
        assert_eq!(
            app.take_delivered_legs().len(),
            1,
            "the leg that the peer confirmed enters the record"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_send_that_gives_no_outcome_is_not_confirmed_after_the_timeout() {
        let (_held, silent) = oneshot::channel::<SendVerdict>();
        let limit = tuning::SEND_BACKSTOP + std::time::Duration::from_secs(5);
        let handles = vec![Decided::decide(vec![silent], |_| {})];

        let outcome = tokio::time::timeout(limit, first_verdict(handles)).await;

        assert!(
            matches!(outcome, Ok(SendVerdict::Unconfirmed(_))),
            "a send with no outcome must end as not confirmed, not wait for ever"
        );
    }
}

#[cfg(test)]
mod leg_bytes_tests {
    #[test]
    fn an_own_content_leg_holds_its_body_twice() {
        assert_eq!(
            super::unsent_leg_bytes("abcd"),
            8,
            "sealed frames and shard cache"
        );
        assert_eq!(
            super::unsent_leg_bytes(&"x".repeat(16)),
            32,
            "the estimate scales with the body"
        );
    }
}

#[cfg(test)]
mod live_holder_tests {
    use habilis_network::protocol::Nickname;

    #[test]
    fn a_name_held_by_two_live_keys_counts_twice() {
        let shared = Nickname::from("dup-name");
        let other = Nickname::from("other-name");
        let live = [&shared, &other, &shared];
        assert_eq!(
            super::live_holders(live.into_iter(), &shared),
            2,
            "two live keys under one name are two holders"
        );
    }
}

#[cfg(test)]
mod worker_end_tests {
    use habilis_network::protocol::MeshId;

    use super::{StatusLegParams, worker_status_leg};
    use crate::a2a::worker_leg::WorkerLeg;
    use crate::a2a::{TaskId, TaskState, Waiting};

    /// The peer can see a lost result only from this key: no other leg follows an end.
    #[test]
    fn the_end_that_a_worker_sends_names_its_last_result() {
        let note = Some(String::from("done"));
        let leg = WorkerLeg::parse(TaskState::Completed, note, None, Waiting::Nobody)
            .expect("an end needs no progress");
        let update = worker_status_leg(StatusLegParams {
            mesh: &MeshId::from("test"),
            task_id: &TaskId::random(),
            leg: &leg,
            seq: 3,
            last_result: Some(2),
        });
        let metadata = update.metadata.expect("a worker leg has a seq");
        assert_eq!(
            metadata["mesh:prev_result"], 2,
            "the peer would miss result 2"
        );
    }
}

#[cfg(test)]
mod open_task_gate_tests {
    use std::collections::HashMap;
    use std::time::Instant;

    use habilis_network::protocol::{AuthorKey, Nickname};

    use crate::a2a::task_phase::TaskPhase;
    use crate::a2a::task_record::{TaskRecord, TaskRole};
    use crate::a2a::{TaskId, TaskState};

    fn working_task_of(peer_key: AuthorKey) -> TaskRecord {
        TaskRecord::open(
            (peer_key, Nickname::from("bob")),
            TaskRole::Initiator,
            TaskPhase::of_state(TaskState::Working),
            Instant::now(),
        )
    }

    /// A call by the name of a gone task peer must reach the unknown-peer check. The task belongs
    /// to the key that opened it, and a key that holds the name now is another member.
    #[test]
    fn a_call_by_the_name_of_a_gone_task_peer_is_refused_as_unknown() {
        let mut tasks = HashMap::new();
        let gone = AuthorKey::from([0xb0; 32]);
        let holder_now = AuthorKey::from([0xb1; 32]);
        tasks.insert(TaskId::random(), working_task_of(gone));

        assert!(
            super::holds_open_task_with(&tasks, &gone),
            "the key that opened the task is its party"
        );
        assert!(
            !super::holds_open_task_with(&tasks, &holder_now),
            "a key that only shares the name is not a party to the task"
        );
    }

    /// The key of the record, not the key that the name resolves to now, is the counterparty of
    /// the task. A name that another key holds, or that two keys share, does not move the task.
    #[test]
    fn a_call_on_a_task_goes_to_the_key_of_its_record() {
        let mut tasks = HashMap::new();
        let task_id = TaskId::random();
        let holder = AuthorKey::from([0xb0; 32]);
        tasks.insert(task_id.clone(), working_task_of(holder));
        let follow_up = serde_json::json!({ "message": { "taskId": task_id.as_str() } });
        let read = serde_json::json!({ "id": task_id.as_str() });

        let by_message = super::recorded_counterparty(&tasks, &follow_up, &Nickname::from("bob"));
        let by_id = super::recorded_counterparty(&tasks, &read, &Nickname::from("bob"));
        let other_name = super::recorded_counterparty(&tasks, &read, &Nickname::from("carol"));

        assert_eq!(by_message, Some(holder), "a follow-up goes to the holder");
        assert_eq!(by_id, Some(holder), "a read goes to the holder");
        assert_eq!(
            other_name, None,
            "a call that names another peer is not redirected"
        );
    }
}

#[cfg(test)]
mod outbound_route_tests {
    use habilis_network::protocol::{AuthorKey, MessageKind};

    use super::{OutboundRoute, outbound_route};
    use crate::a2a::wire;

    fn directed_task_leg() -> MessageKind {
        MessageKind::app_to(wire::STATUS, AuthorKey::from([0xb0; 32]), None)
    }

    fn directed_msg() -> MessageKind {
        MessageKind::app_to(wire::MSG, AuthorKey::from([0xb0; 32]), None)
    }

    fn broadcast() -> MessageKind {
        MessageKind::App {
            tag: wire::app_tag(wire::BROADCAST),
            to: None,
            corr: None,
        }
    }

    #[test]
    fn a_directed_frame_is_never_buffered_because_its_verdict_is_lost() {
        for (name, kind) in [("task leg", directed_task_leg()), ("msg", directed_msg())] {
            assert_eq!(
                outbound_route(&kind, false),
                OutboundRoute::Deliver,
                "a directed {name} that waits in the buffer is flushed with no verdict for the node"
            );
        }
    }

    #[test]
    fn a_broadcast_waits_in_the_buffer_until_the_node_is_meshed() {
        assert_eq!(
            outbound_route(&broadcast(), false),
            OutboundRoute::Buffer,
            "the buffer of the engine holds broadcast frames"
        );
    }

    #[test]
    fn a_meshed_node_delivers_every_kind_of_frame() {
        for kind in [directed_task_leg(), directed_msg(), broadcast()] {
            assert_eq!(
                outbound_route(&kind, true),
                OutboundRoute::Deliver,
                "a meshed node sends a frame through the send decision: {kind:?}"
            );
        }
    }
}

#[cfg(test)]
mod failure_log_tests {
    use std::io;
    use std::sync::{Arc, Mutex};

    use tokio::sync::oneshot;
    use tracing::level_filters::LevelFilter;

    use super::{FailureLog, SendVerdict, log_failure};
    use crate::a2a::decided::Decided;

    #[derive(Clone)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .expect("the test is the only user of the buffer")
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// What a send that ended as not delivered writes to the log at warn level or above.
    async fn warnings_of_a_send_that_was_not_delivered(failure_log: FailureLog) -> String {
        let captured = Captured(Arc::default());
        let writer = captured.clone();
        let builder = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_max_level(LevelFilter::WARN);
        let subscriber = builder.with_ansi(false).finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let (verdict_tx, verdict_rx) = oneshot::channel();
        verdict_tx
            .send(SendVerdict::NotDelivered("unicast dial failed".to_owned()))
            .expect("the receiver is alive");
        log_failure(vec![Decided::decide(vec![verdict_rx], |_| {})], failure_log).await;
        let bytes = captured
            .0
            .lock()
            .expect("the test is the only user of the buffer")
            .clone();
        String::from_utf8(bytes).expect("the log is text")
    }

    #[tokio::test]
    async fn a_reader_ask_that_was_not_delivered_leaves_no_warning() {
        let log = warnings_of_a_send_that_was_not_delivered(FailureLog::Debug).await;
        assert_eq!(
            log, "",
            "a failed reader ask is a debug line, not a warning"
        );
    }

    #[tokio::test]
    async fn any_other_send_that_was_not_delivered_still_warns() {
        let log = warnings_of_a_send_that_was_not_delivered(FailureLog::Warn).await;
        assert!(
            log.contains("directed send did not end as delivered"),
            "a send with a person waiting for it is a warning: {log:?}"
        );
    }

    #[test]
    fn only_the_reader_ask_is_logged_at_debug() {
        assert_eq!(
            FailureLog::of("mesh/reader.get"),
            FailureLog::Debug,
            "the ask of `peers` is repeated by the next call, and no user waits for it"
        );
        for method in [
            "message/send",
            "tasks/get",
            "tasks/cancel",
            "shard/repair",
            "",
        ] {
            assert_eq!(
                FailureLog::of(method),
                FailureLog::Warn,
                "a send of {method:?} has a person or a task behind it"
            );
        }
    }
}

#[cfg(test)]
mod stamp_tests {
    use std::time::Instant;

    use habilis_network::protocol::{AuthorKey, MeshId, Nickname};
    use tokio::sync::oneshot;

    use super::{
        CallPeer, DispatchedCall, OwnSend, settle_dispatch, stamp_send_message, surface_own_send,
    };
    use crate::a2a::a2a_app::{A2aApp, A2aResponder, A2aWaiter};
    use crate::a2a::seq_ledger::SeqLedger;
    use crate::a2a::task_record::{self, TaskRole};
    use crate::a2a::tuning::{TASKS_CAP, TASKS_PER_PEER_CAP};
    use crate::a2a::{META_LABEL, TaskId, TaskState, node, wire};
    use crate::emission::{capture_events, simple_event};

    fn bob() -> CallPeer {
        CallPeer {
            key: AuthorKey::from([0xb0; 32]),
            name: Some(Nickname::from("bob")),
        }
    }

    fn send(message: &serde_json::Value) -> serde_json::Value {
        serde_json::json!({ "message": message })
    }

    /// The daemon of the initiator mints the id and opens the record before the request leaves.
    #[test]
    fn an_opening_gets_an_id_a_seq_of_one_and_a_submitted_record() {
        let mut app = A2aApp::new();
        let mut params = send(&serde_json::json!({
            "messageId": "m1",
            "metadata": { META_LABEL: "docs" },
        }));

        let opened = stamp_send_message(&mut params, &bob(), &mut app)
            .expect("an opening is admitted")
            .expect("an opening reports the task it made");

        assert_eq!(
            params["message"]["taskId"],
            opened.as_str(),
            "the minted id rides the message"
        );
        assert_eq!(
            params["message"]["metadata"]["mesh:seq"], 1,
            "the first message of a task carries seq 1"
        );
        let rec = &app.tasks[&opened];
        assert_eq!(
            rec.state(),
            TaskState::Submitted,
            "the record starts submitted"
        );
        assert_eq!(rec.role, TaskRole::Initiator, "this node opened it");
        assert_eq!(
            rec.label.as_deref(),
            Some("docs"),
            "the record keeps the label of the brief"
        );
        assert_eq!(rec.seqs.sent(), 1, "the record counts the opening");
    }

    /// A brief that names no label is named by its first line of text, on the record and on the
    /// message, so both task lists show what the task is rather than its id.
    #[test]
    fn a_brief_without_a_label_is_named_by_its_first_line() {
        let mut app = A2aApp::new();
        let mut params = send(&serde_json::json!({
            "messageId": "m1",
            "parts": [{ "text": "\n  Compute 10!\nReturn one number." }],
        }));

        let opened = stamp_send_message(&mut params, &bob(), &mut app)
            .expect("an opening is admitted")
            .expect("an opening reports the task it made");

        assert_eq!(
            app.tasks[&opened].label.as_deref(),
            Some("Compute 10!"),
            "the record takes the first line that has text"
        );
        assert_eq!(
            params["message"]["metadata"][META_LABEL], "Compute 10!",
            "the worker gets the same label"
        );
    }

    /// The sender's own brief lands on its ring the moment it leaves, as a `task` event to the
    /// worker, so its task list shows the task at once. It never wakes the agent or a plugin.
    #[test]
    fn a_sent_brief_surfaces_an_own_task_event_that_never_wakes() {
        let (out, mut events) = capture_events::capture_events();
        let mut app = A2aApp::new();
        app.output = out;
        let mut params = send(&serde_json::json!({
            "messageId": "m1",
            "role": "ROLE_USER",
            "parts": [{ "text": "Compute 10!" }],
        }));
        let opened = stamp_send_message(&mut params, &bob(), &mut app)
            .expect("an opening is admitted")
            .expect("an opening reports the task it made");

        surface_own_send(
            &OwnSend {
                mesh: &MeshId::from("test"),
                author: &Nickname::from("alice"),
                author_key: AuthorKey::from([0xa1; 32]),
                params: &params,
            },
            &app,
        );

        let event = events.try_recv().expect("the brief surfaced an event");
        let line = simple_event::event_json(&event)
            .expect("a task event is pollable, so it has a JSON line");
        let json: serde_json::Value =
            serde_json::from_str(&line).expect("event_json prints one JSON object");
        assert_eq!(
            (json["event"].as_str(), json["kind"].as_str()),
            (Some("task"), Some("message")),
            "the brief is a task message, the shape the task lists track"
        );
        assert_eq!(json["author"], "alice", "the sender is the author");
        assert_eq!(json["to"], "bob", "the worker is the addressee");
        assert_eq!(
            json["task_id"],
            opened.as_str(),
            "the row is keyed by the task the brief opened"
        );
        assert_eq!(
            json["state"], "submitted",
            "a brief the worker has not taken yet waits"
        );
        assert_eq!(
            json["label"], "Compute 10!",
            "the row shows the label the brief got"
        );
        assert!(!node::wakes(&event), "an own brief rings no bell");
        assert!(!node::pushes(&event), "an own brief is never pushed");
    }

    /// Each follow-up takes the next seq once the one before it was sent, and the record holds the
    /// last one sent.
    #[test]
    fn each_follow_up_takes_the_next_seq() {
        let mut app = A2aApp::new();
        let mut opening = send(&serde_json::json!({ "messageId": "m1" }));
        let task_id = stamp_send_message(&mut opening, &bob(), &mut app)
            .expect("an opening is admitted")
            .expect("an opening reports the task it made");

        for expected in [2, 3] {
            let mut follow_up = send(&serde_json::json!({
                "messageId": format!("m{expected}"),
                "taskId": task_id.as_str(),
            }));
            let opened = stamp_send_message(&mut follow_up, &bob(), &mut app)
                .expect("a follow-up on a held task is admitted");
            assert!(opened.is_none(), "a follow-up opens no task");
            assert_eq!(
                follow_up["message"]["metadata"]["mesh:seq"], expected,
                "the seq counts up"
            );
            task_record::note_follow_up_sent(
                &mut app.tasks,
                &task_id,
                &bob().key,
                (expected, Instant::now()),
            );
        }
        assert_eq!(
            app.tasks[&task_id].seqs.sent(),
            3,
            "the record holds the last seq sent"
        );
    }

    /// A seq is consumed by a leg that was sent: a follow-up whose send failed leaves the record
    /// where it was, and the next one takes the same seq.
    #[test]
    fn a_follow_up_that_was_not_sent_consumes_no_seq() {
        let mut app = A2aApp::new();
        let mut opening = send(&serde_json::json!({ "messageId": "m1" }));
        let task_id = stamp_send_message(&mut opening, &bob(), &mut app)
            .expect("an opening is admitted")
            .expect("an opening reports the task it made");
        let follow_up = serde_json::json!({ "messageId": "m2", "taskId": task_id.as_str() });

        let mut failed = send(&follow_up);
        stamp_send_message(&mut failed, &bob(), &mut app).expect("the follow-up is stamped");
        let mut retry = send(&follow_up);
        stamp_send_message(&mut retry, &bob(), &mut app).expect("the retry is stamped");

        assert_eq!(
            retry["message"]["metadata"]["mesh:seq"], 2,
            "a follow-up that never left gave its seq back"
        );
        assert_eq!(
            app.tasks[&task_id].seqs.sent(),
            1,
            "the record counts sent legs only"
        );
    }

    /// A counter at its end cannot take another follow-up: the call is refused, and the record
    /// stays as it was.
    #[test]
    fn a_follow_up_past_the_last_seq_is_refused() {
        let mut app = A2aApp::new();
        let mut opening = send(&serde_json::json!({ "messageId": "m1" }));
        let task_id = stamp_send_message(&mut opening, &bob(), &mut app)
            .expect("an opening is admitted")
            .expect("an opening reports the task it made");
        app.tasks
            .get_mut(&task_id)
            .expect("the opening made the record")
            .seqs = SeqLedger::at((u64::MAX, 0), 0);
        let mut follow_up =
            send(&serde_json::json!({ "messageId": "m2", "taskId": task_id.as_str() }));

        let error = stamp_send_message(&mut follow_up, &bob(), &mut app)
            .expect_err("a counter at its end has no next seq");

        assert_eq!(error.code, -32602, "the refusal is an invalid-params error");
        assert_eq!(
            app.tasks[&task_id].seqs.sent(),
            u64::MAX,
            "the record stays as it was"
        );
        assert!(
            follow_up["message"]["metadata"].is_null(),
            "the refused message is not stamped"
        );
    }

    /// A call whose request never left is answered at once, not at its deadline.
    #[test]
    fn a_call_whose_request_never_left_is_answered_at_once() {
        let mut app = A2aApp::new();
        let (reply_tx, mut reply_rx) = oneshot::channel();
        let corr = wire::corr_id("corr-failed");
        let parked = A2aWaiter {
            corr: corr.clone(),
            peer_key: bob().key,
            deadline: tokio::time::Instant::now() + std::time::Duration::from_mins(5),
            responder: A2aResponder::Typed(reply_tx),
            opening: None,
            mesh: MeshId::from("test"),
            follow_up: None,
        };
        assert!(
            app.register_a2a_waiter(parked).is_none(),
            "the registry has room for the call"
        );
        let call = DispatchedCall {
            method: "GetTask",
            peer_key: bob().key,
            corr: &corr,
            opening: None,
            seq: None,
        };

        settle_dispatch(
            Err(anyhow::anyhow!("no route")),
            &call,
            &serde_json::json!({}),
            &mut app,
        );

        let reply = reply_rx.try_recv().expect("the caller hears of it now");
        assert_eq!(reply["error"]["code"], -32603, "the send failed inside");
        assert!(app.a2a_waiters.is_empty(), "nothing waits for a reply");
    }

    /// A raw call that names an id this node holds no record for is refused here.
    #[test]
    fn a_follow_up_for_a_task_we_do_not_hold_is_refused() {
        let mut app = A2aApp::new();
        let mut params = send(&serde_json::json!({
            "messageId": "m1",
            "taskId": TaskId::random().as_str(),
        }));

        let error = stamp_send_message(&mut params, &bob(), &mut app)
            .expect_err("no record means no follow-up");

        assert_eq!(error.code, -32602, "the refusal is an invalid-params error");
        assert!(
            app.tasks.is_empty(),
            "a refused follow-up creates no record"
        );
    }

    /// A follow-up on a task of another peer is not ours to send to this one.
    #[test]
    fn a_follow_up_to_another_peer_than_the_workers_is_refused() {
        let mut app = A2aApp::new();
        let mut opening = send(&serde_json::json!({ "messageId": "m1" }));
        let task_id = stamp_send_message(&mut opening, &bob(), &mut app)
            .expect("an opening is admitted")
            .expect("an opening reports the task it made");
        let carol = CallPeer {
            key: AuthorKey::from([0xc0; 32]),
            name: Some(Nickname::from("carol")),
        };
        let mut follow_up = send(&serde_json::json!({
            "messageId": "m2",
            "taskId": task_id.as_str(),
        }));

        let error = stamp_send_message(&mut follow_up, &carol, &mut app)
            .expect_err("the task belongs to bob");

        assert_eq!(error.code, -32602, "the refusal is an invalid-params error");
        assert_eq!(
            app.tasks[&task_id].seqs.sent(),
            1,
            "the refused follow-up took no seq"
        );
    }

    /// The registry cap binds the initiator too: with every slot held by a task of another peer,
    /// an opening is refused at dispatch, and it leaves no record.
    #[test]
    fn an_opening_over_the_registry_cap_is_refused() {
        let mut app = A2aApp::new();
        for index in 0..TASKS_CAP {
            let mut bytes = [0xc0_u8; 32];
            bytes[..8].copy_from_slice(&u64::try_from(index).expect("the cap fits").to_le_bytes());
            let peer = CallPeer {
                key: AuthorKey::from(bytes),
                name: Some(Nickname::from("peer")),
            };
            let mut params = send(&serde_json::json!({ "messageId": "m" }));
            stamp_send_message(&mut params, &peer, &mut app)
                .expect("an opening under the registry cap is admitted");
        }
        let mut over = send(&serde_json::json!({ "messageId": "over" }));

        let error = stamp_send_message(&mut over, &bob(), &mut app)
            .expect_err("every slot of the registry is held");

        assert_eq!(error.code, -32004, "the refusal is the quota code");
        assert!(
            error.message.contains("maximum"),
            "the reason names the registry cap, got {}",
            error.message
        );
        assert_eq!(
            app.tasks.len(),
            TASKS_CAP,
            "the refused opening made no record"
        );
    }

    /// The per-peer quota binds the initiator too: an opening over it is refused at dispatch.
    #[test]
    fn an_opening_over_the_peer_quota_is_refused() {
        let mut app = A2aApp::new();
        for _ in 0..TASKS_PER_PEER_CAP {
            let mut params = send(&serde_json::json!({ "messageId": "m" }));
            stamp_send_message(&mut params, &bob(), &mut app)
                .expect("an opening under the quota is admitted");
        }
        let mut over = send(&serde_json::json!({ "messageId": "over" }));

        let error =
            stamp_send_message(&mut over, &bob(), &mut app).expect_err("the quota is spent");

        assert_eq!(error.code, -32004, "the refusal is the quota code");
        assert_eq!(
            app.tasks.len(),
            TASKS_PER_PEER_CAP,
            "the refused opening made no record"
        );
        assert!(
            over["message"]["taskId"].is_null(),
            "the refused message is not stamped"
        );
    }
}

#[cfg(test)]
mod no_record_tests {
    use habilis_network::protocol::{AuthorKey, Nickname};

    use crate::a2a::TaskId;
    use crate::a2a::a2a_app::A2aApp;
    use crate::a2a::task_phase::TaskEnd;
    use crate::a2a::task_record::{ClosedTask, OwedEnd, TaskRole};

    /// A worker that sends the end of a task its daemon already reaped learns that the task is
    /// over, not that it never existed, so it does not escalate a finished task to its user.
    #[test]
    fn a_reaped_task_says_how_it_ended() {
        let mut app = A2aApp::new();
        let reaped = TaskId::random();
        app.closed_tasks.insert(
            reaped.clone(),
            ClosedTask {
                peer_key: AuthorKey::from([0xb0; 32]),
                peer: Nickname::from("bob"),
                role: TaskRole::Initiator,
                end: TaskEnd::Completed,
                seq: 3,
                owed: OwedEnd::default(),
            },
        );
        let ended = super::no_record(&app, &reaped).to_string();
        assert!(ended.contains("already ended as completed"), "{ended}");
        let never = super::no_record(&app, &TaskId::random()).to_string();
        assert!(never.starts_with("unknown task"), "{never}");
    }
}

#[cfg(test)]
mod other_peers_task_tests {
    use habilis_network::protocol::{AuthorKey, Nickname};

    use crate::a2a::TaskId;
    use crate::a2a::a2a_app::A2aApp;
    use crate::a2a::rpc_error::PeerRef;
    use crate::a2a::task_phase::TaskEnd;
    use crate::a2a::task_record::{ClosedTask, OwedEnd, TaskRole};

    /// A reaped task still names its party, so a cancel sent to the wrong peer says whose task it
    /// is, as it does for a task that is still held, and the right name reaches the cancel.
    #[test]
    fn a_cancel_to_the_wrong_peer_of_a_reaped_task_names_its_party() {
        let mut app = A2aApp::new();
        let reaped = TaskId::random();
        app.closed_tasks.insert(
            reaped.clone(),
            ClosedTask {
                peer_key: AuthorKey::from([0xb0; 32]),
                peer: Nickname::from("bob"),
                role: TaskRole::Initiator,
                end: TaskEnd::Completed,
                seq: 3,
                owed: OwedEnd::default(),
            },
        );

        let refusal = super::other_peers_task(&app, &reaped, &PeerRef::Nickname("carol".into()))
            .expect("carol is not the party of the task");
        assert_eq!(refusal.code, -32602, "a wrong peer is a bad argument");
        assert!(
            refusal.message.contains("<bob>"),
            "the refusal names the party: {}",
            refusal.message
        );
        assert!(
            super::other_peers_task(&app, &reaped, &PeerRef::Nickname("bob".into())).is_none(),
            "the party's own name goes on to the cancel, which says the task is over"
        );
        assert!(
            super::other_peers_task(&app, &reaped, &PeerRef::Key(AuthorKey::from([0xc0; 32])))
                .is_some(),
            "another key is refused as well"
        );
        assert!(
            super::other_peers_task(&app, &reaped, &PeerRef::Key(AuthorKey::from([0xb0; 32])))
                .is_none(),
            "and the party's key goes on"
        );
    }
}

#[cfg(test)]
mod agent_leg_refusal_tests {
    use std::time::Instant;

    use habilis_network::ops::SendVerdict;
    use habilis_network::protocol::{
        AuthorKey, Identity, MeshId, Message, MessageBody, MessageKind, Nickname,
    };
    use tokio::sync::oneshot;

    use crate::a2a::a2a_app::{A2aApp, DeliveredLeg};
    use crate::a2a::approval_verdict::{ApprovalVerdict, ApprovedResult};
    use crate::a2a::status_update_params::StatusUpdateParams;
    use crate::a2a::task_phase::{PhaseLeg, TaskPhase, WorkWait};
    use crate::a2a::task_record::{self, TaskRecord, TaskRole};
    use crate::a2a::{TaskId, TaskState, Waiting, rpc_error, status_update_params, wire};

    fn app_with(role: TaskRole, phase: TaskPhase) -> (A2aApp, TaskId) {
        let mut app = A2aApp::new();
        let task_id = TaskId::random();
        let peer = (AuthorKey::from([0xb0; 32]), Nickname::from("bob"));
        app.tasks.insert(
            task_id.clone(),
            TaskRecord::open(peer, role, phase, Instant::now()),
        );
        (app, task_id)
    }

    fn sent(is_delivered: bool) -> SendVerdict {
        if is_delivered {
            SendVerdict::Delivered
        } else {
            SendVerdict::NotDelivered("no dial".to_owned())
        }
    }

    /// Queue a result of `task_id` as sent and waiting on its verdict; the sender gives it.
    fn queue_result(app: &mut A2aApp, task_id: &TaskId) -> oneshot::Sender<SendVerdict> {
        queue_result_with(app, task_id, 2)
    }

    fn queue_result_with(
        app: &mut A2aApp,
        task_id: &TaskId,
        seq: u64,
    ) -> oneshot::Sender<SendVerdict> {
        let mesh = MeshId::from("test");
        let artifact = status_update_params::artifact_update(&mesh, task_id, "the result", seq);
        let body =
            status_update_params::payload_body(&artifact).expect("an artifact update serializes");
        queue_leg(app, task_id, wire::ARTIFACT, body)
    }

    /// Queue leg 1 of the worker, a check-in.
    fn queue_checkin(app: &mut A2aApp, task_id: &TaskId) -> oneshot::Sender<SendVerdict> {
        queue_status(app, task_id, TaskState::Working, 1)
    }

    fn queue_status(
        app: &mut A2aApp,
        task_id: &TaskId,
        state: TaskState,
        seq: u64,
    ) -> oneshot::Sender<SendVerdict> {
        queue_status_with(app, task_id, state, serde_json::json!({ "mesh:seq": seq }))
    }

    fn queue_status_with(
        app: &mut A2aApp,
        task_id: &TaskId,
        state: TaskState,
        metadata: serde_json::Value,
    ) -> oneshot::Sender<SendVerdict> {
        let params = StatusUpdateParams::new(task_id, state)
            .with_note("builds")
            .with_metadata(metadata);
        let update = status_update_params::status_update(&MeshId::from("test"), params);
        let body = status_update_params::payload_body(&update)
            .expect("the update holds only text and numbers");
        queue_leg(app, task_id, wire::STATUS, body)
    }

    fn queue_leg(
        app: &mut A2aApp,
        task_id: &TaskId,
        tag: &'static str,
        body: MessageBody,
    ) -> oneshot::Sender<SendVerdict> {
        let frame = Message::new_frame(
            &MeshId::from("test"),
            &Nickname::from("alice"),
            MessageKind::App {
                tag: wire::app_tag(tag),
                to: Some(AuthorKey::from([0xb0; 32])),
                corr: None,
            },
            body,
        );
        let echo = frame.sign(&Identity::generate()).authored();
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

    /// A message of the initiator settles the worker's legs sent before it, but not one whose send
    /// already failed, which its agent heard of. An approval that names the result settles that one
    /// too. An approval with no name cannot say which result it means.
    #[test]
    fn a_failed_result_is_settled_only_by_an_approval() {
        for (approved, after) in [
            (None, TaskPhase::Working(WorkWait::Free)),
            (
                Some(ApprovedResult::Seq(1)),
                TaskPhase::Working(WorkWait::Free),
            ),
            (Some(ApprovedResult::Seq(2)), TaskPhase::InReview),
            (
                Some(ApprovedResult::Unnamed),
                TaskPhase::Working(WorkWait::Free),
            ),
        ] {
            let (mut app, task_id) =
                app_with(TaskRole::Receiver, TaskPhase::Working(WorkWait::Free));
            let verdict = queue_result(&mut app, &task_id);
            let _ = verdict.send(sent(false));
            app.settle_own_legs_of(&task_id, approved);
            assert_eq!(
                app.tasks[&task_id].phase, after,
                "a failed send never reached the initiator unless an approval names its result ({approved:?})"
            );
        }
    }

    /// How an approval is judged, by hand: `named` is 0 for an approval with no name. The queue is no
    /// input: a drain before the approval changes nothing.
    fn judged(
        is_delivered: bool,
        has_checkin: bool,
        has_ended: bool,
        named: u64,
    ) -> ApprovalVerdict {
        if has_ended {
            return ApprovalVerdict::Ended;
        }
        if has_checkin {
            return ApprovalVerdict::NoReview;
        }
        match (is_delivered, named) {
            (true, 0 | 2) | (false, 2) => ApprovalVerdict::Completes,
            (true, named) => ApprovalVerdict::OtherResult {
                named,
                in_review: 2,
            },
            (false, _) => ApprovalVerdict::NoReview,
        }
    }

    #[test]
    fn an_approval_is_judged_the_same_before_and_after_the_drain() {
        let verdicts = [
            sent(true),
            sent(false),
            SendVerdict::Unconfirmed("no answer".to_owned()),
        ];
        let cases = verdicts.iter().flat_map(|verdict| {
            (0..32_u64).map(move |bits| {
                let flags = [bits & 1 != 0, bits & 2 != 0, bits & 4 != 0];
                (verdict.clone(), flags, bits / 8)
            })
        });
        for (verdict, [has_checkin, has_ended, is_drained], named) in cases {
            let row = format!(
                "{verdict:?}, check-in {has_checkin}, end {has_ended}, drained {is_drained}, names {named}"
            );
            let is_delivered = verdict == SendVerdict::Delivered;
            let (mut app, task_id) =
                app_with(TaskRole::Receiver, TaskPhase::Working(WorkWait::Free));
            let _ = queue_result(&mut app, &task_id).send(verdict);
            if has_checkin {
                let _ = queue_status(&mut app, &task_id, TaskState::Working, 3).send(sent(true));
            }
            if has_ended {
                let _ = queue_status(&mut app, &task_id, TaskState::Failed, 4).send(sent(true));
            }
            if is_drained {
                app.drain_delivered_legs();
            }
            let approved = if named == 0 {
                ApprovedResult::Unnamed
            } else {
                ApprovedResult::Seq(named)
            };
            app.settle_own_legs_of(&task_id, Some(approved));
            let rec = &app.tasks[&task_id];
            assert_eq!(
                ApprovalVerdict::of(approved, rec.phase, rec.seqs.applied()),
                judged(is_delivered, has_checkin, has_ended, named),
                "{row}"
            );
        }
    }

    /// The initiator approves with no name while result 1 is in review. The better result 2 did not
    /// arrive, so nobody read it, and the task must not close on it.
    #[test]
    fn an_approval_with_no_name_means_the_result_in_review() {
        for is_drained in [false, true] {
            let (mut app, task_id) =
                app_with(TaskRole::Receiver, TaskPhase::Working(WorkWait::Free));
            let _ = queue_result_with(&mut app, &task_id, 1).send(sent(true));
            app.drain_delivered_legs();
            let _ = queue_result_with(&mut app, &task_id, 2).send(sent(false));
            if is_drained {
                app.drain_delivered_legs();
            }
            app.settle_own_legs_of(&task_id, Some(ApprovedResult::Unnamed));
            let rec = &app.tasks[&task_id];
            assert_eq!(
                (rec.phase, rec.seqs.applied()),
                (TaskPhase::InReview, 1),
                "the queue was drained before: {is_drained}"
            );
        }
    }

    /// The initiator can approve only the newest result, and none from before its request for changes.
    #[test]
    fn a_dropped_result_is_forgotten_with_the_next_one_and_with_a_new_message() {
        for (next_verdict, has_message) in [(Some(false), false), (Some(true), false), (None, true)]
        {
            let (mut app, task_id) =
                app_with(TaskRole::Receiver, TaskPhase::Working(WorkWait::Free));
            let _ = queue_result(&mut app, &task_id).send(sent(false));
            app.drain_delivered_legs();
            if let Some(verdict) = next_verdict {
                let _ = queue_result_with(&mut app, &task_id, 3).send(sent(verdict));
                app.drain_delivered_legs();
            }
            if has_message {
                app.settle_own_legs_of(&task_id, None);
            }
            let before = app.tasks[&task_id].phase;
            app.settle_own_legs_of(&task_id, Some(ApprovedResult::Seq(2)));
            assert_eq!(
                app.tasks[&task_id].phase, before,
                "result 2 is old: next {next_verdict:?}, message {has_message}"
            );
        }
    }

    /// The approval proved result 2, and then the task goes on: the next result names it.
    #[test]
    fn a_proven_result_is_named_by_the_next_one() {
        let (mut app, task_id) = app_with(TaskRole::Receiver, TaskPhase::Working(WorkWait::Free));
        let _ = queue_result(&mut app, &task_id).send(sent(false));
        assert_eq!(app.last_own_result(&task_id), 0, "its agent sends it again");
        app.settle_own_legs_of(&task_id, Some(ApprovedResult::Seq(2)));
        assert_eq!(app.last_own_result(&task_id), 2, "the initiator has it");
    }

    /// The next result names the one before it: also one whose send has no verdict yet, because it can
    /// still arrive, and not one whose send failed, because its agent sends the content again.
    #[test]
    fn a_result_names_the_last_one_that_the_peer_can_have() {
        for (verdict, expected) in [(None, 2), (Some(true), 2), (Some(false), 0)] {
            let (mut app, task_id) =
                app_with(TaskRole::Receiver, TaskPhase::Working(WorkWait::Free));
            assert_eq!(app.last_own_result(&task_id), 0, "no result left yet");
            let mut sender = Some(queue_result(&mut app, &task_id));
            if let Some((sender, verdict)) = sender.take_if(|_| verdict.is_some()).zip(verdict) {
                let _ = sender.send(sent(verdict));
            }
            assert_eq!(app.last_own_result(&task_id), expected, "{verdict:?}");
        }
    }

    /// A leg whose send is slow keeps the legs behind it in the queue, and each of them can have its
    /// verdict already. A failed one never reached the peer, so it is not named. To ask for the name does
    /// not use a verdict up: the settlement still finds it.
    #[test]
    fn a_result_behind_a_slow_leg_is_named_by_its_verdict() {
        for (verdict, approved, named, after) in [
            (true, None, 2, TaskPhase::InReview),
            (false, None, 0, TaskPhase::Working(WorkWait::Free)),
            (false, Some(ApprovedResult::Seq(2)), 0, TaskPhase::InReview),
        ] {
            let (mut app, task_id) =
                app_with(TaskRole::Receiver, TaskPhase::Working(WorkWait::Free));
            let _slow = queue_checkin(&mut app, &task_id);
            let sender = queue_result(&mut app, &task_id);
            assert_eq!(app.last_own_result(&task_id), 2, "it can still arrive");
            let _ = sender.send(sent(verdict));
            for read in 1..=2 {
                assert_eq!(
                    app.last_own_result(&task_id),
                    named,
                    "a send that ended with {verdict}, asked {read} times"
                );
            }
            app.settle_own_legs_of(&task_id, approved);
            assert_eq!(
                app.tasks[&task_id].phase, after,
                "the verdict {verdict} is still known, with {approved:?}"
            );
        }
    }

    /// The agent heard that its result failed and goes on with the work. The slow leg before the result
    /// must not keep the task in review for it.
    #[test]
    fn a_failed_result_behind_a_slow_leg_refuses_no_later_leg() {
        for (verdict, is_refused) in [(None, true), (Some(false), false)] {
            let (mut app, task_id) =
                app_with(TaskRole::Receiver, TaskPhase::Working(WorkWait::Free));
            let _slow = queue_checkin(&mut app, &task_id);
            let mut sender = Some(queue_result(&mut app, &task_id));
            if let Some((sender, verdict)) = sender.take_if(|_| verdict.is_some()).zip(verdict) {
                let _ = sender.send(sent(verdict));
            }
            assert_eq!(
                super::agent_leg_refusal(&mut app, &task_id, checkin()).is_some(),
                is_refused,
                "{verdict:?}"
            );
        }
    }

    /// The agent heard that its end failed and sends it again. The task is over on no side, so the slow
    /// leg before the end must not make this node say that it is.
    #[test]
    fn a_failed_end_behind_a_slow_leg_can_be_sent_again() {
        let (mut app, task_id) = app_with(TaskRole::Receiver, TaskPhase::Working(WorkWait::Free));
        let _slow = queue_checkin(&mut app, &task_id);
        let _ = queue_status(&mut app, &task_id, TaskState::Completed, 2).send(sent(false));
        let completed = task_record::status_phase_leg(TaskState::Completed, Waiting::Nobody);
        assert_eq!(
            super::agent_leg_refusal(&mut app, &task_id, completed).map(|why| why.to_string()),
            None,
            "the first copy never reached the peer"
        );
    }

    /// The worker ends the task before it hears that its result failed. Nobody knows whether the end
    /// arrived, so it counts, and the record must still name the result that this end named.
    #[test]
    fn an_end_keeps_the_name_of_a_result_that_failed_after_it() {
        for is_delivered in [false, true] {
            let (mut app, task_id) =
                app_with(TaskRole::Receiver, TaskPhase::Working(WorkWait::Free));
            let slow = queue_checkin(&mut app, &task_id);
            let result = queue_result(&mut app, &task_id);
            let last = app.last_own_result(&task_id);
            assert_eq!(last, 2, "the result can still arrive when the end leaves");
            let metadata = serde_json::json!({ "mesh:seq": 3, "mesh:prev_result": last });
            let end = queue_status_with(&mut app, &task_id, TaskState::Completed, metadata);
            let _ = end.send(SendVerdict::Unconfirmed("no answer".to_owned()));
            let _ = result.send(sent(is_delivered));
            let _ = slow.send(sent(true));
            app.drain_delivered_legs();

            let record = &app.tasks[&task_id];
            let answer = rpc_error::task_object(&task_id, record, &MeshId::from("test"));
            let shown = &answer["metadata"]["mesh:prev_result"];
            assert_eq!(
                shown, 2,
                "the peer would hear of no gap, the result arrived: {is_delivered}"
            );
        }
    }

    /// A worker whose end waits behind a slow leg.
    struct QueuedEnd {
        app: A2aApp,
        task_id: TaskId,
        can_arrive: bool,
        /// The verdict of the end, for the message of a failed assert.
        shown: String,
        /// A send ends without a verdict when its sender goes, so the open ones stay here.
        _open: Vec<oneshot::Sender<SendVerdict>>,
    }

    /// One worker for each verdict that the end can have while the slow leg waits.
    fn queued_ends() -> Vec<QueuedEnd> {
        let unknown = SendVerdict::Unconfirmed("no answer".to_owned());
        let verdicts = [
            (None, true),
            (Some(sent(true)), true),
            (Some(unknown), true),
            (Some(sent(false)), false),
        ];
        let queued = verdicts.map(|(verdict, can_arrive)| {
            let (mut app, task_id) =
                app_with(TaskRole::Receiver, TaskPhase::Working(WorkWait::Free));
            let mut open = vec![queue_checkin(&mut app, &task_id)];
            let sender = queue_status(&mut app, &task_id, TaskState::Completed, 2);
            let shown = format!("{verdict:?}");
            if let Some(verdict) = verdict {
                let _ = sender.send(verdict);
            } else {
                open.push(sender);
            }
            QueuedEnd {
                app,
                task_id,
                can_arrive,
                shown,
                _open: open,
            }
        });
        queued.into()
    }

    /// The peer never got a failed end, so the task is open on both sides.
    #[test]
    fn a_failed_end_behind_a_slow_leg_refuses_no_cancel() {
        for mut queued in queued_ends() {
            assert_eq!(
                rpc_error::cancel_refusal(&mut queued.app, &queued.task_id).is_some(),
                queued.can_arrive,
                "only an end that can arrive refuses a cancel, here with the verdict {}",
                queued.shown
            );
        }
    }

    /// The same for the sweep, which cancels a task whose peer is silent.
    #[test]
    fn a_failed_end_behind_a_slow_leg_holds_no_task_from_the_sweep() {
        for mut queued in queued_ends() {
            assert_eq!(
                queued.app.held_from_sweep().contains(&queued.task_id),
                queued.can_arrive,
                "only an end that can arrive holds the task, here with the verdict {}",
                queued.shown
            );
        }
    }

    /// The peer can hold an end whose outcome is unknown. A result with an unknown outcome is sent again
    /// by its agent, which heard so. A slow leg before them changes neither rule.
    #[test]
    fn behind_a_slow_leg_only_an_end_counts_with_an_unknown_outcome() {
        let unknown = || SendVerdict::Unconfirmed("no answer".to_owned());
        let completed = task_record::status_phase_leg(TaskState::Completed, Waiting::Nobody);

        let (mut app, task_id) = app_with(TaskRole::Receiver, TaskPhase::Working(WorkWait::Free));
        let _slow = queue_checkin(&mut app, &task_id);
        let _ = queue_status(&mut app, &task_id, TaskState::Completed, 2).send(unknown());
        for read in 1..=2 {
            assert!(
                super::agent_leg_refusal(&mut app, &task_id, completed).is_some(),
                "a second end could differ from the one that the peer holds, asked {read} times"
            );
            assert!(
                app.ends_in_queue().contains(&task_id),
                "a cancel would follow the end, asked {read} times"
            );
        }

        let (mut other, other_id) =
            app_with(TaskRole::Receiver, TaskPhase::Working(WorkWait::Free));
        let _slow_too = queue_checkin(&mut other, &other_id);
        let _ = queue_result(&mut other, &other_id).send(unknown());
        assert_eq!(
            other.last_own_result(&other_id),
            0,
            "its agent sends it again"
        );
    }

    /// The same queue, when the slow leg arrives: the record takes the result only if it arrived too, and
    /// the read before it changes nothing.
    #[test]
    fn a_result_enters_the_record_by_its_verdict_once_the_slow_leg_arrives() {
        for (verdict, named, after) in [
            (true, 2, TaskPhase::InReview),
            (false, 0, TaskPhase::Working(WorkWait::Free)),
        ] {
            let (mut app, task_id) =
                app_with(TaskRole::Receiver, TaskPhase::Working(WorkWait::Free));
            let slow = queue_checkin(&mut app, &task_id);
            let _ = queue_result(&mut app, &task_id).send(sent(verdict));
            assert_eq!(app.last_own_result(&task_id), named, "the slow leg waits");
            let _ = slow.send(sent(true));
            assert_eq!(app.last_own_result(&task_id), named, "the slow leg arrived");
            assert_eq!(app.own_legs_len(), 0, "nothing waits any more");
            assert_eq!(
                app.tasks[&task_id].phase, after,
                "the record holds what the peer got"
            );
        }
    }

    fn checkin() -> PhaseLeg {
        task_record::status_phase_leg(TaskState::Working, Waiting::Nobody)
    }

    /// The result that a worker sends in one turn with a status leg after it is still waiting on
    /// its delivery when the status leg is asked for: the record has not taken it in yet, and the
    /// guard must still see the task in review.
    #[test]
    fn a_result_still_in_flight_refuses_the_status_sent_after_it() {
        let (mut app, task_id) = app_with(TaskRole::Receiver, TaskPhase::Working(WorkWait::Free));
        // The sender is held, so the leg stays in flight.
        let _held = queue_result(&mut app, &task_id);

        assert_eq!(
            app.tasks[&task_id].phase,
            TaskPhase::Working(WorkWait::Free),
            "the record takes the result only once the initiator has it"
        );
        let refused =
            super::agent_leg_refusal(&mut app, &task_id, checkin()).map(|error| error.to_string());
        assert!(
            refused
                .as_deref()
                .is_some_and(|why| why.contains("waits on the initiator's review")),
            "{refused:?}"
        );
        let question = task_record::status_phase_leg(TaskState::InputRequired, Waiting::Nobody);
        assert!(
            super::agent_leg_refusal(&mut app, &task_id, question).is_some(),
            "nor a question"
        );
        assert!(
            super::agent_leg_refusal(&mut app, &task_id, PhaseLeg::Result).is_none(),
            "a new result replaces the one in review"
        );
        let failed = task_record::status_phase_leg(TaskState::Failed, Waiting::Nobody);
        assert!(
            super::agent_leg_refusal(&mut app, &task_id, failed).is_none(),
            "an end is the worker's to send"
        );
    }

    /// The initiator's agent answers with `a2a_call`: a worker's leg on a task it opened is sent to
    /// no one, so it is refused with the tool that does the job.
    #[test]
    fn a_worker_leg_on_a_task_this_node_opened_is_refused() {
        let (mut app, task_id) = app_with(TaskRole::Initiator, TaskPhase::Working(WorkWait::Free));
        let refused =
            super::agent_leg_refusal(&mut app, &task_id, checkin()).map(|error| error.to_string());
        assert!(
            refused
                .as_deref()
                .is_some_and(|why| why.contains("is one you opened")),
            "{refused:?}"
        );
    }

    /// A task that ended takes nothing more, and a completion after the approval's completion
    /// says that the task is done rather than that something failed.
    #[test]
    fn an_ended_task_refuses_every_leg_and_names_how_it_ended() {
        let completed = task_record::status_phase_leg(TaskState::Completed, Waiting::Nobody);
        let (mut app, task_id) = app_with(
            TaskRole::Receiver,
            TaskPhase::of_state(TaskState::Completed),
        );
        let again =
            super::agent_leg_refusal(&mut app, &task_id, completed).map(|error| error.to_string());
        assert!(
            again
                .as_deref()
                .is_some_and(|why| why.contains("already completed")),
            "{again:?}"
        );
        assert!(
            super::agent_leg_refusal(&mut app, &task_id, PhaseLeg::Result).is_some(),
            "no result after the end"
        );
    }
}

#[cfg(test)]
mod unconfirmed_leg_tests {
    use std::collections::HashMap;
    use std::time::Instant;

    use habilis_network::ops::{PendingSend, SendVerdict};
    use habilis_network::protocol::messages::Authored;
    use habilis_network::protocol::{Identity, MeshId, Message, MessageKind, Nickname};
    use tokio::sync::oneshot;

    use crate::a2a::a2a_app::A2aApp;
    use crate::a2a::approval_verdict::{ApprovalVerdict, ApprovedResult};
    use crate::a2a::decided::Decided;
    use crate::a2a::extensions::META_SEQ;
    use crate::a2a::task_phase::{TaskPhase, WorkWait};
    use crate::a2a::task_record::{self, IngestLegParams, TaskRecord, TaskRole};
    use crate::a2a::{TaskId, TaskState, Waiting, status_update_params, wire};

    /// A leg on its way: the test gives the verdict, and the agent hears the answer.
    struct InFlight {
        echo: Authored,
        verdict: oneshot::Sender<SendVerdict>,
        answer: oneshot::Receiver<anyhow::Result<Authored>>,
    }

    /// 1 task with the record of its worker and the record of its initiator.
    struct BothRecords {
        task_id: TaskId,
        worker: Identity,
        initiator: Identity,
        worker_app: A2aApp,
        initiator_tasks: HashMap<TaskId, TaskRecord>,
        last_seq: u64,
    }

    impl BothRecords {
        fn in_phase(phase: TaskPhase) -> Self {
            let (worker, initiator) = (Identity::generate(), Identity::generate());
            let task_id = TaskId::random();
            let now = Instant::now();
            let of_worker = TaskRecord::open(
                (initiator.author_key(), Nickname::from("bob")),
                TaskRole::Receiver,
                phase,
                now,
            );
            let of_initiator = TaskRecord::open(
                (worker.author_key(), Nickname::from("alice")),
                TaskRole::Initiator,
                phase,
                now,
            );
            let mut worker_app = A2aApp::new();
            worker_app.tasks.insert(task_id.clone(), of_worker);
            Self {
                initiator_tasks: HashMap::from([(task_id.clone(), of_initiator)]),
                task_id,
                worker,
                initiator,
                worker_app,
                last_seq: 0,
            }
        }

        /// The agent sends a status: the refusal, or the leg on its way.
        fn send(&mut self, state: TaskState) -> Result<InFlight, String> {
            let leg = task_record::status_phase_leg(state, Waiting::Nobody);
            if let Some(why) = super::agent_leg_refusal(&mut self.worker_app, &self.task_id, leg) {
                return Err(why.to_string());
            }
            self.last_seq += 1;
            let mesh = MeshId::from("test");
            let params = status_update_params::StatusUpdateParams::new(&self.task_id, state)
                .with_metadata(serde_json::json!({ META_SEQ: self.last_seq }));
            let update = status_update_params::status_update(&mesh, params);
            let kind = MessageKind::App {
                tag: wire::app_tag(wire::STATUS),
                to: Some(self.initiator.author_key()),
                corr: None,
            };
            let body = status_update_params::payload_body(&update).expect("a status serializes");
            let frame = Message::new_frame(&mesh, &Nickname::from("alice"), kind, body);
            let echo = frame.sign(&self.worker).authored();
            let (verdict, raw): (_, PendingSend) = oneshot::channel();
            let own_leg = super::OwnLeg {
                echo: echo.clone(),
                task_id: Some(&self.task_id),
            };
            let decided = Decided::decide(vec![raw], |_| {});
            let pending =
                super::ingest_own_leg_when_sent(&mut self.worker_app, own_leg, vec![decided]);
            let (response, answer) = oneshot::channel();
            super::answer_when_sent(Ok((echo.clone(), pending)), response);
            Ok(InFlight {
                echo,
                verdict,
                answer,
            })
        }

        /// The send of `leg` ends: whether the agent heard OK.
        async fn settle(&mut self, leg: InFlight, delivered: bool) -> bool {
            let verdict = if delivered {
                SendVerdict::Delivered
            } else {
                SendVerdict::NotDelivered("dial failed".to_owned())
            };
            leg.verdict.send(verdict).expect("the send still waits");
            let heard_ok = leg.answer.await.expect("each send is answered").is_ok();
            self.worker_app.drain_delivered_legs();
            if delivered {
                let params = IngestLegParams {
                    frame: &leg.echo,
                    task_id: &self.task_id,
                    mine: false,
                    now: Instant::now(),
                };
                task_record::ingest(&mut self.initiator_tasks, params);
            }
            heard_ok
        }

        /// The state in the record of the worker and in the record of the initiator.
        fn states(&self) -> (TaskState, TaskState) {
            (
                self.worker_app.tasks[&self.task_id].state(),
                self.initiator_tasks[&self.task_id].state(),
            )
        }
    }

    /// The worker sent result 1, its send ended, and then the initiator approves result 1. A node of
    /// this version names only a result that it holds, so it arrived, whatever the send said.
    #[tokio::test]
    async fn an_approval_proves_a_result_whose_send_went_wrong() {
        let expected = ApprovalVerdict::Completes;
        let no_watcher = |_: &_| {};
        for verdict in [
            SendVerdict::Delivered,
            SendVerdict::NotDelivered("dial failed".to_owned()),
            SendVerdict::Unconfirmed("no answer".to_owned()),
        ] {
            let mut task = BothRecords::in_phase(TaskPhase::Working(WorkWait::Free));
            let mesh = MeshId::from("test");
            let update =
                status_update_params::artifact_update(&mesh, &task.task_id, "the result", 1);
            let kind = MessageKind::App {
                tag: wire::app_tag(wire::ARTIFACT),
                to: Some(task.initiator.author_key()),
                corr: None,
            };
            let body = status_update_params::payload_body(&update).expect("a result serializes");
            let frame = Message::new_frame(&mesh, &Nickname::from("alice"), kind, body);
            let echo = frame.sign(&task.worker).authored();
            let (sender, raw): (_, PendingSend) = oneshot::channel();
            let own_leg = super::OwnLeg {
                echo: echo.clone(),
                task_id: Some(&task.task_id),
            };
            let decided = Decided::decide(vec![raw], no_watcher);
            let pending =
                super::ingest_own_leg_when_sent(&mut task.worker_app, own_leg, vec![decided]);
            let (response, answer) = oneshot::channel();
            super::answer_when_sent(Ok((echo, pending)), response);
            let row = format!("{verdict:?}");
            sender.send(verdict).expect("the send still waits");
            let _heard = answer.await.expect("each send is answered");
            task.worker_app.drain_delivered_legs();

            let approved = ApprovedResult::Seq(1);
            let task_id = task.task_id.clone();
            task.worker_app.settle_own_legs_of(&task_id, Some(approved));
            let rec = &task.worker_app.tasks[&task_id];
            assert_eq!(
                ApprovalVerdict::of(approved, rec.phase, rec.seqs.applied()),
                expected,
                "the initiator read the result, and its approval is judged on this record: {row}"
            );
        }
    }

    /// The agent sends `legs` and then a rejection, all before the first verdict. A rejection that
    /// goes out must end both records, and one that cannot is refused.
    async fn a_rejection_is_refused_or_ends_both_records(
        phase: TaskPhase,
        legs: &[(TaskState, bool)],
    ) {
        let mut task = BothRecords::in_phase(phase);
        let mut on_the_way = Vec::new();
        for (state, delivered) in legs {
            let leg = task.send(*state).expect("the task takes the leg");
            on_the_way.push((leg, *delivered));
        }
        let rejection = match task.send(TaskState::Rejected) {
            Ok(leg) => leg,
            Err(why) => {
                assert!(why.contains("is not confirmed yet"), "{why}");
                return;
            }
        };
        for (leg, delivered) in on_the_way {
            task.settle(leg, delivered).await;
        }
        let heard_ok = task.settle(rejection, true).await;
        assert_eq!(
            (heard_ok, task.states()),
            (true, (TaskState::Rejected, TaskState::Rejected)),
            "(the agent heard OK, (worker, initiator))"
        );
    }

    #[tokio::test]
    async fn a_rejection_behind_a_lost_checkin_on_an_asked_task() {
        let legs = [(TaskState::Working, false)];
        a_rejection_is_refused_or_ends_both_records(TaskPhase::Asked, &legs).await;
    }

    #[tokio::test]
    async fn a_rejection_behind_3_legs_of_which_only_the_question_arrives() {
        let legs = [
            (TaskState::Working, false),
            (TaskState::InputRequired, true),
            (TaskState::Working, false),
        ];
        let working = TaskPhase::Working(WorkWait::Free);
        a_rejection_is_refused_or_ends_both_records(working, &legs).await;
    }

    /// The error asks the agent to send again, so the second send must work.
    #[tokio::test]
    async fn a_rejection_sent_again_after_the_verdict_ends_both_records() {
        let mut task = BothRecords::in_phase(TaskPhase::Asked);
        let checkin = task
            .send(TaskState::Working)
            .expect("a check-in answers for the question");
        let refused = task.send(TaskState::Rejected).err();
        assert!(refused.is_some(), "the check-in has no verdict yet");

        task.settle(checkin, true).await;
        let rejection = task
            .send(TaskState::Rejected)
            .expect("the check-in arrived, so the task works");
        let heard_ok = task.settle(rejection, true).await;

        assert_eq!(
            (heard_ok, task.states()),
            (true, (TaskState::Rejected, TaskState::Rejected)),
            "(the agent heard OK, (worker, initiator))"
        );
    }

    /// While 1 check-in is open, the task can still leave the question. Once each one failed, the
    /// peer still waits for its answer, and only a new leg helps: the refusal must not say "wait".
    #[tokio::test]
    async fn a_rejection_behind_2_checkins_that_fail_gets_the_refusal_of_a_question() {
        let mut task = BothRecords::in_phase(TaskPhase::Asked);
        let first = task
            .send(TaskState::Working)
            .expect("a check-in answers for the question");
        let second = task
            .send(TaskState::Working)
            .expect("a check-in can follow a check-in");

        assert!(!task.settle(first, false).await, "the send failed");
        let behind_the_second = task.send(TaskState::Rejected).err().unwrap_or_default();
        assert!(
            behind_the_second.contains("is not confirmed yet"),
            "the second check-in can still arrive: {behind_the_second:?}"
        );

        assert!(!task.settle(second, false).await, "the send failed");
        assert_eq!(
            task.states(),
            (TaskState::InputRequired, TaskState::InputRequired),
            "the peer still has the question, so the refusal below is true for it too"
        );
        let on_the_question = task.send(TaskState::Rejected).err().unwrap_or_default();
        assert!(
            on_the_question.contains("takes no rejection"),
            "no check-in is left to wait for: {on_the_question:?}"
        );
        assert!(
            task.send(TaskState::Failed).is_ok(),
            "the way out that the refusal names"
        );
    }

    /// A worker that declines right after its first check-in must not wait for the verdict.
    #[tokio::test]
    async fn a_rejection_behind_a_checkin_on_an_offer_goes_out_at_once() {
        for checkin_arrives in [true, false] {
            let mut task = BothRecords::in_phase(TaskPhase::Offered);
            let checkin = task.send(TaskState::Working).expect("an offer is taken up");
            let rejection = task
                .send(TaskState::Rejected)
                .expect("no phase that the task can reach refuses it");
            task.settle(checkin, checkin_arrives).await;
            let heard_ok = task.settle(rejection, true).await;
            assert_eq!(
                (heard_ok, task.states()),
                (true, (TaskState::Rejected, TaskState::Rejected)),
                "the check-in arrives: {checkin_arrives}"
            );
        }
    }
}

#[cfg(test)]
mod approval_tests {
    use std::time::Instant;

    use habilis_network::protocol::{AuthorKey, MeshId, Nickname};
    use tokio::sync::oneshot;

    use super::{CallPeer, stamp_send_message};
    use crate::a2a::a2a_app::{A2aApp, A2aResponder, A2aWaiter, FollowUp};
    use crate::a2a::rpc_error::PeerRef;
    use crate::a2a::task_phase::{TaskEnd, TaskPhase};
    use crate::a2a::task_record::{
        self, ClosedTask, OwedEnd, ReconcileParams, Snapshot, TaskRecord, TaskRole,
    };
    use crate::a2a::{TaskId, TaskState, Waiting, node, wire};

    fn bob() -> CallPeer {
        CallPeer {
            key: AuthorKey::from([0xb0; 32]),
            name: Some(Nickname::from("bob")),
        }
    }

    fn opened(phase: TaskPhase) -> (A2aApp, TaskId) {
        let mut app = A2aApp::new();
        let task_id = TaskId::random();
        let peer = (AuthorKey::from([0xb0; 32]), Nickname::from("bob"));
        let mut rec = TaskRecord::open(peer, TaskRole::Initiator, phase, Instant::now());
        // A task gets into review only with a result.
        rec.seqs.take_in_result(1, None);
        app.tasks.insert(task_id.clone(), rec);
        (app, task_id)
    }

    /// Result 2 crosses the approval of result 1 on the way. The worker must refuse the approval,
    /// and the next approval, which means result 2, must pass.
    #[test]
    fn an_approval_that_crosses_result_2_is_refused_and_the_next_one_passes() {
        let (mut initiator, task_id) = opened(TaskPhase::InReview);
        let mut worker = A2aApp::new();
        let alice = AuthorKey::from([0xa1; 32]);
        let mut served = TaskRecord::open(
            (alice, Nickname::from("alice")),
            TaskRole::Receiver,
            TaskPhase::InReview,
            Instant::now(),
        );
        served.seqs.apply(2);
        worker.tasks.insert(task_id.clone(), served);
        let send = |app: &mut A2aApp| {
            let mut params = approval(&task_id);
            params["message"]["messageId"] = TaskId::random().as_str().into();
            params["message"]["role"] = "ROLE_USER".into();
            params["message"]["parts"] = serde_json::json!([{ "text": "approved" }]);
            stamp_send_message(&mut params, &bob(), app).expect("the initiator holds a result");
            let message: crate::a2a::Message = serde_json::from_value(params["message"].take())
                .expect("the stamped message is an A2A message");
            node::approval_refusal(&worker, &message, &alice)
        };

        assert!(
            send(&mut initiator).is_some(),
            "the approval of result 1 would close the task on result 2"
        );
        initiator
            .tasks
            .get_mut(&task_id)
            .expect("the test opened this task")
            .seqs
            .take_in_result(2, None);
        assert!(
            send(&mut initiator).is_none(),
            "the initiator read result 2 and approves it"
        );
    }

    fn approval(task_id: &TaskId) -> serde_json::Value {
        serde_json::json!({ "message": {
            "messageId": "m-approve",
            "taskId": task_id.as_str(),
            "metadata": { "mesh:approve": true },
        }})
    }

    /// An approval whose answer was lost leaves this node approved with nothing to show for it:
    /// the approval can be sent again, and only a result in review or an approved one takes it.
    #[test]
    fn an_approval_goes_out_from_review_and_again_from_approved_and_from_nowhere_else() {
        for (phase, admitted) in [
            (TaskPhase::InReview, true),
            (TaskPhase::Approved, true),
            (TaskPhase::Asked, false),
            (TaskPhase::of_state(TaskState::Working), false),
        ] {
            let (mut app, task_id) = opened(phase);
            let mut params = approval(&task_id);
            let stamped = stamp_send_message(&mut params, &bob(), &mut app);
            assert_eq!(stamped.is_ok(), admitted, "{phase:?}");
        }
    }

    /// A snapshot can show a result in review that never arrived. An approval would then close the
    /// task on a result that the agent did not see, also when it approved an older one before.
    #[test]
    fn an_approval_waits_for_the_missing_result() {
        for before in [TaskPhase::of_state(TaskState::Working), TaskPhase::Approved] {
            let (mut app, task_id) = opened(before);
            let gap = task_record::reconcile_initiator(
                &mut app.tasks,
                ReconcileParams {
                    task_id: &task_id,
                    peer_key: &AuthorKey::from([0xb0; 32]),
                    snapshot: Snapshot {
                        state: TaskState::InputRequired,
                        seq: Some(3),
                        progress: None,
                        text: None,
                        waiting: Waiting::Nobody,
                        review: true,
                        last_result: None,
                    },
                    now: Instant::now(),
                    answers_latest: false,
                },
            );
            assert!(gap.is_some(), "the agent hears that the result was lost");

            let refused = stamp_send_message(&mut approval(&task_id), &bob(), &mut app)
                .expect_err("the agent has no result to approve");
            assert!(
                refused.message.contains("result with seq 3")
                    && refused.message.contains("after the result with seq 1"),
                "the refusal says how to go on: {}",
                refused.message
            );
            let mut follow_up = approval(&task_id);
            follow_up["message"]["metadata"] = serde_json::json!({});
            assert!(
                stamp_send_message(&mut follow_up, &bob(), &mut app).is_ok(),
                "the way out is a follow-up, so it must go"
            );
        }
    }

    /// The refusal names what is missing, so the agent has the sign. The next result is then the answer
    /// to it, and the beat tells of nothing a second time.
    #[test]
    fn a_refused_approval_is_the_sign_of_the_missing_result() {
        let (mut app, task_id) = opened(TaskPhase::InReview);
        let rec = app
            .tasks
            .get_mut(&task_id)
            .expect("the test opened this task");
        rec.seqs.take_in_result(3, Some(2));
        assert!(
            stamp_send_message(&mut approval(&task_id), &bob(), &mut app).is_err(),
            "result 2 is missing"
        );
        let kept = app
            .tasks
            .get_mut(&task_id)
            .expect("a refusal keeps the record");
        assert_eq!(
            kept.seqs.tell_results(),
            None,
            "the beat would say it again"
        );
        kept.seqs.take_in_result(4, Some(3));
        let mut approved = approval(&task_id);
        assert!(
            stamp_send_message(&mut approved, &bob(), &mut app).is_ok(),
            "the worker answered after the refusal"
        );
    }

    /// The phase machine keeps a review for a message of the worker. No such message may go out: the
    /// last seq of a worker in review must be that of its result, or the initiator misses the wrong
    /// leg.
    #[test]
    fn a_worker_sends_no_message_into_a_task_that_it_serves() {
        let (mut app, task_id) = opened(TaskPhase::InReview);
        app.tasks
            .get_mut(&task_id)
            .expect("the test opened this task")
            .role = TaskRole::Receiver;
        let mut note = approval(&task_id);
        note["message"]["metadata"] = serde_json::json!({});
        assert!(
            stamp_send_message(&mut note, &bob(), &mut app).is_err(),
            "only the initiator sends messages into a task"
        );
    }

    #[test]
    fn after_a_left_the_approval_can_go_out_again_with_the_next_seq() {
        let (mut app, task_id) = opened(TaskPhase::InReview);
        task_record::note_follow_up_sent(&mut app.tasks, &task_id, &bob().key, (1, Instant::now()));
        task_record::note_approval_sent(&mut app.tasks, &task_id);
        let (responder, mut answer) = oneshot::channel();
        app.a2a_waiters.push(A2aWaiter {
            corr: wire::corr_id("approval"),
            peer_key: bob().key,
            deadline: tokio::time::Instant::now() + std::time::Duration::from_mins(5),
            responder: A2aResponder::Typed(responder),
            opening: None,
            mesh: MeshId::from("test"),
            follow_up: Some(FollowUp {
                task_id: task_id.clone(),
                seq: 1,
                approves: true,
            }),
        });

        app.peer_left((&bob().key, &Nickname::from("bob")));

        let answer = answer.try_recv().expect("the call is over");
        assert!(
            answer["error"]["message"]
                .as_str()
                .is_some_and(|text| text.ends_with("send the approval again if no end comes")),
            "the agent of the initiator must learn what to do: {answer}"
        );
        assert_eq!(
            app.tasks[&task_id].phase,
            TaskPhase::Approved,
            "the Left says nothing about the result"
        );
        let mut again = approval(&task_id);
        let stamped = stamp_send_message(&mut again, &bob(), &mut app);
        assert!(stamped.is_ok(), "the record still takes an approval");
        assert_eq!(
            again["message"]["metadata"]["mesh:seq"], 2,
            "a worker that returns takes it as news"
        );
    }

    /// An approval of a task that already completed asks for the end it has: the call is answered
    /// with the task and nothing is sent, on a live record and on a reaped one.
    #[test]
    fn an_approval_of_a_completed_task_is_answered_with_it() {
        let mesh = MeshId::from("test");
        let bob = PeerRef::Nickname(Nickname::from("bob"));
        let (app, task_id) = opened(TaskPhase::Ended(TaskEnd::Completed));
        let answer = super::completed_approval(&app, &approval(&task_id), &bob, &mesh);
        assert_eq!(
            answer
                .as_ref()
                .map(|answer| answer["task"]["status"]["state"].clone()),
            Some(serde_json::json!("TASK_STATE_COMPLETED")),
            "{answer:?}"
        );

        let (mut reaped, gone) = opened(TaskPhase::InReview);
        reaped.tasks.remove(&gone);
        reaped.closed_tasks.insert(
            gone.clone(),
            ClosedTask {
                peer_key: AuthorKey::from([0xb0; 32]),
                peer: Nickname::from("bob"),
                role: TaskRole::Initiator,
                end: TaskEnd::Completed,
                seq: 4,
                owed: OwedEnd::default(),
            },
        );
        let reaped_answer = super::completed_approval(&reaped, &approval(&gone), &bob, &mesh);
        assert_eq!(
            reaped_answer.map(|end| end["task"]["metadata"]["mesh:seq"].clone()),
            Some(serde_json::json!(4)),
            "a reaped completed task answers too, with the seq of its end"
        );

        let (in_review, open) = opened(TaskPhase::InReview);
        assert!(
            super::completed_approval(&in_review, &approval(&open), &bob, &mesh).is_none(),
            "an approval of a result in review goes to the worker"
        );
        let (failed, ended) = opened(TaskPhase::Ended(TaskEnd::Failed));
        assert!(
            super::completed_approval(&failed, &approval(&ended), &bob, &mesh).is_none(),
            "a failed task did not end as the approval asks"
        );
    }
}

#[cfg(test)]
mod own_end_tests {
    use std::time::{Duration, Instant};

    use habilis_network::ops::SendVerdict;
    use habilis_network::protocol::{
        AppFrameParams, Identity, MeshId, Message, MessageBody, Nickname,
    };
    use tokio::sync::oneshot;

    use crate::a2a::a2a_app::A2aApp;
    use crate::a2a::decided::{Decided, first_verdict};
    use crate::a2a::task_phase::{TaskEnd, TaskPhase};
    use crate::a2a::task_record::{self, TaskRecord, TaskRole};
    use crate::a2a::{TaskId, TaskState, status_update_params, wire};

    const TIMEOUT: Duration = Duration::from_secs(120);

    fn unconfirmed() -> SendVerdict {
        SendVerdict::Unconfirmed("no answer".to_owned())
    }

    /// A worker that sent `state`, and whose send gave `outcome`.
    async fn worker_after(
        state: TaskState,
        outcome: SendVerdict,
    ) -> (A2aApp, TaskId, Identity, String) {
        let peer = Identity::generate();
        let task_id = TaskId::random();
        let mut app = A2aApp::new();
        let record = TaskRecord::open(
            (peer.author_key(), Nickname::from("calm-otter")),
            TaskRole::Receiver,
            TaskPhase::Offered,
            Instant::now(),
        );
        app.tasks.insert(task_id.clone(), record);
        let mesh = MeshId::from("test");
        let payload = status_update_params::status_update(
            &mesh,
            status_update_params::StatusUpdateParams::new(&task_id, state)
                .with_note("the disk is full"),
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
        let (verdict_tx, verdict_rx) = oneshot::channel();
        verdict_tx
            .send(outcome.clone())
            .expect("the receiver is held");
        let pending = super::ingest_own_leg_when_sent(
            &mut app,
            super::OwnLeg {
                echo,
                task_id: Some(&task_id),
            },
            vec![Decided::decide(vec![verdict_rx], |_| {})],
        );
        let heard = first_verdict(pending).await;
        assert!(
            heard.to_string().starts_with(&outcome.to_string()),
            "clients read the start of the answer"
        );
        (app, task_id, peer, heard.to_string())
    }

    #[tokio::test]
    async fn an_end_that_is_not_confirmed_stays_the_end_through_the_sweep_and_a_left() {
        for (state, end) in [
            (TaskState::Completed, TaskEnd::Completed),
            (TaskState::Failed, TaskEnd::Failed),
            (TaskState::Rejected, TaskEnd::Rejected),
        ] {
            let (mut swept, task_id, ..) = worker_after(state, unconfirmed()).await;
            swept.drain_delivered_legs();
            let ending = swept.ends_in_queue();

            let (expired, _) = task_record::sweep_registry(
                &mut swept.tasks,
                &mut swept.closed_tasks,
                Instant::now() + TIMEOUT * 2,
                (TIMEOUT, &ending),
            );

            assert!(expired.is_empty(), "{state:?}: the sweep sends no cancel");
            assert_eq!(
                swept.closed_tasks.get(&task_id).map(|closed| closed.end),
                Some(end),
                "the sweep reaps the record of an ended task, with the end that was sent"
            );

            let (mut left, left_task, peer, _) = worker_after(state, unconfirmed()).await;
            left.peer_left((&peer.author_key(), &Nickname::from("calm-otter")));
            assert_eq!(
                left.tasks[&left_task].state(),
                state,
                "the end that was sent"
            );
        }
    }

    /// The end can go out again after the sweep forgot the record, and the peer must read the same words.
    #[tokio::test]
    async fn an_end_that_is_not_confirmed_keeps_its_text_through_the_sweep() {
        let (mut app, task_id, ..) = worker_after(TaskState::Failed, unconfirmed()).await;

        task_record::sweep_tasks(&mut app, Instant::now() + TIMEOUT * 2, TIMEOUT);

        let kept = app.closed_tasks.get(&task_id);
        assert_eq!(
            kept.and_then(|closed| closed.owed.note.as_deref()),
            Some("the disk is full"),
            "the reason of the end"
        );
    }

    #[tokio::test]
    async fn an_end_that_is_not_confirmed_tells_where_the_task_stands() {
        let (.., heard) = worker_after(TaskState::Failed, unconfirmed()).await;

        assert_eq!(
            heard,
            "not confirmed: no answer; the task is recorded as failed unless it ended in another way first, and the end goes out again when the peer shows the task as open",
            "an agent that reads only the refusal sends the end again"
        );
    }

    #[tokio::test]
    async fn an_end_that_was_not_delivered_leaves_the_task_open() {
        let not_delivered = SendVerdict::NotDelivered("no dial".to_owned());
        let (mut app, task_id, ..) = worker_after(TaskState::Completed, not_delivered).await;

        app.drain_delivered_legs();

        assert_eq!(
            app.tasks[&task_id].state(),
            TaskState::Submitted,
            "as before"
        );
    }

    #[tokio::test]
    async fn a_new_message_of_the_initiator_settles_an_end_that_is_not_confirmed() {
        let (mut app, task_id, ..) = worker_after(TaskState::Completed, unconfirmed()).await;

        app.settle_own_legs_of(&task_id, None);

        assert_eq!(
            app.tasks[&task_id].state(),
            TaskState::Completed,
            "it can have it"
        );
    }
}
