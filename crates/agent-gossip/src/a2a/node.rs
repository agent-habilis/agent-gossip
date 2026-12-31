use std::time::Duration;

#[cfg(feature = "host")]
use habilis_network::embed::IpcRequest;
use habilis_network::embed::{
    AppClass, EventLoopState, HandlerCtx, InboundApp, NodeApp, NodeDriver,
};
use habilis_network::ops::{Delivered, SendVerdict};
use habilis_network::protocol::messages::{Authored, Verified};
use habilis_network::protocol::reassembly::RepairTicket;
use habilis_network::protocol::{
    AppTag, AuthorKey, DedupKey, MeshId, Message, MessageBody, MessageKind, Nickname, Shard,
    ShardGroup, UnixSecs,
};
#[cfg(feature = "host")]
use habilis_network::runtime::state_file::StateFile;
use habilis_network::util::bounded_fifo_set::BoundedFifoSet;
use habilis_network::util::clock::Instant;
use n0_future::time::Instant as TokioInstant;
use tokio::sync::oneshot;

use crate::a2a::a2a_app::{A2aApp, A2aResponder};
use crate::a2a::approval_verdict::ApprovalVerdict;
use crate::a2a::broadcast_params::BroadcastParams;
use crate::a2a::broadcast_queue::{BroadcastReply, SendScope, send_broadcast};
use crate::a2a::extensions::META_SEQ;
#[cfg(feature = "host")]
use crate::a2a::ipc_command;
use crate::a2a::ipc_command::IpcCommand;
use crate::a2a::receipt::{Receipt, ReceiptState, send_read_receipts, send_receipt};
use crate::a2a::rpc_error::{A2aOp, A2aRequest, RpcError};
use crate::a2a::seq_ledger::SeqVerdict;
use crate::a2a::session_request::{QueueTurn, SessionRequest};
use crate::a2a::shard_ask::ShardAsk;
use crate::a2a::shard_serves::Asked;
use crate::a2a::task_record::TaskRecord;
use crate::a2a::{
    TaskId, TaskState, Waiting, WorkerLeg, broadcast_params, rpc_error, served,
    status_update_params, task_record, tuning, wire,
};
#[cfg(feature = "host")]
use crate::cli::bell;
use crate::emission;
use crate::output_event::BroadcastDropReason;

#[async_trait::async_trait]
impl NodeApp for A2aApp {
    fn classify(&self, message: &Authored) -> AppClass {
        classify(message)
    }

    fn seals(&self, tag: &AppTag) -> bool {
        seals(tag.as_str())
    }

    async fn on_app_frame(
        &mut self,
        frame: InboundApp<'_>,
        state: &mut EventLoopState,
        context: &HandlerCtx<'_>,
    ) -> bool {
        let InboundApp {
            message,
            surfaceable,
            ..
        } = frame;
        // A node that the engine suspected heals on a frame, over links that stayed up, so no
        // link event says so. After a frame that no hook shows, the tick starts the queue.
        let out = self.output.clone();
        self.broadcasts
            .peer_in_reach(state, SendScope::of(context, &out))
            .await;
        // A directed, correlated RPC frame (request/response) is plumbing —
        // never retained. Everything else is content routed to its lifecycle
        // handler, which decides loggability.
        let tag = message.kind.app_tag().map(AppTag::as_str);
        if tag == Some(wire::REQ) || tag == Some(wire::RESP) {
            handle_a2a_rpc(message, state, self, context).await;
            // The refusal of an approval makes this node ask for the task, and no other frame has to
            // come after it.
            ask_workers(self, state, context).await;
            return false;
        }
        let routed = route_content(message, surfaceable, self, context);
        ask_workers(self, state, context).await;
        // A beat of a peer that is still at work on a task that this node ended: send the end again.
        if self.owes_ends() {
            task_record::send_owed_ends(state, self, context).await;
        }
        if routed.fresh_for_us {
            let receipt = Receipt {
                ref_id: message.id.as_str().to_owned(),
                state: ReceiptState::Delivered,
            };
            send_receipt(state, context, &message.key(), &receipt).await;
        }
        routed.loggable
    }

    /// The engine sends what it holds, state and meta first, and calls this after it: on the first
    /// link too.
    async fn on_shard_asks(
        &mut self,
        asks: Vec<RepairTicket>,
        state: &mut EventLoopState,
        context: &HandlerCtx<'_>,
    ) {
        broadcast_params::send_shard_asks(asks, self, state, context).await;
    }

    async fn on_link_up(&mut self, state: &mut EventLoopState, context: &HandlerCtx<'_>) {
        let out = self.output.clone();
        self.broadcasts
            .peer_in_reach(state, SendScope::of(context, &out))
            .await;
    }

    async fn on_peer_left(
        &mut self,
        key: &AuthorKey,
        nickname: &Nickname,
        state: &mut EventLoopState,
        _ctx: &HandlerCtx<'_>,
    ) {
        self.broadcasts.peer_gone(key);
        let out = self.output.clone();
        self.broadcasts.settle(state, &out);
        self.peer_left((key, nickname));
    }

    async fn on_peer_sync(
        &mut self,
        peer: &AuthorKey,
        state: &mut EventLoopState,
        context: &HandlerCtx<'_>,
    ) {
        // A member can turn live behind a rendezvous link that is up already, with no link event.
        let out = self.output.clone();
        self.broadcasts
            .peer_in_reach(state, SendScope::of(context, &out))
            .await;
        if self.queue_sync_cancels(peer, Instant::now()) > 0 {
            task_record::send_owed_ends(state, self, context).await;
        }
    }
}

#[async_trait::async_trait]
impl NodeDriver for A2aApp {
    type Session = SessionRequest;
    type Http = A2aRequest;
    type Ipc = IpcCommand;

    #[cfg(feature = "host")]
    fn init_state_file(&self, state_file: Option<&StateFile>) {
        let Some(state_file) = state_file else {
            return;
        };
        // The `a2a_port` / `a2a_token` keys are a documented contract — the
        // manual specifies them and local A2A clients read them — so they are named
        // here, in the layer that owns A2A, and merged into a state file the
        // engine writes without interpreting. `member` is always there: `null` means that
        // no key is kept for this node.
        let mut fields = serde_json::Map::new();
        if let Some((port, token)) = self.a2a_discovery() {
            fields.insert("a2a_port".to_owned(), port.into());
            fields.insert("a2a_token".to_owned(), token.to_owned().into());
        }
        let member = self.member().map(|key| key.to_string());
        fields.insert("member".to_owned(), member.into());
        // `session` and the MCP server find the daemons of a session by these two, not by the path.
        if let Ok(serde_json::Value::Object(ownership)) = serde_json::to_value(self.ownership()) {
            fields.extend(ownership);
        }
        // A status line reads the task list from this file, which the app rewrites as tasks move.
        if let Some(path) = self.task_list_path() {
            let shown = path.display().to_string();
            fields.insert("tasks_file".to_owned(), shown.into());
        }
        state_file.set_discovery(fields);
    }

    async fn on_tick(&mut self, state: &mut EventLoopState, context: &HandlerCtx<'_>) {
        // Clone the render sink into a local so it doesn't alias the `&mut self`
        // passed alongside it.
        let out = self.output.clone();
        broadcast_params::retain_sent_legs(self, state);
        task_record::tick_task_sweep(state, self, context, &out).await;
        task_record::tick_task_keepalive(state, self, context).await;
        task_record::tick_checkins(self);
        self.broadcasts
            .tick(state, SendScope::of(context, &out))
            .await;
        // A long read that the loop fulfilled was served where nothing can send: its receipts go here.
        send_read_receipts(self, state, context).await;
        // A task the sweep reaped reaches the task list file through `drain_surfaced`, which the
        // engine runs after every loop turn, this one included.
        broadcast_params::resend_completes(self, state, context).await;
    }

    async fn on_shutdown(&mut self, _state: &mut EventLoopState, _context: &HandlerCtx<'_>) {
        // Empty out any parked A2A-call waiters so a held call returns a
        // clean timeout, then close the blob-serving endpoint (dropping its
        // store removes the `<nick>.blobs/` spool).
        self.broadcasts.fail_all(&self.output);
        self.close_a2a_waiters();
        self.remove_task_list();
        #[cfg(feature = "host")]
        if let Some(server) = self.blob_server.take() {
            server.shutdown().await;
        }
    }

    fn earliest_deadline(&self) -> Option<TokioInstant> {
        self.earliest_a2a_deadline()
    }

    fn expire_deadlines(&mut self, now: TokioInstant) {
        self.expire_a2a_waiters(now);
    }

    fn drain_surfaced(&mut self) {
        self.drain_delivered_legs();
        self.drain_surfaced_ring();
        self.waited_ping.settle();
        self.refresh_task_list();
    }

    fn earliest_poll_deadline(&self) -> Option<TokioInstant> {
        self.surfaced.earliest_poll_deadline()
    }

    fn poll_deadline_elapsed(&mut self) {
        // Fulfill any waiter a same-instant event made ready (so it wins over
        // the timeout), then expire the rest.
        self.surfaced.fulfill_ready_poll_waiters();
        self.surfaced.expire_poll_waiters(TokioInstant::now());
    }

    fn close_poll_waiters(&mut self) {
        self.surfaced.close_poll_waiters();
    }

    async fn handle_session(
        &mut self,
        request: SessionRequest,
        state: &mut EventLoopState,
        context: &HandlerCtx<'_>,
    ) -> bool {
        let out = self.output.clone();
        broadcast_params::handle_session_request(
            broadcast_params::SessionRequestParams {
                request,
                mesh: context.mesh,
                author: context.author,
                app: self,
            },
            state,
            context,
            &out,
        )
        .await
    }

    async fn handle_http(
        &mut self,
        request: A2aRequest,
        state: &mut EventLoopState,
        context: &HandlerCtx<'_>,
    ) {
        let A2aRequest { op, response } = request;
        // A directed `message/send` (task creation) needs the synchronous gossip
        // request/response round-trip — the peer mints the task id and returns the
        // Task. Route it through the waiter so the HTTP handler's oneshot resolves
        // when the peer answers (or times out); the event loop is never blocked.
        if let A2aOp::SendMessage { to: None, message } = op {
            app_broadcast(self, (message, response), state, context).await;
            return;
        }
        if let A2aOp::SendMessage {
            to: Some(peer),
            message,
        } = op
        {
            broadcast_params::broadcast_a2a_call(
                broadcast_params::BroadcastA2aCallParams {
                    mesh: context.mesh,
                    author: context.author,
                    peer,
                    method: "SendMessage",
                    params: serde_json::json!({ "message": message }),
                    timeout: Duration::from_secs(tuning::CALL_TIMEOUT_SECS),
                    responder: A2aResponder::Rpc(response),
                    file: None,
                },
                state,
                self,
                context.sender,
            )
            .await;
            return;
        }
        let outcome = rpc_error::handle_op(op, self, state, context).await;
        let _ = response.send(outcome);
    }

    #[cfg(feature = "host")]
    async fn handle_ipc(
        &mut self,
        request: IpcRequest<'_, IpcCommand>,
        state: &mut EventLoopState,
        context: &HandlerCtx<'_>,
    ) -> bool {
        let IpcRequest {
            command,
            response,
            name,
            ..
        } = request;
        let call = ipc_command::IpcCall {
            command,
            response,
            name,
        };
        ipc_command::handle_ipc_command(call, self, state, context).await
    }
}

/// A **broadcast** `message/send`: the wire payload is authored again from the text of the client
/// Message (role/context/extension stamping stays the daemon's job) and flooded.
async fn app_broadcast(
    app: &mut A2aApp,
    (message, response): (
        crate::a2a::Message,
        oneshot::Sender<Result<serde_json::Value, RpcError>>,
    ),
    state: &mut EventLoopState,
    context: &HandlerCtx<'_>,
) {
    app.drain_delivered_legs();
    let text = status_update_params::display_text(&message);
    let body = match MessageBody::try_new(&text) {
        Ok(body) => body,
        Err(error) => {
            let _ = response.send(Err(RpcError::invalid_params(&format!(
                "message text: {error}"
            ))));
            return;
        }
    };
    let out = app.output.clone();
    let params = BroadcastParams {
        queue: &mut app.broadcasts,
        text: body,
    };
    let reply = BroadcastReply::Rpc(response);
    send_broadcast(params, state, SendScope::of(context, &out), reply).await;
}

#[cfg(feature = "host")]
fn cli_bell_is_armed(context: &HandlerCtx<'_>) -> bool {
    bell::is_armed(context.mesh.as_ref(), context.author.as_str())
}

/// A browser has no CLI bell.
#[cfg(not(feature = "host"))]
fn cli_bell_is_armed(_context: &HandlerCtx<'_>) -> bool {
    false
}

/// Whether the local agent is reading: `(bell armed, seconds since its last
/// poll)`. One source for `mesh/reader.get` and for the reader keys of our beats.
pub(crate) fn reader_liveness(app: &A2aApp, context: &HandlerCtx<'_>) -> (bool, Option<u64>) {
    // A CLI bell holds the OS lock. A parked cursor-less long fetch in process
    // is a bell too. An MCP fetch always passes a cursor, so it is a read only.
    let bell = cli_bell_is_armed(context) || app.surfaced.has_parked_bell();
    (bell, app.surfaced.last_poll_secs_ago(TokioInstant::now()))
}

/// Whether a surfaced event should wake a parked `poll --long` bell: anything
/// the agent must see (`is_visible`) or act on (a task interaction). State and
/// meta document echoes, `fork`, and presence `alive` beats stay in the ring —
/// consumable in the next batch — but never ring the bell on their own, so a
/// self meta report at session start cannot cost the agent a wake-up turn.
/// The agent's own task echoes are quiet for the same reason: it already holds
/// the id of every leg it sent, and an echo landing right after a re-arm would
/// ring the bell for nothing.
///
/// A peer's routine check-in (a `working` status) is data, not news: it goes on
/// the ring without a wake, like a receipt, and the sender's task list updates its
/// row on the next batch. It wakes only when its progress moves into another
/// quarter, so the sender's row can show the move, or when it parks the task, which
/// stops the sender's alarm and so must be heard once. An overdue alarm wakes only
/// while it asks to act ([`OverdueNotice::asks_to_act`](crate::output_event::OverdueNotice::asks_to_act)),
/// the same rule [`pushes`] follows.
pub(crate) fn wakes(event: &emission::OutputEvent) -> bool {
    use emission::OutputEvent;
    if is_own_echo(event) {
        return false;
    }
    match event {
        OutputEvent::TaskOverdue { notice } => notice.asks_to_act(),
        // A beat is plumbing: it never wakes, whatever else the filter of the poll does.
        OutputEvent::Task { message, .. } if is_beat_frame(message) => false,
        // An end that this node asked for is no news to its agent.
        OutputEvent::Task { news, .. } if *news == emission::LegNews::Expected => false,
        OutputEvent::Task { message, news, .. } if is_working_checkin(message) => {
            *news != emission::LegNews::Quiet
        }
        OutputEvent::TaskGap { notice } => !notice.approved,
        // The agent that left knows what it dropped.
        OutputEvent::BroadcastDropped {
            reason: BroadcastDropReason::NodeLeft,
            ..
        } => false,
        OutputEvent::Task { .. }
        | OutputEvent::TaskMessage { .. }
        | OutputEvent::TaskTimeout { .. }
        | OutputEvent::CheckinDue { .. } => true,
        OutputEvent::Message { .. }
        | OutputEvent::Presence { .. }
        | OutputEvent::PingReport { .. }
        | OutputEvent::PeerTimeout { .. }
        | OutputEvent::PeerReturn { .. }
        | OutputEvent::Receipt { .. }
        | OutputEvent::StateChanged { .. }
        | OutputEvent::EventsLost { .. }
        | OutputEvent::BroadcastDropped { .. }
        | OutputEvent::BroadcastNotReached { .. }
        | OutputEvent::NicknameHeld { .. }
        | OutputEvent::Info { .. }
        | OutputEvent::Error { .. }
        | OutputEvent::Ready { .. } => emission::simple_event::is_visible(event),
    }
}

/// Whether a harness plugin that pushes events into the agent's turn should
/// hand it this one: the rule every plugin follows, stamped on each polled
/// event as `wakes`. Stricter than [`wakes`], which rings the bell of an agent
/// that pulls: here presence and peer liveness are notices for the user, not
/// turns, and a task leg is pushed only when it asks the agent to act (a
/// message, a question or review, or a task that ended without a result), a check-in that
/// parks the task (once, since it stops the alarm), and an overdue alarm by the rule [`wakes`]
/// follows. The agent's own frames never are.
pub(crate) fn pushes(event: &emission::OutputEvent) -> bool {
    use emission::OutputEvent;
    match event {
        OutputEvent::Message { is_self, .. } | OutputEvent::TaskMessage { is_self, .. } => !is_self,
        OutputEvent::Task {
            message,
            is_self,
            news,
            ..
        } => {
            !is_self
                && !is_beat_frame(message)
                && *news != emission::LegNews::Expected
                && (task_asks_to_act(message) || *news == emission::LegNews::Parked)
        }
        OutputEvent::TaskOverdue { notice } => notice.asks_to_act(),
        OutputEvent::TaskGap { notice } => !notice.approved,
        OutputEvent::BroadcastDropped { reason, .. } => *reason != BroadcastDropReason::NodeLeft,
        OutputEvent::BroadcastNotReached { .. }
        | OutputEvent::NicknameHeld { .. }
        | OutputEvent::TaskTimeout { .. }
        | OutputEvent::CheckinDue { .. } => true,
        OutputEvent::Presence { .. }
        | OutputEvent::PingReport { .. }
        | OutputEvent::PeerTimeout { .. }
        | OutputEvent::PeerReturn { .. }
        | OutputEvent::Receipt { .. }
        | OutputEvent::StateChanged { .. }
        | OutputEvent::EventsLost { .. }
        | OutputEvent::Info { .. }
        | OutputEvent::Error { .. }
        | OutputEvent::Ready { .. } => false,
    }
}

/// Whether a task leg asks the agent to act: a question or a review park
/// (`input-required`), a request for credentials (`auth-required`), or an end.
/// A `completed` leg counts: a worker may complete straight from `working`
/// with no artifact to review, and then the leg is the only news of the end.
fn task_asks_to_act(message: &Authored) -> bool {
    match status_update_params::frame_task_state(message) {
        Some(
            TaskState::InputRequired
            | TaskState::AuthRequired
            | TaskState::Completed
            | TaskState::Failed
            | TaskState::Rejected
            | TaskState::Canceled,
        ) => true,
        Some(TaskState::Submitted | TaskState::Working | TaskState::Unspecified) | None => false,
    }
}

/// Whether `message` is a status beat.
fn is_beat_frame(message: &Authored) -> bool {
    status_update_params::status_payload(message)
        .is_ok_and(|payload| status_update_params::is_beat(&payload))
}

/// A `working` status that is not a beat: a check-in, or the accept leg.
fn is_working_checkin(message: &Authored) -> bool {
    status_update_params::status_payload(message).is_ok_and(|payload| {
        !status_update_params::is_beat(&payload) && payload.status.state == TaskState::Working
    })
}

/// The echo of a chat message or task leg this node sent: the agent already knows it, since the
/// tool that sent it answered.
fn is_own_echo(event: &emission::OutputEvent) -> bool {
    matches!(
        event,
        emission::OutputEvent::Message { is_self: true, .. }
            | emission::OutputEvent::Task { is_self: true, .. }
            | emission::OutputEvent::TaskMessage { is_self: true, .. }
    )
}

/// Whether a surfaced event belongs in the `poll`/`fetch` history — an explicit
/// allow-list of the documented pollable contract (chat, presence joined/left,
/// content task legs, and the transient `ping_report`/`peer_timeout`/
/// `peer_return`/`task_timeout`/`fork`). Deliberately an allow-list, not
/// "everything except X": operational notices (`info`/`error`) and
/// startup events (`ready`/`mesh_id`) also flow through the same `Output` tap,
/// and must NOT enter the ring. The `task` `Progress` beat is excluded too (a
/// liveness widget update, never a retained record).
pub(crate) fn is_pollable(event: &emission::OutputEvent) -> bool {
    use emission::OutputEvent;
    match event {
        OutputEvent::Message { .. }
        | OutputEvent::Presence { .. }
        | OutputEvent::PingReport { .. }
        | OutputEvent::PeerTimeout { .. }
        | OutputEvent::PeerReturn { .. }
        | OutputEvent::TaskTimeout { .. }
        | OutputEvent::TaskOverdue { .. }
        | OutputEvent::CheckinDue { .. }
        | OutputEvent::TaskGap { .. }
        | OutputEvent::TaskMessage { .. }
        | OutputEvent::Receipt { .. }
        | OutputEvent::StateChanged { .. }
        | OutputEvent::EventsLost { .. }
        | OutputEvent::BroadcastDropped { .. }
        | OutputEvent::BroadcastNotReached { .. }
        | OutputEvent::NicknameHeld { .. } => true,
        // A task liveness beat (a `Progress` widget update) is never retained;
        // the per-frame classification is the source of truth for it.
        OutputEvent::Task { message, .. } => !classify(message).beat(),
        OutputEvent::Info { .. } | OutputEvent::Error { .. } | OutputEvent::Ready { .. } => false,
    }
}

/// Every directed tag — msg, worker status/artifact push, RPC request/response, receipt — is
/// sealed to its addressee, so a relayed frame stays unreadable by the peers that forward it.
/// Broadcast chat is public by definition, and an unknown tag is never sealed.
fn seals(tag: &str) -> bool {
    matches!(
        tag,
        wire::MSG | wire::STATUS | wire::ARTIFACT | wire::REQ | wire::RESP | wire::RECEIPT
    )
}

/// Per-tag/payload classification of an inbound a2a `App` frame — see
/// [`AppClass`]. Encodes in one place the wire policy the engine used to derive
/// from hardcoded tag checks.
fn classify(message: &Authored) -> AppClass {
    let tag = message.kind.app_tag().map(AppTag::as_str);
    // App payloads push (chat/status/artifact) only. RPC request/response frames
    // are plumbing: the result reaches the requester via its parked waiter,
    // never the inbound channel. A tag outside the a2a taxonomy is not pushed
    // (see `valid` — it never surfaces at all).
    let pushed = matches!(
        tag,
        Some(wire::BROADCAST | wire::MSG | wire::STATUS | wire::ARTIFACT)
    );
    // A task liveness beat: a status update marked `mesh:beat`.
    let beat = message.kind.is_app(wire::STATUS)
        && status_update_params::status_payload(message)
            .is_ok_and(|payload| status_update_params::is_beat(&payload));
    // The A2A boundary gate for a logical frame: a chat/task Message, status, or
    // artifact must parse and agree with its frame *and* carry the addressing its
    // tag mandates. `a2a_broadcast` is broadcast-only (`to: None`); `a2a_msg`,
    // status/artifact and RPC req/resp are directed-only (`to: Some`). Enforcing
    // the addressing here is what stops a forged broadcast status/artifact
    // (`to: None`) — which would otherwise pass, then retain + inbound-push on
    // every peer — and, for the two chat tags, it is the whole privacy boundary:
    // a directed `a2a_broadcast` would be a private line dressed as gossip-wide,
    // and a broadcast `a2a_msg` would be a msg delivered to everyone. A tag
    // outside the a2a taxonomy is invalid: a signed frame with an arbitrary tag
    // must not cross to api consumers, so drop it whole. `None` is a non-App
    // frame the engine gates itself.
    let directed = matches!(message.kind, MessageKind::App { to: Some(_), .. });
    let valid: bool = match tag {
        Some(wire::BROADCAST) => {
            !directed && status_update_params::broadcast_payload(message).is_ok()
        }
        Some(wire::MSG) => directed && status_update_params::msg_payload(message).is_ok(),
        Some(wire::STATUS) => directed && status_update_params::status_payload(message).is_ok(),
        Some(wire::ARTIFACT) => directed && status_update_params::artifact_payload(message).is_ok(),
        Some(wire::REQ | wire::RESP) => directed,
        Some(wire::RECEIPT) => directed && parse_receipt(message).is_some(),
        None => true,
        Some(_) => false,
    };
    AppClass::NONE
        .plus_if(AppClass::PUSH, pushed)
        .plus_if(AppClass::BEAT, beat)
        .plus_if(AppClass::VALID, valid)
}

/// Route a content frame — chat, or one of the three task shapes — to its
/// lifecycle handler. `loggable` is false for a directed frame addressed
/// elsewhere or a liveness beat. `fresh_for_us` is true for a directed msg or
/// task leg that reached us for the first time, inside our join horizon: the
/// only frames that earn a delivery receipt. A frame from before the horizon is
/// never surfaced, so a receipt for it would claim a delivery nobody sees.
fn route_content(
    message: &Authored,
    surfaceable: bool,
    app: &mut A2aApp,
    context: &HandlerCtx<'_>,
) -> Routed {
    let MessageKind::App { tag, to, .. } = &message.kind else {
        return Routed::default();
    };
    // Each chat tag is pinned to its addressing here as well as in
    // `classify`: a directed BROADCAST or a broadcast MSG falls through to
    // the no-op arm rather than being surfaced/logged by a relay.
    match (tag.as_str(), to) {
        // Mesh broadcast chat is always loggable. `surface` gates only the
        // *display*: a pre-join message is still logged/relayed but not printed.
        (wire::BROADCAST, None) => Routed {
            loggable: surface_chat(message, surfaceable, app, |out, surface| {
                if surface {
                    out.print_message(message, false, None);
                }
                true
            }),
            fresh_for_us: false,
        },
        // A directed frame is surfaced and logged **only by its addressee**.
        // Anyone else is a relay: it forwards the frame, which never reaches
        // its transcript or poll buffer, and it tracks no task.
        //
        // The party check is not redundant with unicast routing or sealing.
        // Unicast decides who receives the bytes and sealing decides who can
        // read them, but a multihop relay legitimately holds a frame it is not
        // party to; this is the gate that stops it surfacing there.
        (_, Some(to)) if *to != context.our_pubkey => Routed::default(),
        (wire::MSG, Some(_)) => {
            let fresh_for_us = surfaceable && !is_replayed_chat(&app.surfaced_chat, message);
            let loggable = surface_chat(message, surfaceable, app, |out, surface| {
                handle_msg(out, message, surface, context.author)
            });
            Routed {
                loggable,
                fresh_for_us,
            }
        }
        (wire::STATUS | wire::ARTIFACT, Some(_)) => {
            handle_task_leg(message, surfaceable, app, context.author)
        }
        (wire::RECEIPT, Some(_)) => {
            surface_receipt(message, app);
            Routed::default()
        }
        _ => Routed::default(),
    }
}

#[derive(Default)]
struct Routed {
    loggable: bool,
    fresh_for_us: bool,
}

fn parse_receipt(message: &Authored) -> Option<Receipt> {
    serde_json::from_str(message.body.as_str()).ok()
}

/// A receipt we did not author reaches this hook only: the engine drops our own
/// frames by pubkey before it, and `route_content` checks the addressee.
fn surface_receipt(message: &Authored, app: &mut A2aApp) {
    let Some(receipt) = parse_receipt(message) else {
        return;
    };
    if !app
        .sent_refs
        .contains(&(receipt.ref_id.clone(), message.key()))
    {
        tracing::debug!(
            target: "agent_gossip::a2a",
            author = %message.author,
            "receipt for a frame we did not send to its author dropped"
        );
        return;
    }
    if matches!(receipt.state, ReceiptState::Delivered | ReceiptState::Read) {
        app.unconfirmed_cancels
            .confirm_receipt(&receipt.ref_id, &message.key());
    }
    let out = &app.output;
    let state = match receipt.state {
        ReceiptState::Delivered => "delivered",
        ReceiptState::Read => "read",
    };
    out.receipt(emission::ReceiptParams {
        from: &message.author,
        ref_id: &receipt.ref_id,
        state,
        ts: u64::try_from(message.timestamp.as_secs()).unwrap_or_default(),
    });
}

/// Ask the workers for the tasks that the frame just handled put in doubt: a beat shows a leg that
/// never arrived, or the worker refused an approval.
async fn ask_workers(app: &mut A2aApp, state: &mut EventLoopState, context: &HandlerCtx<'_>) {
    for (task_id, peer_key) in app.take_to_ask() {
        let (reply_tx, mut reply_rx) = oneshot::channel();
        broadcast_params::broadcast_a2a_call(
            broadcast_params::BroadcastA2aCallParams {
                mesh: context.mesh,
                author: context.author,
                peer: rpc_error::PeerRef::Key(peer_key),
                method: "GetTask",
                params: serde_json::json!({ "id": task_id.as_str() }),
                timeout: Duration::from_secs(tuning::CALL_TIMEOUT_SECS),
                responder: A2aResponder::Typed(reply_tx),
                file: None,
            },
            state,
            app,
            context.sender,
        )
        .await;
        // An answer already here is a refusal of the call itself (no such peer, no room for the
        // waiter): the ask never left, so the next beat that shows the leg asks again. A reply
        // that is late or lost lapses on its own after one call timeout.
        if reply_rx.try_recv().is_ok() {
            task_record::forget_ask(&mut app.tasks, &task_id);
        }
    }
}

/// Process an inbound task leg (a task-related `a2a_status` or `a2a_artifact`)
/// addressed to us: advance the coarse state machine, then surface it via the
/// lifecycle layer. The caller checks the addressee — a third-party relay
/// tracks nothing.
fn handle_task_leg(
    message: &Authored,
    surfaceable: bool,
    app: &mut A2aApp,
    own_nickname: &Nickname,
) -> Routed {
    #[cfg(feature = "adversarial")]
    if app.legs_to_drop > 0 && !is_beat_frame(message) {
        app.legs_to_drop -= 1;
        return Routed::default();
    }
    let mut surface = surfaceable;
    let mut replay = false;
    let mut checkin = emission::LegNews::Quiet;
    // The receiver's body is already unsealed here, so the task id parses out of it.
    if let Some(task_id) = status_update_params::frame_task_id(message) {
        // …and being the addressee is not enough: the leg must come from the
        // task's own counterparty. Anyone can seal to us (the key is published
        // in the meta document) and name a task id, so without this a bystander
        // both drives the record and — the part the state machine cannot
        // defend — has its text surfaced to our agent *as the worker's result*.
        // Dropping it here covers the surface as well as the machine.
        if app
            .tasks
            .get(&task_id)
            .is_some_and(|rec| rec.peer_key != message.key())
        {
            return Routed::default();
        }
        // A check-in with no text or no progress breaks the rule that binds the sender too, so it
        // is neither ingested nor surfaced and moves no clock.
        if status_update_params::is_incomplete_checkin(message) {
            tracing::debug!(
                target: "agent_gossip::a2a",
                %task_id,
                author = %message.author,
                "a working leg with no text or no progress was dropped"
            );
            return Routed::default();
        }
        let known = app.tasks.contains_key(&task_id);
        let applied = task_record::apply_leg(
            &mut app.tasks,
            &app.closed_tasks,
            task_record::Leg {
                task_id: &task_id,
                peer_key: &message.key(),
                peer: Some(&message.author),
                source: task_record::LegSource::Frame(message),
                mine: false,
                now: Instant::now(),
            },
        );
        replay = !applied.news;
        checkin = applied.leg_news;
        let peer_key = message.key();
        if task_record::is_end_leg(message) {
            app.unconfirmed_cancels.confirm_ended(&task_id, &peer_key);
        }
        match applied.action {
            Some(task_record::LegAction::Ask) => app.ask_for_task(&task_id, &peer_key),
            Some(task_record::LegAction::Resend) => app.owe_end(&task_id, &peer_key),
            Some(task_record::LegAction::TellMissingResult(gap)) => {
                let notice = task_record::missing_result_notice(&app.tasks, &task_id, gap);
                if let Some(notice) = notice {
                    app.output.task_gap(&notice);
                }
            }
            None => {}
        }
        if replay {
            let reason = if known {
                "replayed task leg kept off the surface"
            } else {
                "task leg for a task with no record kept off the surface"
            };
            tracing::info!(
                target: "agent_gossip::a2a",
                %task_id,
                leg = %message.id,
                author = %message.author,
                "{reason}"
            );
            surface = false;
        }
    }
    let shown = surface.then_some(emission::TaskOrigin::Peer { news: checkin });
    let loggable = handle_task(&app.output, message, shown, own_nickname);
    // A beat is liveness plumbing and never logged, so it earns no receipt.
    Routed {
        loggable,
        fresh_for_us: surfaceable && loggable && !replay,
    }
}

/// Run a chat handler with a replayed line kept off the surface, and remember
/// the line once it is printed. A sharded body reaches here with its group id
/// as the logical id, the same on every completion, so a group the engine
/// completes again is covered too. Loggability stays the handler's answer: a
/// line we refuse to log is one every peer's digest re-offers.
fn surface_chat(
    message: &Authored,
    surfaceable: bool,
    app: &mut A2aApp,
    handler: impl FnOnce(&emission::Output, bool) -> bool,
) -> bool {
    let replay = is_replayed_chat(&app.surfaced_chat, message);
    if replay && surfaceable {
        tracing::info!(
            target: "agent_gossip::a2a",
            id = %message.id,
            author = %message.author,
            "replayed chat message kept off the surface"
        );
    }
    let surface = surfaceable && !replay;
    let logged = handler(&app.output, surface);
    if surface && logged {
        app.surfaced_chat.insert(message.dedup_key());
    }
    logged
}

fn is_replayed_chat(surfaced: &BoundedFifoSet<DedupKey>, message: &Authored) -> bool {
    surfaced.contains(&message.dedup_key())
}

/// A msg addressed to us: printed and logged. `surfaceable` gates only the
/// *display* (join-horizon), never the relay/log.
///
/// The sender's own copy does **not** come through here — it is rendered from a
/// plaintext twin on the send path (`broadcast_params::print_echo`), because
/// the wire body is sealed to the addressee. The call site is an inbound hook,
/// and the engine drops our own frames by **pubkey** before it, so a frame
/// reaching this function carrying our nickname is by construction someone
/// else's: nicknames are display labels the engine deliberately never pins.
/// An `author == self_author` escape hatch here therefore admitted nothing
/// honest and exactly one thing hostile — a relayed msg between two other
/// peers, surfaced to us as though we had sent it.
fn handle_msg(
    out: &emission::Output,
    message: &Authored,
    surfaceable: bool,
    self_name: &Nickname,
) -> bool {
    if surfaceable {
        out.print_message(message, false, Some(self_name));
    }
    true
}

/// A task leg addressed to us: surfaced, and logged if it is a content leg.
/// The sender surfaces its own copy via its echo path. Returns whether to
/// **log**. `shown` is `None` before the join horizon: it gates only the *display*, never the
/// relay/log.
fn handle_task(
    out: &emission::Output,
    message: &Authored,
    shown: Option<emission::TaskOrigin>,
    self_name: &Nickname,
) -> bool {
    if let Some(origin) = shown {
        out.print_task(message, Some(self_name), origin);
    }
    // Content legs log; a liveness beat (a status marked `mesh:beat`) is
    // plumbing — surfaced as a `task_progress` widget event but never retained.
    !status_update_params::status_payload(message)
        .is_ok_and(|payload| status_update_params::is_beat(&payload))
}

/// Route an A2A RPC frame: a request addressed to us is served (and a response
/// broadcast back); a response to one of our calls resolves its waiter (matched
/// by `corr` *and* the responding peer). Frames addressed to another peer are
/// relayed only. Plumbing — never logged/retained.
async fn handle_a2a_rpc(
    message: &Authored,
    state: &mut EventLoopState,
    app: &mut A2aApp,
    context: &HandlerCtx<'_>,
) {
    // A frame that is not a directed, correlated request or response is not ours.
    let MessageKind::App {
        tag,
        to: Some(to),
        corr: Some(corr),
    } = &message.kind
    else {
        return;
    };
    if *to != context.our_pubkey {
        return;
    }
    let tag = tag.as_str();
    // The engine keeps `corr` generic (a length-bounded string); the a2a layer
    // restores the UUID contract. A non-UUID corr never came from a correct
    // client — drop the frame rather than key the waiter registry on it.
    if crate::a2a::A2aRpcId::from_uuid_str(corr.as_str()).is_none() {
        return;
    }
    if tag == wire::REQ {
        handle_a2a_req(A2aReqParams { message, corr }, state, app, context).await;
    } else if tag == wire::RESP && app.has_a2a_waiter(corr, &message.key()) {
        // Only act on a response to a call WE actually issued (a matching
        // outstanding waiter). An unsolicited response is ignored — otherwise
        // any member could move initiator-side task records by forging responses. The waiter
        // reconciles the authoritative `Task` a reply returned.
        app.fulfill_a2a_waiter(corr, &message.key(), message.body.as_str());
    }
}

/// One inbound `a2a_req` frame's request body plus the correlation id its
/// `a2a_resp` must echo back — grouped so [`handle_a2a_req`] stays within the
/// argument budget alongside its `state`/`app`/`ctx` handles.
struct A2aReqParams<'caller> {
    message: &'caller Authored,
    corr: &'caller habilis_network::protocol::CorrId,
}

/// What the body of an inbound request asks of this node, and how a failed reply to it logs. A
/// body that is no JSON is refused.
fn read_request(
    body: &str,
    requester: &AuthorKey,
    app: &A2aApp,
) -> (broadcast_params::FailureLog, served::Served) {
    match serde_json::from_str::<serde_json::Value>(body) {
        Ok(envelope) => {
            let method = envelope["method"].as_str().unwrap_or_default();
            (
                broadcast_params::FailureLog::of(method),
                served::classify(method, &envelope["params"], requester, app),
            )
        }
        Err(error) => (
            broadcast_params::FailureLog::Warn,
            served::Served::Reject(RpcError::invalid_params(&format!(
                "malformed JSON-RPC request: {error}"
            ))),
        ),
    }
}

/// Serve one inbound `a2a_req` addressed to us: classify the JSON-RPC request
/// against the safe method set (`served::classify`), run the resulting
/// action, and broadcast an `a2a_resp` back to the requester echoing `corr`.
/// A `shard/repair` ask gets no `a2a_resp`: it is served or dropped.
async fn handle_a2a_req(
    request: A2aReqParams<'_>,
    state: &mut EventLoopState,
    app: &mut A2aApp,
    context: &HandlerCtx<'_>,
) {
    use crate::a2a::served::Served;
    let A2aReqParams { message, corr } = request;
    let requester_key = message.key();
    let requester = message.author.clone();
    let (failure_log, served) = read_request(message.body.as_str(), &requester_key, app);
    let outcome: Result<serde_json::Value, RpcError> = match served {
        Served::Op(op) => rpc_error::handle_op(op, app, state, context).await,
        #[cfg(feature = "adversarial")]
        Served::Ingest(payload)
            if app.legs_to_drop > 0
                && status_update_params::approved_result(&payload).is_some() =>
        {
            app.legs_to_drop -= 1;
            return;
        }
        Served::Ingest(payload) => {
            let remote = RemoteRequest {
                key: &requester_key,
                name: &requester,
                sent_at: message.timestamp,
            };
            serve_message((&payload, &remote), app, state, context).await
        }
        // The ask has no reply: the requester parks no waiter and asks again, and a reply is a
        // sealed, signed, directed frame that costs this node as much as the ask costs the
        // requester.
        Served::ShardRepair(ask) => {
            serve_shards(&ask, requester_key, app, state).await;
            return;
        }
        Served::ReaderGet => {
            let (bell, last_poll_secs_ago) = reader_liveness(app, context);
            Ok(serde_json::json!({
                "bell": bell,
                "last_poll_secs_ago": last_poll_secs_ago,
            }))
        }
        Served::Reject(error) => Err(error),
    };
    let Ok(body) = MessageBody::try_new(&rpc_error::reply_body(outcome).to_string()) else {
        tracing::warn!("a2a rpc response body invalid");
        return;
    };
    // Seal the response to the requester — a relay forwards it but cannot read it.
    let body = match broadcast_params::seal_directed(state, &requester_key, &body) {
        Ok(sealed) => sealed,
        Err(error) => {
            tracing::warn!(%error, "cannot seal a2a rpc response — dropping");
            return;
        }
    };
    let kind = MessageKind::App {
        tag: wire::app_tag(wire::RESP),
        to: Some(requester_key),
        corr: Some(corr.clone()),
    };
    // Directed reply over the shared RPC sender: unicast, transparently
    // splitting a large sealed response into shard frames.
    if let Err(error) = broadcast_params::send_directed_rpc(
        broadcast_params::DirectedRpcParams {
            mesh: context.mesh,
            author: context.author,
            kind,
            body,
            failure_log,
        },
        state,
        context.sender,
    )
    .await
    {
        match failure_log {
            broadcast_params::FailureLog::Debug => {
                tracing::debug!(%error, "a2a rpc response send failed");
            }
            broadcast_params::FailureLog::Warn => {
                tracing::warn!(%error, "a2a rpc response send failed");
            }
        }
    }
}

/// Serve a `shard/repair` ask from the cache of our split outbound groups: the raw signed shards,
/// to the requester only, so they reassemble there as the first send would have.
async fn serve_shards(
    ask: &ShardAsk,
    requester: AuthorKey,
    app: &mut A2aApp,
    state: &mut EventLoopState,
) {
    app.broadcasts.heard(&requester, ask);
    if ask.is_complete() {
        app.serves.stop(requester, &ask.group);
        return;
    }
    let cache = state.shard_cache_mut();
    app.serves.retain(|group| {
        let first: Vec<_> = std::iter::once(0..=0).collect();
        cache.frames(group, &first).next().is_some()
    });
    let cached = cache.frames(&ask.group, &ask.missing);
    let frames: Vec<(Shard, Verified)> = cached
        .filter_map(|bytes| {
            let message = Message::parse(bytes.as_bytes()).ok()?.verify().ok()?;
            let addressee = habilis_network::protocol::sole_addressee(&message.kind);
            if addressee.is_some_and(|to| *to != requester) {
                return None;
            }
            Some((message.shard.clone()?, message))
        })
        .collect();
    // The size of the group as we cut it: the requester could name any.
    let Some(total) = frames.first().map(|(shard, _)| shard.total) else {
        return;
    };
    let frames = frames
        .into_iter()
        .map(|(shard, message)| (shard.index, message));
    let asked = Asked {
        peer: requester,
        group: &ask.group,
        total,
    };
    if app.serves.ask(asked, frames, Instant::now()) {
        send_shards(requester, &ask.group, app, state).await;
    }
}

/// Send what `peer` waits for, as far as its window goes. The end of each send asks for more.
pub(crate) async fn send_shards(
    peer: AuthorKey,
    group: &ShardGroup,
    app: &mut A2aApp,
    state: &mut EventLoopState,
) {
    let Some(wake) = app.serve_wake.clone() else {
        return;
    };
    while let Some((index, message)) = app.serves.next(peer, group, Instant::now()) {
        let pending = match habilis_network::ops::deliver_to(&peer, &message, state).await {
            Ok(Delivered::Pending(pending)) => Some(pending),
            Ok(_) => None,
            Err(error) => {
                // The requester asks again.
                tracing::debug!(target: "agent_gossip::a2a", %group, %peer, %error, "shard not sent");
                app.serves.ended(peer, group, (index, false));
                app.serves.stop(peer, group);
                return;
            }
        };
        #[cfg(feature = "adversarial")]
        app.note_shards_resent(1);
        let Some(pending) = pending else {
            app.serves.ended(peer, group, (index, true));
            continue;
        };
        let (wake, group) = (wake.clone(), group.clone());
        n0_future::task::spawn(async move {
            let taken = match pending.await {
                Ok(SendVerdict::Delivered | SendVerdict::Unconfirmed(_)) => true,
                Ok(SendVerdict::NotDelivered(_)) | Err(_) => false,
            };
            let turn = SessionRequest::Queue(QueueTurn::ServeShard {
                peer,
                group,
                index,
                taken,
            });
            let _ = wake.send(turn).await;
        });
    }
}

/// Refusal for an offer the registry has no room for, or `None` to admit.
pub(crate) fn task_admission_error(app: &A2aApp, requester: &AuthorKey) -> Option<RpcError> {
    use crate::a2a::task_record::Admission;
    use crate::a2a::tuning::{TASKS_CAP, TASKS_PER_PEER_CAP};
    // A2A has no "too many tasks" error, so this is an application code in the
    // implementation-defined server range, alongside the party check's -32003.
    let refuse = |message: String| {
        Some(RpcError {
            code: -32004,
            message,
        })
    };
    match task_record::admit_new_task(&app.tasks, requester) {
        Admission::Ok => None,
        Admission::RegistryFull => refuse(format!(
            "this peer is holding its maximum of {TASKS_CAP} tasks"
        )),
        Admission::PeerAtCap => refuse(format!(
            "you already hold {TASKS_PER_PEER_CAP} live tasks with this peer"
        )),
    }
}

/// Who sent a `message/send` over RPC, and when the frame that carried it was sent.
#[derive(Clone, Copy)]
struct RemoteRequest<'caller> {
    key: &'caller AuthorKey,
    name: &'caller Nickname,
    sent_at: UnixSecs,
}

/// The task, whether the leg is new and the label of the brief, as [`apply_remote_leg`] applied it.
#[derive(Debug)]
struct RemoteLeg {
    task_id: TaskId,
    news: bool,
    label: Option<String>,
    /// Whether the message opens the task.
    brief: bool,
}

/// The `mesh:seq` the initiator stamped on a message: 1 on the opening, then one more on each
/// follow-up. `None` when it is missing or not a positive integer.
fn message_seq(payload: &crate::a2a::Message) -> Option<u64> {
    let seq = payload.metadata.as_ref()?.get(META_SEQ)?.as_u64()?;
    (seq >= 1).then_some(seq)
}

/// Check that `requester` may drive the task a `message/send` names, and apply the leg to the
/// registry. The initiator minted the id and stamped `mesh:seq`: seq 1 opens the task, a later
/// seq is a follow-up that restarts the check-in clock. A relay can replay either, and only the
/// first copy moves the clock.
///
/// A task id that we do not hold, or that another peer holds, answers the same way, so the reply
/// does not say which ids exist.
///
/// # Errors
/// A message with no `taskId` or `mesh:seq`, a follow-up for a task that is not ours to serve, a
/// stale opening, or an opening over quota.
fn apply_remote_leg(
    payload: &crate::a2a::Message,
    request: &RemoteRequest<'_>,
    app: &mut A2aApp,
    now: Instant,
) -> Result<RemoteLeg, RpcError> {
    use crate::a2a::task_record::LegKind;
    let RemoteRequest {
        key: requester_key,
        name: requester,
        sent_at,
    } = *request;
    let (Some(task_id), Some(seq)) = (payload.task_id.clone(), message_seq(payload)) else {
        return Err(RpcError::invalid_params(
            "SendMessage needs a taskId and a mesh:seq from 1",
        ));
    };
    let unknown =
        || RpcError::invalid_params("SendMessage names a taskId with no task on this peer");
    let live: Option<AuthorKey> = app.tasks.get(&task_id).map(|rec| rec.peer_key);
    let closed: Option<AuthorKey> = app.closed_tasks.get(&task_id).map(|gone| gone.peer_key);
    let holder = live.or(closed);
    let kind = match (holder, seq) {
        // The requester is signature-verified, but signature ≠ party: without this check any mesh
        // member could drive and read a task they are not part of.
        (Some(holder), _) if holder != *requester_key => return Err(unknown()),
        // The task of a peer that holds it as the initiator is not ours to serve: only the
        // initiator sends messages into a task, so this requester drives a task that it serves
        // itself, and that must not move our counters.
        (Some(_), _)
            if app
                .tasks
                .get(&task_id)
                .is_some_and(|rec| rec.role != task_record::TaskRole::Receiver) =>
        {
            return Err(unknown());
        }
        // The opening again: the caller gets the snapshot and nothing else happens.
        (Some(_), 1) => {
            return Ok(RemoteLeg {
                task_id,
                news: false,
                label: None,
                brief: true,
            });
        }
        (Some(_), _) if app.tasks.contains_key(&task_id) => LegKind::Text,
        // A task this node reaped: the caller gets how it ended, as a GetTask would, so an
        // approval sent again after the worker forgot the task reads the end it asked for.
        (Some(_), _) => {
            return Ok(RemoteLeg {
                task_id,
                news: false,
                label: None,
                brief: false,
            });
        }
        (None, _) if seq > 1 => return Err(unknown()),
        (None, _) => {
            // The opening is the one registry entry a remote peer mints directly. Refusing over
            // the quota keeps `app.tasks` bounded and, just as importantly, keeps the sweep's
            // per-expiry work bounded: it awaits a sealed unicast per expired task while holding
            // the event loop, so an unbounded registry is a stall as well as a leak.
            if task_record::clock_skew(sent_at).is_some() {
                return Err(RpcError::invalid_params(
                    "the opening is older than the task timeout (or the clocks differ)",
                ));
            }
            if let Some(error) = task_admission_error(app, requester_key) {
                return Err(error);
            }
            LegKind::Offer
        }
    };
    let label = status_update_params::task_label(payload);
    let applied = task_record::apply_leg(
        &mut app.tasks,
        &app.closed_tasks,
        task_record::Leg {
            task_id: &task_id,
            peer_key: requester_key,
            peer: Some(requester),
            source: task_record::LegSource::Message {
                seq,
                opens_task: kind == LegKind::Offer,
            },
            mine: false,
            now,
        },
    );
    if kind == LegKind::Offer
        && let Some(rec) = app.tasks.get_mut(&task_id)
    {
        rec.label.clone_from(&label);
    }
    let news = applied.news;
    Ok(RemoteLeg {
        task_id,
        news,
        label,
        brief: kind == LegKind::Offer,
    })
}

/// An incoming task message, as the agent is told about it.
#[derive(Clone, Copy)]
struct RemoteMessage<'caller> {
    payload: &'caller crate::a2a::Message,
    requester: (&'caller AuthorKey, &'caller Nickname),
    task_id: &'caller TaskId,
    label: Option<&'caller str>,
    /// Whether the message opens the task.
    brief: bool,
}

/// Surface an incoming task message to our agent (a `task` event, kind:message), and keep it for
/// the worker's reminder.
fn surface_remote_message(
    app: &mut A2aApp,
    remote: &RemoteMessage<'_>,
    (mesh, own): (&MeshId, &Nickname),
) {
    let RemoteMessage {
        payload,
        requester: (requester_key, requester),
        task_id,
        label,
        brief,
    } = *remote;
    let rec_state = app.tasks.get(task_id).map(TaskRecord::state);
    let text = status_update_params::display_text(payload);
    let id = payload.message_id.as_str().to_owned();
    let mesh = mesh.as_str().to_owned();
    let author = requester.as_str().to_owned();
    let peer = own.as_str().to_owned();
    app.output.task_message(emission::OutputEvent::TaskMessage {
        id,
        ts: UnixSecs::now(),
        mesh,
        author,
        author_key: *requester_key,
        peer,
        task_id: task_id.as_str().to_owned(),
        state: rec_state,
        text,
        label: label.map(str::to_owned),
        payload: Some(Box::new(crate::a2a::NonTextParts::of(payload.clone()))),
        is_self: false,
    });
    // The reminder repeats an unanswered brief or follow-up. A brief counts too: a worker that
    // never saw it still owes the task a check-in.
    if let Some(rec) = app.tasks.get_mut(task_id)
        && rec.role == task_record::TaskRole::Receiver
    {
        rec.unanswered = Some(task_record::Unanswered::of(payload, brief));
    }
}

/// Serve a message of the initiator: take it in, complete a task that it approves, and answer with
/// the task as it stands after that, so the approving caller reads `completed`.
async fn serve_message(
    (payload, request): (&crate::a2a::Message, &RemoteRequest<'_>),
    app: &mut A2aApp,
    state: &mut EventLoopState,
    context: &HandlerCtx<'_>,
) -> Result<serde_json::Value, RpcError> {
    let Ingested { task_id, approval } = ingest_remote_message(payload, request, app, context)?;
    if let Some(Approval { label, brief }) = approval {
        let completed = complete_on_approval((&task_id, payload), app, state, context).await;
        let remote = RemoteMessage {
            payload,
            requester: (request.key, request.name),
            task_id: &task_id,
            label: label.as_deref(),
            brief,
        };
        settle_approval(app, &remote, completed, (context.mesh, context.author));
    }
    // A2A v1.0 `SendMessage` returns a `SendMessageResponse` oneof — creation
    // yields `{"task": <Task>}`.
    rpc_error::get_task(app, &task_id, context.mesh).map(|task| serde_json::json!({ "task": task }))
}

/// What taking in a message of the initiator leaves to do.
struct Ingested {
    task_id: TaskId,
    /// The approval of a result in review, held back from the surface until its completion is known.
    approval: Option<Approval>,
}

/// An approval to complete, with what its surface needs if the completion cannot be sent.
struct Approval {
    label: Option<String>,
    brief: bool,
}

/// Take in a message of the initiator. A follow-up that approves the result in review is held back
/// from the surface: whether the worker's agent needs it depends on whether its daemon can complete.
fn ingest_remote_message(
    payload: &crate::a2a::Message,
    request: &RemoteRequest<'_>,
    app: &mut A2aApp,
    context: &HandlerCtx<'_>,
) -> Result<Ingested, RpcError> {
    // The worker's own legs of the task were sent before a new message of the initiator arrived,
    // so they count as delivered before the record is read: their receipt can come after the
    // answer, and a result taken in after a change request would put the task back in review
    // behind it, where the worker could not check in. A replay is no new message, and a leg whose
    // send already failed is not settled. Read before the leg is taken in.
    if let Some(task_id) = payload.task_id.as_ref()
        && serves_for(app, task_id, request.key)
        && let Some(seq) = message_seq(payload)
        && app
            .tasks
            .get(task_id)
            .is_some_and(|rec| rec.seqs.judge(Some(seq)) != SeqVerdict::Replay)
    {
        app.settle_own_legs_of(task_id, status_update_params::approved_result(payload));
    }
    if let Some(refusal) = approval_refusal(app, payload, request.key) {
        return Err(refusal);
    }
    let approves = approves_review(app, payload, request.key);
    let RemoteLeg {
        task_id,
        news,
        label,
        brief,
    } = apply_remote_leg(payload, request, app, Instant::now())?;
    let approval = (news && approves).then(|| Approval {
        label: label.clone(),
        brief,
    });
    // A replayed message changes nothing the agent has not seen, so it neither surfaces nor
    // rings the bell; the caller still gets the task snapshot.
    if news && approval.is_none() {
        let remote = RemoteMessage {
            payload,
            requester: (request.key, request.name),
            task_id: &task_id,
            label: label.as_deref(),
            brief,
        };
        surface_remote_message(app, &remote, (context.mesh, context.author));
    }
    Ok(Ingested { task_id, approval })
}

/// Surface an approval whose completion could not be sent, as the follow-up it would have been
/// without the flag: the worker's agent reads it and closes the task itself. A sent completion
/// leaves the agent nothing to do, so the approval stays off the surface.
fn settle_approval(
    app: &mut A2aApp,
    remote: &RemoteMessage<'_>,
    completed: bool,
    room: (&MeshId, &Nickname),
) {
    if !completed {
        surface_remote_message(app, remote, room);
    }
}

/// Whether this node serves `task_id` for `requester`, its initiator.
fn serves_for(app: &A2aApp, task_id: &TaskId, requester: &AuthorKey) -> bool {
    app.tasks.get(task_id).is_some_and(|rec| {
        rec.role == task_record::TaskRole::Receiver && rec.peer_key == *requester
    })
}

/// What this worker does with `payload`, if it is an approval of the initiator of a task that this
/// node serves. The check is on this node's record, not on the flag: the flag approves nothing from
/// any other peer, where the message is an ordinary follow-up.
fn approval_verdict(
    app: &A2aApp,
    payload: &crate::a2a::Message,
    requester: &AuthorKey,
) -> Option<ApprovalVerdict> {
    let approved = status_update_params::approved_result(payload)?;
    let task_id = payload.task_id.as_ref()?;
    let rec = app
        .tasks
        .get(task_id)
        .filter(|_| serves_for(app, task_id, requester))?;
    Some(ApprovalVerdict::of(approved, rec.phase, rec.seqs.applied()))
}

/// Whether `payload` approves the result that this node has in review.
fn approves_review(app: &A2aApp, payload: &crate::a2a::Message, requester: &AuthorKey) -> bool {
    approval_verdict(app, payload, requester) == Some(ApprovalVerdict::Completes)
}

/// The refusal of an approval from the task's initiator that finds no result in review on this
/// worker, or another one than it names: the two sides disagree, and the initiator asks for the task
/// when it gets the refusal. Taken as a follow-up, the approval would reach the worker's agent as a
/// request for changes that nobody sent; refused before it is taken in, it moves nothing here, and
/// the initiator's agent learns at once. A task that ended is left to the usual answer, which shows
/// how it ended. A replayed approval is judged here too, before its seq: nobody waits on the answer
/// to a replay, so the refusal costs nothing.
pub(super) fn approval_refusal(
    app: &A2aApp,
    payload: &crate::a2a::Message,
    requester: &AuthorKey,
) -> Option<RpcError> {
    let verdict = approval_verdict(app, payload, requester)?;
    let task_id = payload.task_id.as_ref()?;
    match verdict {
        ApprovalVerdict::Completes | ApprovalVerdict::Ended => None,
        ApprovalVerdict::NoReview => {
            let state = app.tasks.get(task_id)?.state();
            Some(RpcError::invalid_params(&format!(
                "task {task_id} has no result in review on its worker, which shows it {}: the approval was not taken. Send a follow-up without approve to say what you want",
                state.friendly_name()
            )))
        }
        ApprovalVerdict::OtherResult { named, in_review } => {
            Some(RpcError::invalid_params(&format!(
                "the approval names the result with seq {named} of task {task_id}, and the worker has the result with seq {in_review} in review: the approval was not taken. Read the result with seq {in_review}, then approve again. If a task_gap says that it has not arrived, ask the worker to send it again"
            )))
        }
    }
}

/// Complete the task that the initiator approved, as the worker's agent would after reading the
/// approval. The completion counts as delivered at once, as a cancel does: the answer to the
/// approving call shows it, and the owed end mends a leg that did not arrive. Says whether the
/// completion was sent.
async fn complete_on_approval(
    (task_id, payload): (&TaskId, &crate::a2a::Message),
    app: &mut A2aApp,
    state: &mut EventLoopState,
    context: &HandlerCtx<'_>,
) -> bool {
    let note =
        Some(status_update_params::display_text(payload)).filter(|note| !note.trim().is_empty());
    let Ok(leg) = WorkerLeg::parse(TaskState::Completed, note, None, Waiting::Nobody) else {
        return false;
    };
    let output = app.output.clone();
    let emitted = broadcast_params::emit_task_status(
        broadcast_params::TaskStatusParams {
            mesh: context.mesh,
            author: context.author,
            task_id,
            leg,
            echo: broadcast_params::StatusEcho::Decided,
            app,
        },
        state,
        context.sender,
        &output,
    )
    .await;
    match emitted {
        Ok((_echo, pending)) => {
            app.settle_own_legs_of(task_id, status_update_params::approved_result(payload));
            broadcast_params::log_pending(pending, broadcast_params::FailureLog::Warn);
            true
        }
        Err(error) => {
            tracing::warn!(
                target: "agent_gossip::a2a",
                %task_id,
                %error,
                "the approved task could not be completed: its agent gets the approval"
            );
            false
        }
    }
}

#[cfg(test)]
mod classify_tests {
    use std::time::{Duration, Instant};

    use habilis_network::ops::SendVerdict;
    use habilis_network::protocol::messages::Authored;
    use habilis_network::protocol::{
        AppFrameParams, AuthorKey, Identity, MeshId, Message, MessageBody, MessageId, MessageKind,
        Nickname, UnixSecs,
    };
    use habilis_network::util::bounded_fifo_set::BoundedFifoSet;
    use tokio::sync::{mpsc, oneshot};

    use super::{
        RemoteLeg, RemoteRequest, apply_remote_leg, classify, is_replayed_chat, pushes, seals,
        surface_chat, wakes,
    };
    use crate::a2a::a2a_app::{
        A2aApp, A2aResponder, A2aWaiter, DeliveredLeg, FollowUp, Opening, SurfacedIo,
    };
    use crate::a2a::rpc_error::{self, RpcError};
    use crate::a2a::task_phase::TaskPhase;
    use crate::a2a::task_record::{TaskRecord, TaskRole};
    use crate::a2a::{TaskId, TaskState, Waiting, status_update_params, task_record, tuning, wire};
    use crate::emission::{Output, OutputEvent};
    use crate::output_event::{BroadcastDropReason, GapNotice, LegNews};

    /// A worker that left while its opening waited comes back with a leg of that task.
    #[test]
    fn a_late_leg_of_a_withdrawn_opening_makes_no_record_and_owes_nothing() {
        let worker = Identity::generate();
        let task_id = TaskId::random();
        let mut app = A2aApp::new();
        let record = TaskRecord::open(
            (worker.author_key(), Nickname::from("worker-bot")),
            TaskRole::Initiator,
            TaskPhase::Offered,
            Instant::now(),
        );
        app.tasks.insert(task_id.clone(), record);
        let (reply, _answer) = oneshot::channel();
        app.a2a_waiters.push(A2aWaiter {
            corr: wire::corr_id("call"),
            peer_key: worker.author_key(),
            deadline: tokio::time::Instant::now() + Duration::from_mins(5),
            responder: A2aResponder::Typed(reply),
            opening: Some(Opening {
                task_id: task_id.clone(),
                file: false,
                sender: (Nickname::from("me"), key("me")),
            }),
            mesh: mesh(),
            follow_up: None,
        });
        app.peer_left((&worker.author_key(), &Nickname::from("worker-bot")));
        let payload = status_update_params::status_update(
            &mesh(),
            status_update_params::StatusUpdateParams::new(&task_id, TaskState::Completed),
        );
        let body = serde_json::to_string(&payload).expect("a test value is valid");
        let leg = Message::new_app(
            &mesh(),
            &Nickname::from("worker-bot"),
            AppFrameParams::new(
                wire::app_tag(wire::STATUS),
                Some(key("me")),
                None,
                MessageBody::try_new(&body).expect("a test value is valid"),
            ),
        )
        .sign(&worker)
        .authored();

        super::handle_task_leg(&leg, true, &mut app, &Nickname::from("me"));

        assert!(
            app.tasks.is_empty(),
            "the call took its record back, and the leg does not open it again"
        );
        assert!(!app.owes_ends(), "nothing to send back");
    }

    fn mesh() -> MeshId {
        MeshId::from("test")
    }

    /// The key of the test peer called `name`: a label picks the key, and two names give two keys.
    fn key(name: &str) -> AuthorKey {
        let mut bytes = [0_u8; 32];
        for (slot, byte) in bytes.iter_mut().zip(name.bytes().cycle()) {
            *slot = byte;
        }
        AuthorKey::from(bytes)
    }

    /// The author's view of a test frame: signed by a throwaway key, then opened as a view.
    fn view(message: Message) -> Authored {
        message.sign(&Identity::generate()).authored()
    }

    fn app_frame_raw(tag: &str) -> Message {
        Message::new_app(
            &mesh(),
            &Nickname::from("author"),
            AppFrameParams::new(wire::app_tag(tag), None, None, MessageBody::from("{}")),
        )
    }

    fn app_frame(tag: &str) -> Authored {
        view(app_frame_raw(tag))
    }

    // A well-formed broadcast chat frame: its frame id equals the payload's
    // messageId, so `broadcast_payload` accepts it — the `to` is the only
    // variable.
    fn chat_frame_raw(to: Option<AuthorKey>) -> Message {
        let sw = mesh();
        let payload = status_update_params::compose_broadcast(&sw, "hi");
        let id = MessageId::try_new(payload.message_id.as_str())
            .expect("the payload carries a valid message id");
        let body =
            status_update_params::payload_body(&payload).expect("the test payload has a body");
        Message::new_app(
            &sw,
            &Nickname::from("author"),
            AppFrameParams::new(wire::app_tag(wire::BROADCAST), to, None, body),
        )
        .id(id)
    }

    fn chat_frame(to: Option<AuthorKey>) -> Authored {
        view(chat_frame_raw(to))
    }

    // The directed twin of [`chat_frame`]: a well-formed msg, `to` the variable.
    fn msg_frame_raw(to: Option<AuthorKey>) -> Message {
        let sw = mesh();
        let payload = status_update_params::compose_msg(&sw, "hi");
        let id = MessageId::try_new(payload.message_id.as_str())
            .expect("the payload carries a valid message id");
        let body =
            status_update_params::payload_body(&payload).expect("the test payload has a body");
        Message::new_app(
            &sw,
            &Nickname::from("author"),
            AppFrameParams::new(wire::app_tag(wire::MSG), to, None, body),
        )
        .id(id)
    }

    fn msg_frame(to: Option<AuthorKey>) -> Authored {
        view(msg_frame_raw(to))
    }

    // A well-formed task-status frame (its payload's contextId names the mesh).
    fn status_frame(to: Option<AuthorKey>) -> Authored {
        status_frame_in(TaskState::Working, to)
    }

    fn status_frame_in_raw(state: TaskState, to: Option<AuthorKey>) -> Message {
        status_update_params::test_status_frame(&mesh(), state, to)
    }

    fn status_frame_in(state: TaskState, to: Option<AuthorKey>) -> Authored {
        view(status_frame_in_raw(state, to))
    }

    fn task_event(message: Authored, is_self: bool) -> OutputEvent {
        OutputEvent::Task {
            message: Box::new(message),
            is_self,
            to_name: None,
            news: LegNews::Quiet,
        }
    }

    fn task_message(is_self: bool) -> OutputEvent {
        OutputEvent::TaskMessage {
            id: String::from("m"),
            ts: UnixSecs::ZERO,
            mesh: String::from("sw"),
            author: String::from("initiator"),
            author_key: key("initiator"),
            peer: String::from("worker"),
            task_id: String::from("t"),
            state: Some(TaskState::Working),
            text: String::from("approved"),
            label: None,
            payload: None,
            is_self,
        }
    }

    // The agent already knows every task leg it sent: the CLI returned its id.
    // Its echo lands right after the re-arm and would ring the bell for nothing.
    // The peer's legs still wake.
    #[test]
    fn no_self_task_echo_wakes_the_bell() {
        let to = Some(key("initiator"));
        for state in [
            TaskState::Working,
            TaskState::InputRequired,
            TaskState::Completed,
            TaskState::Failed,
        ] {
            let own = task_event(status_frame_in(state, to), true);
            assert!(!wakes(&own), "own {state:?} echo is quiet");
        }
        for state in [
            TaskState::InputRequired,
            TaskState::Completed,
            TaskState::Failed,
        ] {
            let peer = task_event(status_frame_in(state, to), false);
            assert!(wakes(&peer), "a peer's {state:?} status still wakes");
        }

        assert!(
            !wakes(&task_event(app_frame(wire::ARTIFACT), true)),
            "own artifact echo is quiet"
        );
        assert!(
            wakes(&task_event(app_frame(wire::ARTIFACT), false)),
            "a peer's artifact still wakes"
        );
        assert!(
            !wakes(&task_message(true)),
            "own task message echo is quiet"
        );
        assert!(
            wakes(&task_message(false)),
            "a peer's task message still wakes"
        );
    }

    fn receipt_event() -> OutputEvent {
        OutputEvent::Receipt {
            from: Nickname::from("peer"),
            ref_id: "abc".to_owned(),
            state: "delivered".to_owned(),
            ts: 1,
        }
    }

    #[test]
    fn a_receipt_is_pollable_but_never_wakes_the_bell() {
        assert!(
            super::is_pollable(&receipt_event()),
            "a poll must still report delivery state to the sender, even though it never wakes the agent"
        );
        assert!(!wakes(&receipt_event()), "a receipt does not wake the bell");
    }

    #[test]
    fn a_nickname_held_event_is_pollable_and_wakes_the_bell() {
        let held = OutputEvent::NicknameHeld {
            nickname: "dup".to_owned(),
        };
        assert!(
            super::is_pollable(&held),
            "the member that is refused its nickname must find the event in its poll ring"
        );
        assert!(wakes(&held), "the event rings the bell");
    }

    /// The agent that left knows what it dropped, so only the other reasons are news to it.
    #[test]
    fn a_broadcast_dropped_by_a_leave_wakes_and_pushes_no_one() {
        let dropped = |reason| OutputEvent::BroadcastDropped {
            ids: vec![MessageId::random()],
            reason,
        };
        let left = dropped(BroadcastDropReason::NodeLeft);
        assert!(super::is_pollable(&left), "a poll still reports it");
        assert!(!wakes(&left) && !pushes(&left), "it takes no turn");
        for reason in [
            BroadcastDropReason::NoPeerJoined,
            BroadcastDropReason::ConnectionLost,
            BroadcastDropReason::SendFailed,
        ] {
            let event = dropped(reason);
            assert!(wakes(&event) && pushes(&event), "{reason:?} is news");
        }
    }

    /// Its caller heard that the message went, so whom it may have missed is news.
    #[test]
    fn a_missed_peer_wakes_and_pushes() {
        let missed = OutputEvent::BroadcastNotReached {
            id: MessageId::random(),
            not_reached: vec![Nickname::from("slow-otter")],
        };
        assert!(super::is_pollable(&missed), "a poll reports it");
        assert!(wakes(&missed) && pushes(&missed), "it takes a turn");
    }

    /// The answer to an approval can overtake the end leg. Its notice then only ends the row: the
    /// agent sent the approval, so the end is no news, while a lost end that nobody asked for is.
    #[test]
    fn an_approved_end_notice_is_pollable_and_wakes_no_one() {
        let notice = |approved: bool| OutputEvent::TaskGap {
            notice: GapNotice {
                task_id: TaskId::from("550e8400-e29b-41d4-a716-446655440000"),
                peer: Nickname::from("calm-otter"),
                label: None,
                state: TaskState::Completed,
                text: None,
                truncated: false,
                review: false,
                waiting: Waiting::Nobody,
                approved,
                missing_result: None,
                after_result: None,
            },
        };
        assert!(
            super::is_pollable(&notice(true)),
            "the task list reads the end from the poll ring"
        );
        assert!(
            !wakes(&notice(true)) && !pushes(&notice(true)),
            "an end the agent asked for takes no turn"
        );
        assert!(
            wakes(&notice(false)) && pushes(&notice(false)),
            "a lost end nobody asked for does"
        );
    }

    fn receipt_frame_raw(to: Option<AuthorKey>, body: &str) -> Message {
        Message::new_app(
            &mesh(),
            &Nickname::from("author"),
            AppFrameParams::new(
                wire::app_tag(wire::RECEIPT),
                to,
                None,
                MessageBody::from(body),
            ),
        )
    }

    fn receipt_frame(to: Option<AuthorKey>, body: &str) -> Authored {
        view(receipt_frame_raw(to, body))
    }

    #[test]
    fn a_receipt_is_valid_only_when_directed_with_a_parseable_body() {
        let body = r#"{"ref":"abc","state":"delivered"}"#;
        let directed = classify(&receipt_frame(Some(key("peer")), body));
        assert!(
            directed.valid() && !directed.pushable(),
            "a directed receipt is valid and not pushed"
        );
        assert!(!classify(&receipt_frame(None, body)).valid(), "broadcast");
        assert!(
            !classify(&receipt_frame(Some(key("peer")), "{}")).valid(),
            "no ref or state"
        );
    }

    fn working_with_raw(note: Option<&str>, metadata: Option<serde_json::Value>) -> Message {
        let status = status_update_params::status_update(
            &mesh(),
            status_update_params::StatusUpdateParams {
                task_id: &TaskId::random(),
                state: TaskState::Working,
                note,
                metadata,
            },
        );
        Message::new_app(
            &mesh(),
            &Nickname::from("author"),
            AppFrameParams::new(
                wire::app_tag(wire::STATUS),
                Some(key("initiator")),
                None,
                status_update_params::payload_body(&status).expect("the test payload has a body"),
            ),
        )
    }

    fn working_with(note: Option<&str>, metadata: Option<serde_json::Value>) -> Authored {
        view(working_with_raw(note, metadata))
    }

    /// A push plugin hands the agent only what `pushes` stamps. A worker that completes with no
    /// artifact, or asks for credentials, leaves the initiator nothing else to learn it from.
    #[test]
    fn a_peers_end_and_auth_request_are_pushed() {
        let to = Some(key("initiator"));
        for state in [TaskState::Completed, TaskState::AuthRequired] {
            assert!(
                pushes(&task_event(status_frame_in(state, to), false)),
                "a peer's {state:?} leg is pushed"
            );
            assert!(
                !pushes(&task_event(status_frame_in(state, to), true)),
                "an own {state:?} leg is not"
            );
        }
        assert!(
            !pushes(&task_event(status_frame_in(TaskState::Working, to), false)),
            "a check-in is not pushed"
        );
    }

    /// The echo of an own `send_broadcast` or `send_msg` wakes nothing: it would count as unread
    /// and add the unread note to the very answer of the send.
    #[test]
    fn an_own_chat_echo_does_not_wake_the_bell() {
        let own = OutputEvent::Message {
            message: Box::new(chat_frame(None)),
            is_self: true,
            to_name: None,
        };
        assert!(!wakes(&own), "an own chat echo is quiet");
    }

    // A peer's routine check-in is data: it goes on the ring without a wake, like a
    // receipt. Only a question, an artifact and a terminal state wake the sender.
    #[test]
    fn a_peers_working_check_in_does_not_wake_the_bell() {
        let check_in = working_with(Some("built it"), None);
        assert!(
            !wakes(&task_event(check_in, false)),
            "a routine check-in is data, not news"
        );
        let to = Some(key("initiator"));
        for state in [
            TaskState::InputRequired,
            TaskState::Completed,
            TaskState::Failed,
        ] {
            assert!(
                wakes(&task_event(status_frame_in(state, to), false)),
                "a peer's {state:?} status wakes"
            );
        }
    }

    // The check-in rule binds the receiver too: a `working` leg with no text or no progress is
    // not taken in, and a beat is not a check-in.
    #[test]
    fn a_working_leg_without_text_or_progress_is_incomplete() {
        let progress = |percent: &str| {
            status_update_params::status_metadata(
                Waiting::Nobody,
                Some(percent.parse().expect("the test passes a percentage")),
                1,
            )
        };
        assert!(
            status_update_params::is_incomplete_checkin(&working_with_raw(None, None)),
            "a leg with neither text nor progress breaks the rule"
        );
        assert!(
            status_update_params::is_incomplete_checkin(&working_with_raw(Some("built"), None)),
            "a text alone says nothing of how far the work is"
        );
        assert!(
            status_update_params::is_incomplete_checkin(&working_with_raw(
                Some("  "),
                Some(progress("40"))
            )),
            "spaces say nothing of what changed"
        );
        assert!(
            !status_update_params::is_incomplete_checkin(&working_with_raw(
                Some("built"),
                Some(progress("40"))
            )),
            "both fields present is what the sender emits"
        );
        assert!(
            !status_update_params::is_incomplete_checkin(&working_with_raw(
                None,
                Some(status_update_params::beat_metadata(None))
            )),
            "a beat is plumbing every 30 s and carries no text"
        );
    }

    // A check-in whose progress moves into another quarter wakes the sender, so its
    // row can show the move; any other working status stays quiet.
    //
    // A check-in that parks the task stops the sender's alarm, so it rings the bell and is pushed
    // once: the sender's agent hears of a park it did not expect. One table for both rules.
    #[test]
    fn a_check_in_wakes_the_bell_only_when_its_quarter_moved() {
        let check_in = |checkin| OutputEvent::Task {
            message: Box::new(working_with(Some("built it"), None)),
            is_self: false,
            to_name: None,
            news: checkin,
        };
        let table = [
            (LegNews::Quiet, false, false),
            (LegNews::QuarterMoved, true, false),
            (LegNews::Parked, true, true),
        ];
        for (news, wake, push) in table {
            let event = check_in(news);
            assert_eq!(
                (wakes(&event), pushes(&event)),
                (wake, push),
                "a check-in that is news of {news:?}"
            );
        }
        let own = OutputEvent::Task {
            message: Box::new(working_with(Some("built it"), None)),
            is_self: true,
            to_name: None,
            news: LegNews::QuarterMoved,
        };
        assert!(!wakes(&own), "an own echo never wakes");
    }

    // The end that this node asked for (the worker completed on its approval) is no news to its
    // agent: the row shows it, and it neither wakes nor is pushed. The same end unasked is.
    #[test]
    fn an_end_that_this_node_asked_for_neither_wakes_nor_is_pushed() {
        let end = |news| OutputEvent::Task {
            message: Box::new(status_frame_in(TaskState::Completed, None)),
            is_self: false,
            to_name: None,
            news,
        };
        assert_eq!(
            (
                wakes(&end(LegNews::Expected)),
                pushes(&end(LegNews::Expected))
            ),
            (false, false),
            "an approved end is the one the agent asked for"
        );
        assert_eq!(
            (wakes(&end(LegNews::Quiet)), pushes(&end(LegNews::Quiet))),
            (true, true),
            "an end the agent did not ask for asks it to act"
        );
    }

    // A beat is plumbing: it does not wake, whether or not the filter of the poll lets it by.
    #[test]
    fn a_beat_never_wakes_the_bell() {
        let beat = OutputEvent::Task {
            message: Box::new(working_with(
                None,
                Some(status_update_params::beat_metadata(None)),
            )),
            is_self: false,
            to_name: None,
            news: LegNews::QuarterMoved,
        };
        assert!(!wakes(&beat), "a beat is liveness, so it rings nothing");
    }

    // One rule for the bell of a pulling agent and the push of a plugin: the first alarms ask
    // the initiator to act unless the worker waits on its user; later ones are only shown.
    #[test]
    fn an_overdue_alarm_wakes_and_pushes_while_it_asks_to_act() {
        let overdue = |alarm: u32, waiting: Waiting| OutputEvent::TaskOverdue {
            notice: crate::output_event::OverdueNotice {
                task_id: TaskId::random(),
                peer: Nickname::from("worker"),
                label: None,
                age_secs: 600,
                waiting,
                not_picked_up: false,
                alarm,
            },
        };
        let table = [
            (1, Waiting::Nobody, true),
            (2, Waiting::Nobody, true),
            (3, Waiting::Nobody, true),
            (4, Waiting::Nobody, false),
            (1, Waiting::User, false),
            (2, Waiting::User, false),
            (3, Waiting::User, false),
            (4, Waiting::User, false),
        ];
        for (alarm, waiting, acts) in table {
            let event = overdue(alarm, waiting);
            assert_eq!(
                (wakes(&event), pushes(&event)),
                (acts, acts),
                "alarm {alarm}, waiting on {waiting:?}"
            );
        }
    }

    /// The RPC path of a follow-up: a relay can replay it, and only the first copy restarts the
    /// check-in clock. The test goes through the same function the daemon calls.
    #[test]
    fn a_replayed_rpc_follow_up_does_not_move_the_clock() {
        let mut app = A2aApp::new();
        let start = Instant::now();
        let task_id = TaskId::random();
        let opened = serve_at(&mut app, &stamped(Some(&task_id), Some(1)), start)
            .expect("a brief opens the task");
        let follow_up = stamped(Some(&task_id), Some(2));
        let first = start + Duration::from_secs(10);
        let replay = start + Duration::from_secs(100);
        let leg = serve_at(&mut app, &follow_up, first).expect("the follow-up names an open task");
        assert!(leg.news, "the first copy is new");
        let replayed =
            serve_at(&mut app, &follow_up, replay).expect("a replay is still a valid leg");
        assert!(!replayed.news, "the second copy is a replay");
        assert_eq!(
            app.tasks[&opened.task_id].last_skill_activity, first,
            "the replay left the clock where the first copy set it"
        );
    }

    /// The worker's daemon takes `mesh:approve` as an approval only on its own record of a result
    /// in review, from the task's initiator: from a third peer, or on a task that works, the flag
    /// approves nothing and the message is an ordinary follow-up.
    #[test]
    fn only_the_initiator_approves_and_only_a_result_in_review() {
        let mut app = A2aApp::new();
        let task_id = TaskId::random();
        serve_at(&mut app, &stamped(Some(&task_id), Some(1)), Instant::now())
            .expect("a brief opens the task");
        let mut approval = stamped(Some(&task_id), Some(2));
        status_update_params::mark_approval(&mut approval);
        let initiator = key("initiator");
        assert!(
            !super::approves_review(&app, &approval, &initiator),
            "a task that works waits on no review"
        );
        assert!(
            super::approval_refusal(&app, &approval, &initiator).is_some(),
            "and its initiator hears that the approval was not taken"
        );
        assert!(
            super::approval_refusal(&app, &approval, &key("bystander")).is_none(),
            "a third peer is refused as no party, elsewhere"
        );
        let rec = app
            .tasks
            .get_mut(&task_id)
            .expect("the brief opened the record");
        rec.phase = TaskPhase::InReview;
        rec.seqs.apply(2);
        assert!(
            super::approves_review(&app, &approval, &initiator),
            "the approval names no result, so it means result 2, which is in review"
        );
        assert!(
            super::approval_refusal(&app, &approval, &initiator).is_none(),
            "an approval of a result in review is taken"
        );
        assert!(
            !super::approves_review(&app, &approval, &key("bystander")),
            "a third peer approves nothing"
        );
        assert!(
            !super::approves_review(&app, &stamped(Some(&task_id), Some(2)), &initiator),
            "a follow-up without the flag is no approval"
        );

        // On a task that this node opened, a `mesh:approve` of the worker settles none of our legs:
        // only the worker's legs are proven by the initiator's approval.
        let opened = TaskId::random();
        app.tasks.insert(
            opened.clone(),
            TaskRecord::open(
                (key("worker"), Nickname::from("worker")),
                TaskRole::Initiator,
                TaskPhase::of_state(TaskState::InputRequired),
                Instant::now(),
            ),
        );
        assert!(
            !super::serves_for(&app, &opened, &key("worker")),
            "the worker of a task we opened proves nothing about our own legs"
        );
    }

    /// The decision behind an approval, once its completion is known: a sent completion leaves the
    /// worker's agent nothing to do, so the approval stays off the surface; a completion that could
    /// not be sent surfaces the approval as the follow-up it would have been, and the reminder
    /// repeats it.
    #[test]
    fn an_approval_whose_completion_failed_reaches_the_agent() {
        let (live_tx, mut live) = mpsc::unbounded_channel();
        let mut app = A2aApp::new_with_io(SurfacedIo::new(Output::capture(live_tx)));
        let task_id = TaskId::random();
        serve_at(&mut app, &stamped(Some(&task_id), Some(1)), Instant::now())
            .expect("a brief opens the task");
        while live.try_recv().is_ok() {}
        let mut approval = stamped(Some(&task_id), Some(2));
        status_update_params::mark_approval(&mut approval);
        let initiator = (key("initiator"), Nickname::from("initiator"));
        let remote = super::RemoteMessage {
            payload: &approval,
            requester: (&initiator.0, &initiator.1),
            task_id: &task_id,
            label: None,
            brief: false,
        };
        let room = (MeshId::from("test"), Nickname::from("worker"));

        super::settle_approval(&mut app, &remote, true, (&room.0, &room.1));
        assert!(
            live.try_recv().is_err(),
            "a sent completion leaves the agent nothing to read"
        );
        super::settle_approval(&mut app, &remote, false, (&room.0, &room.1));
        assert!(
            matches!(
                live.try_recv(),
                Ok(OutputEvent::TaskMessage { is_self: false, .. })
            ),
            "the agent closes by hand what its daemon could not"
        );
        assert!(
            app.tasks[&task_id].unanswered.is_some(),
            "and the reminder repeats the approval until it does"
        );
    }

    /// A `SendMessage` as the initiator's daemon stamps it: the task id it minted and the seq.
    fn stamped(task_id: Option<&TaskId>, seq: Option<u64>) -> crate::a2a::Message {
        let mut message = crate::a2a::Message::text(crate::a2a::Role::User, "build it");
        message.task_id = task_id.cloned();
        message.metadata = seq.map(|seq| serde_json::json!({ super::META_SEQ: seq }));
        message
    }

    /// Apply `message` from `peer` to `app` as an RPC sent `sent_at`, served at `now`.
    fn serve_sent(
        app: &mut A2aApp,
        message: &crate::a2a::Message,
        (peer, sent_at, now): (&str, UnixSecs, Instant),
    ) -> Result<RemoteLeg, RpcError> {
        let request = RemoteRequest {
            key: &key(peer),
            name: &Nickname::from(peer),
            sent_at,
        };
        apply_remote_leg(message, &request, app, now)
    }

    /// Apply `message` from `peer` to `app` as a fresh, in-time RPC.
    fn serve(
        app: &mut A2aApp,
        message: &crate::a2a::Message,
        peer: &str,
    ) -> Result<RemoteLeg, RpcError> {
        let sent = (peer, UnixSecs::now(), Instant::now());
        serve_sent(app, message, sent)
    }

    /// The worker completed, the send stayed unconfirmed and the initiator did not get it. The
    /// follow-up of the initiator then reads the end in the answer.
    #[test]
    fn the_answer_to_a_follow_up_ends_the_task_that_the_worker_completed_unheard() {
        let task_id = TaskId::random();
        let record = |name: &str, role, phase| {
            let peer = (key(name), Nickname::from(name));
            let record = TaskRecord::open(peer, role, phase, Instant::now());
            let mut app = A2aApp::new();
            app.tasks.insert(task_id.clone(), record);
            app
        };
        let mut worker = record("initiator", TaskRole::Receiver, TaskPhase::Offered);
        let mut initiator = record("worker", TaskRole::Initiator, TaskPhase::Offered);
        let params = status_update_params::StatusUpdateParams::new(&task_id, TaskState::Completed)
            .with_metadata(serde_json::json!({ super::META_SEQ: 1 }));
        let payload = status_update_params::status_update(&mesh(), params);
        let body = serde_json::to_string(&payload).expect("a test value is valid");
        let echo = Message::new_app(
            &mesh(),
            &Nickname::from("worker"),
            AppFrameParams::new(
                wire::app_tag(wire::STATUS),
                Some(key("initiator")),
                None,
                MessageBody::try_new(&body).expect("a test value is valid"),
            ),
        )
        .sign(&Identity::generate())
        .authored();
        let (verdict, delivered) = oneshot::channel();
        worker.queue_own_leg(
            DeliveredLeg {
                echo,
                task_id: task_id.clone(),
            },
            delivered,
        );
        verdict
            .send(SendVerdict::Unconfirmed("no answer".to_owned()))
            .expect("the queue holds the receiver");

        worker.settle_own_legs_of(&task_id, None);
        serve(&mut worker, &stamped(Some(&task_id), Some(2)), "initiator")
            .expect("the worker holds the task");
        let task = rpc_error::get_task(&worker, &task_id, &mesh()).expect("the task is held");
        let reply = rpc_error::reply_body(Ok(serde_json::json!({ "task": task }))).to_string();
        task_record::note_follow_up_sent(
            &mut initiator.tasks,
            &task_id,
            &key("worker"),
            (2, Instant::now()),
        );
        let (responder, _answer) = oneshot::channel();
        initiator.a2a_waiters.push(A2aWaiter {
            corr: wire::corr_id("follow-up"),
            peer_key: key("worker"),
            deadline: tokio::time::Instant::now() + Duration::from_mins(5),
            responder: A2aResponder::Typed(responder),
            opening: None,
            mesh: mesh(),
            follow_up: Some(FollowUp {
                task_id: task_id.clone(),
                seq: 2,
                approves: false,
            }),
        });
        initiator.fulfill_a2a_waiter(&wire::corr_id("follow-up"), &key("worker"), &reply);

        assert_eq!(
            initiator.tasks[&task_id].state(),
            TaskState::Completed,
            "the snapshot repairs the lost end"
        );
    }

    /// Apply `message` from the initiator to `app`, served at `now`.
    fn serve_at(
        app: &mut A2aApp,
        message: &crate::a2a::Message,
        now: Instant,
    ) -> Result<RemoteLeg, RpcError> {
        let sent = ("initiator", UnixSecs::now(), now);
        serve_sent(app, message, sent)
    }

    /// The worker serves only what the initiator's daemon stamped: a task id and a `mesh:seq`.
    #[test]
    fn a_message_without_a_task_id_or_a_seq_is_refused() {
        let mut app = A2aApp::new();
        let task_id = TaskId::random();
        for message in [stamped(None, Some(1)), stamped(Some(&task_id), None)] {
            let error = serve(&mut app, &message, "initiator")
                .expect_err("a message that lacks the task id or the seq has no place in a task");
            assert_eq!(error.code, -32602, "the refusal is an invalid-params error");
        }
        assert!(app.tasks.is_empty(), "a refused message opens nothing");
    }

    /// Seq 1 with an id that nobody holds opens the task under the initiator's id.
    #[test]
    fn an_opening_with_an_unheld_id_opens_the_task_under_that_id() {
        let mut app = A2aApp::new();
        let task_id = TaskId::random();

        let opened = serve(&mut app, &stamped(Some(&task_id), Some(1)), "initiator")
            .expect("an opening with an unheld id is admitted");

        assert!(opened.news, "the first copy of the opening is new");
        assert!(opened.brief, "the message is the brief");
        let rec = &app.tasks[&task_id];
        assert_eq!(
            rec.state(),
            TaskState::Submitted,
            "the opening leaves it submitted"
        );
        assert_eq!(
            rec.seqs.taken_in(),
            1,
            "the record took the seq of the opening in"
        );
    }

    /// A second opening for a held id from the same peer is a replay: it changes nothing.
    #[test]
    fn a_second_opening_from_the_same_peer_is_not_news() {
        let mut app = A2aApp::new();
        let task_id = TaskId::random();
        serve(&mut app, &stamped(Some(&task_id), Some(1)), "initiator")
            .expect("the first opening is admitted");

        let again = serve(&mut app, &stamped(Some(&task_id), Some(1)), "initiator")
            .expect("a duplicate opening still gets the snapshot");

        assert!(!again.news, "a duplicate opening is not news");
        assert_eq!(
            app.tasks.len(),
            1,
            "a duplicate opening opens no second task"
        );
    }

    /// A peer that does not hold the task gets the answer of an id that nobody holds, so the
    /// reply does not say which ids exist.
    #[test]
    fn a_task_of_another_peer_answers_like_an_unknown_id() {
        let mut app = A2aApp::new();
        let held = TaskId::random();
        serve(&mut app, &stamped(Some(&held), Some(1)), "initiator")
            .expect("the opening is admitted");
        let unknown = TaskId::random();
        let nobody = serve(&mut app, &stamped(Some(&unknown), Some(2)), "stranger")
            .expect_err("a follow-up for an unknown id is refused");

        for seq in [1, 2] {
            let stranger = serve(&mut app, &stamped(Some(&held), Some(seq)), "stranger")
                .expect_err("a peer that is not the party is refused");
            assert_eq!(
                stranger.code, nobody.code,
                "seq {seq}: the code is the same"
            );
            assert_eq!(
                stranger.message, nobody.message,
                "seq {seq}: the text is the same"
            );
        }
        assert_eq!(
            app.tasks[&held].peer,
            Nickname::from("initiator"),
            "the owner is unchanged"
        );
    }

    /// A requester that the record names as its counterparty may still not drive the task, when
    /// this node opened it: the answer is that of an unknown id, and no counter moves.
    #[test]
    fn a_message_for_a_task_that_we_opened_is_refused_like_an_unknown_id() {
        let mut app = A2aApp::new();
        let opened = TaskId::random();
        app.tasks.insert(
            opened.clone(),
            TaskRecord::open(
                (key("worker"), Nickname::from("worker")),
                TaskRole::Initiator,
                TaskPhase::of_state(TaskState::Submitted),
                Instant::now(),
            ),
        );
        let unknown = serve(
            &mut app,
            &stamped(Some(&TaskId::random()), Some(2)),
            "worker",
        )
        .expect_err("an unheld id is refused");

        for seq in [1, 2, u64::MAX] {
            let refused = serve(&mut app, &stamped(Some(&opened), Some(seq)), "worker")
                .expect_err("a task that we opened is not ours to serve");
            assert_eq!(
                refused.code, unknown.code,
                "seq {seq}: the code is the same"
            );
            assert_eq!(
                refused.message, unknown.message,
                "seq {seq}: the text is the same"
            );
        }
        assert_eq!(
            app.tasks[&opened].seqs.sent(),
            0,
            "the refused message moved no counter"
        );
        assert_eq!(app.tasks[&opened].seqs.taken_in(), 0, "and took no seq in");
    }

    /// Only an opening can create a task: a follow-up for an id that nobody holds is refused.
    #[test]
    fn a_follow_up_for_an_unheld_id_is_refused() {
        let mut app = A2aApp::new();
        let task_id = TaskId::random();

        let error = serve(&mut app, &stamped(Some(&task_id), Some(2)), "initiator")
            .expect_err("seq 2 has no task to follow up");

        assert_eq!(error.code, -32602, "the refusal is an invalid-params error");
        assert!(app.tasks.is_empty(), "a refused follow-up creates no task");
    }

    /// A relay can hold an opening back for hours: past the task timeout it opens nothing.
    #[test]
    fn an_opening_older_than_the_task_timeout_is_refused() {
        let mut app = A2aApp::new();
        let task_id = TaskId::random();
        let old = UnixSecs::now() - Duration::from_secs(tuning::task_timeout_secs() + 5);

        let sent = ("initiator", old, Instant::now());
        let error = serve_sent(&mut app, &stamped(Some(&task_id), Some(1)), sent)
            .expect_err("a stale opening is refused");

        assert_eq!(error.code, -32602, "the refusal is an invalid-params error");
        assert!(app.tasks.is_empty(), "a stale opening creates no task");
    }

    fn chat_from(identity: &Identity) -> Authored {
        msg_frame_raw(None).sign(identity).authored()
    }

    // A relay can deliver a chat line again once the engine has forgotten its key.
    // It must not surface again as a new visible line, up to hours late.
    #[test]
    fn a_chat_line_surfaces_once() {
        let mut surfaced = BoundedFifoSet::new(8);
        let chat = chat_from(&Identity::generate());
        surfaced.insert(chat.dedup_key());
        assert!(
            is_replayed_chat(&surfaced, &chat),
            "a surfaced chat is recognized as replayed"
        );
    }

    // The key is the engine's `(pubkey, id)`: another author reusing the id
    // (a signed forgery) must not hide the real line.
    #[test]
    fn the_same_id_from_another_author_still_surfaces() {
        let mut surfaced = BoundedFifoSet::new(8);
        let chat = chat_from(&Identity::generate());
        surfaced.insert(chat.dedup_key());
        let forgery = (*chat).clone().sign(&Identity::generate()).authored();
        assert!(
            !is_replayed_chat(&surfaced, &forgery),
            "a forged chat is not a replay"
        );
    }

    // `surface_chat` records a line only once it was really printed, and keeps
    // returning the handler's loggability for a replay: a line we refuse to
    // log is one every peer's digest re-offers.
    #[test]
    fn surface_chat_records_only_printed_lines_and_keeps_loggability() {
        let mut app = A2aApp::new();
        let chat = chat_from(&Identity::generate());

        // A msg addressed to someone else: the handler declines, nothing recorded.
        assert!(
            !surface_chat(&chat, true, &mut app, |_, _| false),
            "a chat is not surfaced when the gate refuses it"
        );
        assert!(
            !is_replayed_chat(&app.surfaced_chat, &chat),
            "a refused chat is not recorded"
        );

        // Before the join horizon: logged but not printed, nothing recorded.
        assert!(
            surface_chat(&chat, false, &mut app, |_, _| true),
            "a fresh chat surfaces"
        );
        assert!(
            !is_replayed_chat(&app.surfaced_chat, &chat),
            "a surfaced chat is recorded"
        );

        // Printed once, then recorded.
        assert!(
            surface_chat(&chat, true, &mut app, |_, surface| {
                assert!(surface, "a new line surfaces");
                true
            }),
            "a chat surfaces once the callback accepts it"
        );
        assert!(
            is_replayed_chat(&app.surfaced_chat, &chat),
            "a surfaced chat is recorded as a replay"
        );

        // The replay: kept off the surface, still logged.
        assert!(
            surface_chat(&chat, true, &mut app, |_, surface| {
                assert!(!surface, "a replay does not surface");
                true
            }),
            "a chat is not surfaced twice"
        );
    }

    #[test]
    fn broadcast_chat_is_pushed_but_an_rpc_request_is_not() {
        let message = classify(&app_frame(wire::BROADCAST));
        assert!(
            message.pushable(),
            "broadcast chat is pushed, because every member reads it"
        );
        let request = classify(&app_frame(wire::REQ));
        assert!(
            !request.pushable(),
            "an RPC request is plumbing, not pushed"
        );
    }

    #[test]
    fn dm_is_pushed() {
        let dm = classify(&msg_frame(Some(key("bob"))));
        assert!(dm.pushable(), "a msg is pushed");
    }

    #[test]
    fn every_directed_tag_seals_and_broadcast_chat_does_not() {
        for tag in [
            wire::MSG,
            wire::STATUS,
            wire::ARTIFACT,
            wire::REQ,
            wire::RESP,
            wire::RECEIPT,
        ] {
            assert!(seals(tag), "{tag} is sealed to its addressee");
        }
        assert!(!seals(wire::BROADCAST), "broadcast chat is public");
        assert!(!seals("admin"), "an unknown tag is never sealed");
    }

    #[test]
    fn unknown_tag_is_invalid_and_not_pushed() {
        let cls = classify(&app_frame("admin"));
        assert!(!cls.valid(), "an unknown tag fails the boundary gate");
        assert!(
            !cls.pushable(),
            "an unknown tag is not pushed, because the agent has no use for it"
        );
        assert!(
            !cls.beat(),
            "a frame that fails the gate must not count as proof that its author is alive"
        );
    }

    #[test]
    fn non_app_kinds_have_no_classification_effect() {
        let peer_info = classify(&view(Message::new_peer_info(
            &mesh(),
            &Nickname::from("author"),
            MessageBody::from("{}"),
        )));
        assert!(
            !peer_info.pushable(),
            "the engine owns peer info, so the app must not push it"
        );
        let _ = MessageKind::PeerInfo;
    }

    // ① A forged broadcast status (`to: None`) — even with a well-formed body —
    // must fail the boundary gate, so it is dropped before it can retain/push
    // on every peer. (`a2a_artifact` shares the directed-only rule.)
    #[test]
    fn broadcast_status_is_invalid() {
        let cls = classify(&status_frame(None));
        assert!(
            !cls.valid(),
            "a2a_status is directed-only; a `to: None` status is a forged broadcast"
        );
    }

    // ② Each chat tag is pinned to one addressing, and together these two are
    // the privacy boundary: a directed `a2a_broadcast` would be a private line
    // dressed as gossip-wide, and a broadcast `a2a_msg` would be a msg handed to
    // every peer.
    #[test]
    fn directed_broadcast_is_invalid() {
        let cls = classify(&chat_frame(Some(key("bob"))));
        assert!(
            !cls.valid(),
            "a2a_broadcast is broadcast-only; a directed one must not cross the gate"
        );
    }

    #[test]
    fn broadcast_dm_is_invalid() {
        let cls = classify(&msg_frame(None));
        assert!(
            !cls.valid(),
            "a2a_msg is directed-only; a `to: None` msg would reach every peer"
        );
    }

    // A msg whose payload declares `mesh-broadcast` is a broadcast replayed under
    // the directed tag — the extension is a gate, not decoration.
    #[test]
    fn dm_declaring_the_broadcast_extension_is_invalid() {
        let sw = mesh();
        let payload = status_update_params::compose_broadcast(&sw, "hi");
        let id = MessageId::try_new(payload.message_id.as_str())
            .expect("the payload carries a valid message id");
        let body =
            status_update_params::payload_body(&payload).expect("the test payload has a body");
        let frame = Message::new_app(
            &sw,
            &Nickname::from("author"),
            AppFrameParams::new(wire::app_tag(wire::MSG), Some(key("bob")), None, body),
        )
        .id(id);
        assert!(
            !classify(&view(frame)).valid(),
            "a frame that is not a valid view is classified invalid"
        );
    }

    // No regression: legitimate addressing still classifies valid.
    #[test]
    fn legitimate_addressing_stays_valid() {
        assert!(
            classify(&status_frame(Some(key("bob")))).valid(),
            "a directed status is valid"
        );
        assert!(
            classify(&chat_frame(None)).valid(),
            "a broadcast chat message is valid"
        );
        assert!(
            classify(&msg_frame(Some(key("bob")))).valid(),
            "a directed chat message is valid"
        );
    }
}

#[cfg(test)]
mod properties {
    use std::collections::BTreeMap;

    use arbitrary::{Result, Unstructured};
    use habilis_network::protocol::messages::Verified;
    use habilis_network::protocol::{
        AppFrameParams, AuthorKey, MeshId, Message, MessageBody, MessageId, Nickname,
    };
    use habilis_network_property::Property;

    use crate::a2a::status_update_params::StatusUpdateParams;
    use crate::a2a::{TaskId, TaskState, status_update_params, wire};
    use crate::emission::{OutputEvent, simple_event};
    use crate::output_event::LegNews;
    use crate::property_input;

    /// A frame of one of the 4 pushed tags, its body and its id as sent or damaged.
    fn frame(input: &mut Unstructured<'_>) -> Result<Option<(Message, &'static str)>> {
        let mesh = MeshId::from("test");
        let task_id = TaskId::from("550e8400-e29b-41d4-a716-446655440000");
        let tags = [wire::BROADCAST, wire::MSG, wire::STATUS, wire::ARTIFACT];
        let tag = *input.choose(&tags)?;
        let chat = if tag == wire::MSG {
            status_update_params::compose_msg(&mesh, "hi")
        } else {
            status_update_params::compose_broadcast(&mesh, "hi")
        };
        let valid = match tag {
            wire::STATUS => {
                status_update_params::payload_body(&status_update_params::status_update(
                    &mesh,
                    StatusUpdateParams::new(&task_id, TaskState::Working),
                ))
            }
            wire::ARTIFACT => status_update_params::payload_body(
                &status_update_params::artifact_update(&mesh, &task_id, "done", 1),
            ),
            _ => status_update_params::payload_body(&chat),
        };
        let valid = valid.expect("a built payload serializes");
        let sent = if input.arbitrary()? {
            valid.as_str().to_owned()
        } else {
            property_input::near(input, valid.as_str())?
        };
        let Ok(body) = MessageBody::try_new(&sent) else {
            return Ok(None);
        };
        let id = MessageId::try_new(chat.message_id.as_str()).expect("an a2a id is a frame id");
        // The gate takes a broadcast with no address and each other tag with one. 1 frame of 8 has
        // the wrong one, so that the refusal runs too.
        let directed = (tag != wire::BROADCAST) != (input.int_in_range(0_u8..=7)? == 0);
        let to = directed.then(|| AuthorKey::from([1; 32]));
        let params = AppFrameParams::new(wire::app_tag(tag), to, None, body);
        Ok(Some((
            Message::new_app(&mesh, &Nickname::from("bob"), params).id(id),
            tag,
        )))
    }

    /// A frame that passes the gate reaches the printers, which have `unreachable!` and `expect`.
    #[test]
    fn prop_a_frame_that_the_gate_takes_prints_as_one_line() {
        let mut printed = BTreeMap::new();
        Property::new(4096).check(|input| {
            let Some((message, tag)) = frame(input)? else {
                return Ok(());
            };
            let message = Verified::fixture_unchecked(message, AuthorKey::from([2; 32])).authored();
            if !super::classify(&message).valid() {
                return Ok(());
            }
            let message = Box::new(message);
            let event = if matches!(tag, wire::STATUS | wire::ARTIFACT) {
                OutputEvent::Task {
                    message,
                    is_self: false,
                    to_name: None,
                    news: LegNews::Quiet,
                }
            } else {
                OutputEvent::Message {
                    message,
                    is_self: false,
                    to_name: None,
                }
            };
            let line = simple_event::event_json(&event).expect("a taken frame has a line");
            assert!(
                !line.contains('\n'),
                "a reader takes 1 event from each line"
            );
            *printed.entry(tag).or_insert(0_u32) += 1;
            Ok(())
        });

        let floor = property_input::REACH_FLOOR;
        assert!(
            printed.len() == 4 && printed.values().all(|count| *count >= floor),
            "too few frames of a tag reached the printer: {printed:?}"
        );
    }
}
