use std::collections::VecDeque;

use habilis_network::embed::{EventLoopState, HandlerCtx};
use habilis_network::ops::{MeshSender, seal_broadcast_body};
use habilis_network::protocol::messages::{Authored, Verified, WireFrame};
use habilis_network::protocol::reassembly::{probe_shard, shard_body_budget, split_body};
use habilis_network::protocol::{
    Identity, MeshId, MessageBody, MessageId, Nickname, Shard, ShardGroup, reassembly,
};
use habilis_network::util::consts::{MAX_LOGICAL_BODY_BYTES, MAX_MESSAGE_SIZE, MAX_SHARD_TOTAL};
use tokio::sync::{mpsc, oneshot};

use crate::a2a::broadcast_params::{
    BroadcastParams, ChatFrameParams, OutboundPart, ShardSeries, addressee_name, build_msg,
    ensure_buffer_room, send_msg_part,
};
use crate::a2a::rpc_error::RpcError;
use crate::a2a::session_request::SessionRequest;
use crate::a2a::{ipc_command, status_update_params, tuning};
use crate::emission;

/// Broadcasts whose frames still wait to go out, in the order of their admission. A split body goes
/// out [`tuning::BROADCAST_BATCH_FRAMES`] frames per turn of the event loop, so the node answers
/// while a large one is sent. Holds at most [`tuning::BROADCAST_QUEUE_BYTES_CAP`]; a broadcast past
/// it is refused.
#[derive(Default)]
pub(crate) struct BroadcastQueue {
    jobs: VecDeque<Job>,
    bytes: usize,
    /// The session channel of the loop that runs this app. With none, nothing could ask for the
    /// next batch, so the queue drains in the turn that admits.
    wake: Option<mpsc::Sender<SessionRequest>>,
    wake_queued: bool,
}

/// Who waits for the record of a broadcast. A caller that went away does not stop the send.
pub(crate) enum BroadcastReply {
    Ipc(oneshot::Sender<String>),
    Session(oneshot::Sender<anyhow::Result<Authored>>),
    Rpc(oneshot::Sender<Result<serde_json::Value, RpcError>>),
}

impl BroadcastReply {
    fn answer(self, outcome: anyhow::Result<(MessageId, Authored)>) {
        match self {
            Self::Ipc(response) => {
                let _ = response.send(ipc_command::broadcast_answer(outcome));
            }
            Self::Session(response) => {
                let _ = response.send(outcome.map(|(_id, message)| message));
            }
            Self::Rpc(response) => {
                let _ = response.send(message_result(outcome));
            }
        }
    }
}

/// A2A v1.0 `SendMessage` returns a oneof keyed by member name; a broadcast has no task, so it
/// echoes the daemon-authored Message as `{"message": …}`.
fn message_result(
    outcome: anyhow::Result<(MessageId, Authored)>,
) -> Result<serde_json::Value, RpcError> {
    let (_id, frame) = outcome.map_err(|error| RpcError::internal(&error.to_string()))?;
    let echo: crate::a2a::Message = serde_json::from_str(frame.body.as_str())
        .map_err(|error| RpcError::internal(&error.to_string()))?;
    Ok(serde_json::json!({ "message": echo }))
}

struct Job {
    body: BroadcastBody,
    frames: Frames,
    reply: BroadcastReply,
    charge: usize,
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
    fn has_room(&self, charge: usize) -> bool {
        self.bytes.saturating_add(charge) <= tuning::BROADCAST_QUEUE_BYTES_CAP
    }

    /// Give the queue the session channel of the loop, which it asks for its next batch through.
    pub(crate) fn set_wake(&mut self, wake: mpsc::Sender<SessionRequest>) {
        self.wake = Some(wake);
    }

    /// Ask the loop for the next batch, when one is due and not asked for. A send that the full
    /// channel refuses is tried again after the requests that fill it.
    pub(crate) fn schedule(&mut self, state: &EventLoopState) {
        if self.wake_queued || self.jobs.is_empty() || !state.is_meshed() {
            return;
        }
        if let Some(wake) = self.wake.as_ref() {
            self.wake_queued = wake.try_send(SessionRequest::NextBatch).is_ok();
        }
    }

    /// The turn that [`Self::schedule`] asked for. A job sends only while meshed: the buffer of the
    /// engine could take a part of it and refuse the rest. Returns whether a frame went out.
    pub(crate) async fn next_batch(
        &mut self,
        state: &mut EventLoopState,
        scope: SendScope<'_>,
    ) -> bool {
        self.wake_queued = false;
        if !state.is_meshed() {
            return false;
        }
        self.drain(tuning::BROADCAST_BATCH_FRAMES, state, scope)
            .await
    }

    /// The node leaves: no frame of a waiting job may follow its `Left`.
    pub(crate) fn fail_all(&mut self) {
        self.bytes = 0;
        for job in std::mem::take(&mut self.jobs) {
            job.reply.answer(Err(anyhow::anyhow!(
                "this node left the gossip before the whole message went out"
            )));
        }
    }

    /// Send up to `budget` frames from the front of the queue. Returns whether a frame went out.
    async fn drain(
        &mut self,
        budget: usize,
        state: &mut EventLoopState,
        scope: SendScope<'_>,
    ) -> bool {
        let budget = if self.wake.is_none() {
            usize::MAX
        } else {
            budget
        };
        let mut left = budget;
        while left > 0
            && let Some(mut job) = self.jobs.pop_front()
        {
            let before = job.frames.count();
            match job.step(left, state, scope).await {
                Ok(None) => {
                    left -= before - job.frames.count();
                    self.jobs.push_front(job);
                }
                Ok(Some(record)) => {
                    left -= before;
                    self.bytes -= job.charge;
                    job.reply.answer(Ok(record));
                }
                Err(error) => {
                    self.bytes -= job.charge;
                    job.reply.answer(Err(error));
                }
            }
        }
        self.schedule(state);
        left < budget && state.is_meshed()
    }
}

impl Job {
    /// Send up to `budget` frames. The record comes with the last one.
    async fn step(
        &mut self,
        budget: usize,
        state: &mut EventLoopState,
        scope: SendScope<'_>,
    ) -> anyhow::Result<Option<(MessageId, Authored)>> {
        let frames = BroadcastFrames::new(scope.mesh, scope.author, state);
        match &mut self.frames {
            Frames::Single(id) => {
                let single = SingleBroadcast {
                    frame: frames.single(self.body.wire.clone(), id.clone()),
                    body: &self.body,
                };
                send_single_broadcast(single, state, scope.sender, scope.out)
                    .await
                    .map(Some)
            }
            Frames::Shards(run) => {
                let until = run.ends.len().min(run.next.saturating_add(budget));
                for index in run.next..until {
                    let start = index
                        .checked_sub(1)
                        .map_or(0, |previous| run.ends[previous]);
                    let chunk =
                        MessageBody::try_new(&self.body.wire.as_str()[start..run.ends[index]])
                            .expect("a substring of a valid body is valid");
                    let message = frames.shard(chunk, run.series.shard(index));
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
                }
                if run.next < run.ends.len() {
                    return Ok(None);
                }
                state
                    .shard_cache_mut()
                    .insert(run.group.clone(), std::mem::take(&mut run.cache));
                let header = run.header.as_ref().expect("a split body has a first shard");
                let logical =
                    reassembly::synthesize_from(header, self.body.plain.clone(), &run.group);
                scope
                    .out
                    .print_message(&logical, true, addressee_name(state, &logical).as_ref());
                Ok(Some((logical.id.clone(), logical)))
            }
        }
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
        header: None,
        cache: Vec::new(),
    })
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

/// Compose, seal and cut one broadcast, and give it the charge it holds in the queue.
fn prepare(
    mesh: &MeshId,
    author: &Nickname,
    text: &MessageBody,
    state: &EventLoopState,
) -> anyhow::Result<(BroadcastBody, Frames, usize)> {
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
    let builder = BroadcastFrames::new(mesh, author, state);
    let single = builder.single(body.wire.clone(), payload_id.clone());
    let frames = if single.wire_len() <= MAX_MESSAGE_SIZE {
        Frames::Single(payload_id)
    } else {
        // Each shard is an ordinary frame with its own minted id, cached for shard
        // repair; the *group* carries the A2A messageId, so the reassembled logical
        // frame — the only thing echoed and returned — is named by it.
        let group = ShardGroup::parse_uuid(payload.message_id.as_str())
            .expect("an a2a message id is a valid shard group");
        Frames::Shards(plan_shards(&builder, &body, group)?)
    };
    // A short body is charged a whole frame, so the cap bounds the count of jobs too.
    let charge = text.as_str().len().max(MAX_MESSAGE_SIZE);
    Ok((body, frames, charge))
}

/// Admit one outbound chat message and send what may go out now. The single
/// source of truth for the send path of every driver, so they cannot drift.
/// `text` is the operator/agent input; it is wrapped here — and only here —
/// into the A2A payload the wire carries (see
/// [`crate::a2a::status_update_params::compose_broadcast`]), so
/// role/context/extension stamping cannot drift between callers. A payload too
/// large for one frame is transparently split into `shard`-tagged messages the
/// receiver reassembles; the record that `reply` gets, once the last frame is
/// out, is the whole logical frame either way, its id pinned to the payload's
/// A2A `messageId`. Returns whether a frame went out in this turn.
///
/// `reply` gets an error for a body past the [`MAX_LOGICAL_BODY_BYTES`] input
/// ceiling or one that needs more than [`MAX_SHARD_TOTAL`] shards, for a full
/// queue, for a full unmeshed buffer, and for a failed send.
pub(crate) async fn send_broadcast(
    params: BroadcastParams<'_>,
    state: &mut EventLoopState,
    scope: SendScope<'_>,
    reply: BroadcastReply,
) -> bool {
    let BroadcastParams { queue, text } = params;
    let (body, frames, charge) = match prepare(scope.mesh, scope.author, &text, state) {
        Ok(prepared) => prepared,
        Err(error) => {
            reply.answer(Err(error));
            return false;
        }
    };
    if !queue.has_room(charge) {
        reply.answer(Err(anyhow::anyhow!(
            "too many large messages wait to be sent; message dropped, send it again later"
        )));
        return false;
    }
    let idle = queue.jobs.is_empty();
    // With no job ahead and no mesh, the whole message enters the buffer of the engine now, or none
    // of it does.
    let budget = if state.is_meshed() {
        tuning::BROADCAST_BATCH_FRAMES
    } else {
        usize::MAX
    };
    if idle
        && !state.is_meshed()
        && let Frames::Shards(run) = &frames
        && let Err(error) = ensure_buffer_room(state, run.ends.len(), "message")
    {
        reply.answer(Err(error));
        return false;
    }
    queue.bytes += charge;
    queue.jobs.push_back(Job {
        body,
        frames,
        reply,
        charge,
    });
    if !idle {
        queue.schedule(state);
        return false;
    }
    queue.drain(budget, state, scope).await
}

#[cfg(test)]
mod tests {
    use habilis_network::protocol::{MessageBody, MessageId};
    use habilis_network::util::consts::MAX_LOGICAL_BODY_BYTES;
    use tokio::sync::oneshot;

    use super::{BroadcastBody, BroadcastQueue, BroadcastReply, Frames, Job};

    fn waiting_job(reply: BroadcastReply) -> Job {
        let body = MessageBody::try_new("hi").expect("a legal body");
        Job {
            body: BroadcastBody {
                plain: body.clone(),
                wire: body,
                encrypted: false,
            },
            frames: Frames::Single(MessageId::random()),
            reply,
            charge: 1,
        }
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
        queue.fail_all();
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
        let mut queue = BroadcastQueue::default();
        assert!(queue.has_room(MAX_LOGICAL_BODY_BYTES), "with none waiting");
        queue.bytes = MAX_LOGICAL_BODY_BYTES;
        assert!(queue.has_room(MAX_LOGICAL_BODY_BYTES), "1 more may follow");
        queue.bytes += 1;
        assert!(
            !queue.has_room(MAX_LOGICAL_BODY_BYTES),
            "past the cap a broadcast is refused"
        );
    }
}
