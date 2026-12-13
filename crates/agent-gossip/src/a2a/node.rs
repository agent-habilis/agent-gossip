use std::collections::HashSet;
use std::time::{Duration, Instant};

use habilis_network::embed::{
    AppClass, EventLoopState, HandlerCtx, InboundApp, IpcRequest, NodeApp, NodeDriver,
};
use habilis_network::protocol::messages::Authored;
use habilis_network::protocol::{
    AppTag, AuthorKey, DedupKey, Message, MessageBody, MessageKind, Nickname, UnixSecs,
};
use habilis_network::runtime::state_file::StateFile;
use habilis_network::util::bounded_fifo_set::BoundedFifoSet;
use tokio::sync::oneshot;
use tokio::time::Instant as TokioInstant;

use crate::a2a::a2a_app::{A2aApp, A2aResponder};
use crate::a2a::extensions::META_SEQ;
use crate::a2a::ipc_command::IpcCommand;
use crate::a2a::receipt::{Receipt, ReceiptState, send_receipt};
use crate::a2a::rpc_error::{A2aOp, A2aRequest, RpcError};
use crate::a2a::session_request::SessionRequest;
use crate::a2a::task_record::Signer;
use crate::a2a::{
    broadcast_params, ipc_command, rpc_error, served, status_update_params, task_record, tuning,
    wire,
};
use crate::cli::bell;
use crate::emission;
use crate::emission::InMesh;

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
        // A directed, correlated RPC frame (request/response) is plumbing —
        // never retained. Everything else is content routed to its lifecycle
        // handler, which decides loggability.
        let tag = message.kind.app_tag().map(AppTag::as_str);
        if tag == Some(wire::REQ) || tag == Some(wire::RESP) {
            handle_a2a_rpc(message, state, self, context).await;
            return false;
        }
        // Only a task leg shows the member, and the lookup copies the whole roster.
        let task_leg = tag == Some(wire::STATUS) || tag == Some(wire::ARTIFACT);
        let inbound = Inbound {
            message,
            member: task_leg
                .then(|| proven_member(state, &message.key()))
                .flatten(),
        };
        let routed = route_content(inbound, surfaceable, self, context);
        answer_beats(self, state, context).await;
        if routed.fresh_for_us {
            let receipt = Receipt {
                ref_id: message.id.as_str().to_owned(),
                state: ReceiptState::Delivered,
            };
            send_receipt(state, context, &message.key(), &receipt).await;
        }
        routed.loggable
    }

    async fn on_peer_left(
        &mut self,
        key: &AuthorKey,
        nickname: &Nickname,
        _state: &mut EventLoopState,
        _ctx: &HandlerCtx<'_>,
    ) {
        self.peer_left((key, nickname));
    }

    async fn on_peer_sync(
        &mut self,
        peer: &AuthorKey,
        state: &mut EventLoopState,
        context: &HandlerCtx<'_>,
    ) {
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

    fn init_state_file(&self, state_file: Option<&StateFile>) {
        let Some(state_file) = state_file else {
            return;
        };
        // The `a2a_port` / `a2a_token` keys are a documented contract — the
        // manual specifies them and the skills read them — so they are named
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
        state_file.set_discovery(fields);
    }

    async fn on_tick(&mut self, state: &mut EventLoopState, context: &HandlerCtx<'_>) {
        self.drain_pending_cancel_acks();
        // Clone the render sink into a local so it doesn't alias the `&mut self`
        // passed alongside it.
        let out = self.output.clone();
        broadcast_params::retain_sent_legs(self, state);
        task_record::tick_task_sweep(state, self, context, &out).await;
        task_record::tick_task_keepalive(state, self, context).await;
        task_record::tick_checkins(self);
        // Chase down any stalled big (unlogged) shard groups: ask their authors
        // to re-send the missing shards from their sender-side cache.
        broadcast_params::send_shard_repair_requests(
            context.mesh,
            context.author,
            state,
            context.sender,
        )
        .await;
    }

    async fn on_shutdown(&mut self, _state: &mut EventLoopState, _context: &HandlerCtx<'_>) {
        // Empty out any parked A2A-call waiters so a held call returns a
        // clean timeout, then close the blob-serving endpoint (dropping its
        // store removes the `<nick>.blobs/` spool).
        self.close_a2a_waiters();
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

    async fn handle_ipc(
        &mut self,
        request: IpcRequest<'_, IpcCommand>,
        state: &mut EventLoopState,
        context: &HandlerCtx<'_>,
    ) -> bool {
        ipc_command::handle_ipc_command(request, self, state, context).await
    }
}

/// Whether the local agent is reading: `(bell armed, seconds since its last
/// poll)`. One source for `mesh/reader.get` and for the reader keys of our beats.
pub(crate) fn reader_liveness(app: &A2aApp, context: &HandlerCtx<'_>) -> (bool, Option<u64>) {
    // A CLI bell holds the OS lock. A parked cursor-less long fetch in process
    // is a bell too. An MCP fetch always passes a cursor, so it is a read only.
    let bell = bell::is_armed(context.mesh.as_ref(), context.author.as_str())
        || app.surfaced.has_parked_bell();
    (
        bell,
        app.surfaced.last_poll_secs_ago(tokio::time::Instant::now()),
    )
}

/// Whether a surfaced event should wake a parked `poll --long` bell: anything
/// the agent must see (`is_visible`) or act on (a task interaction). State and
/// meta document echoes, `fork`, and presence `alive` beats stay in the ring —
/// consumable in the next batch — but never ring the bell on their own, so a
/// self meta report at session start cannot cost the agent a wake-up turn.
/// The agent's own task echoes are quiet for the same reason: it already holds
/// the id of every leg it sent, and an echo landing right after a re-arm rang
/// the bell for nothing and made the Stop hook refuse the turn.
///
/// A peer's routine check-in (a `working` status) is data, not news: it goes on
/// the ring without a wake, like a receipt, and the sender's skill updates its
/// badge on the next batch. It wakes only when its progress moves into another
/// quarter, so the sender's row can show the move. An alarm that says the worker
/// waits on its user is shown but does not wake either, since there is nothing
/// to do.
pub(crate) fn wakes(event: &emission::OutputEvent) -> bool {
    use emission::OutputEvent;
    if is_self_task_echo(event) {
        return false;
    }
    match event {
        OutputEvent::TaskOverdue { notice } => !notice.waiting_user,
        // A beat is plumbing: it never wakes, whatever else the filter of the poll does.
        OutputEvent::Task { message, .. } if is_beat_frame(message) => false,
        OutputEvent::Task {
            message,
            quarter_moved,
            ..
        } if is_working_checkin(message) => *quarter_moved,
        OutputEvent::Task { .. }
        | OutputEvent::TaskMessage { .. }
        | OutputEvent::TaskTimeout { .. }
        | OutputEvent::CheckinDue { .. }
        | OutputEvent::TaskGap { .. } => true,
        OutputEvent::Message { .. }
        | OutputEvent::Presence { .. }
        | OutputEvent::PingReport { .. }
        | OutputEvent::PeerTimeout { .. }
        | OutputEvent::PeerReturn { .. }
        | OutputEvent::Receipt { .. }
        | OutputEvent::StateChanged { .. }
        | OutputEvent::EventsLost { .. }
        | OutputEvent::NicknameHeld { .. }
        | OutputEvent::Info { .. }
        | OutputEvent::Error { .. }
        | OutputEvent::Ready { .. } => emission::simple_event::is_visible(event),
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
        !status_update_params::is_beat(&payload)
            && payload.status.state == super::TaskState::Working
    })
}

fn is_self_task_echo(event: &emission::OutputEvent) -> bool {
    matches!(
        event,
        emission::OutputEvent::Task { is_self: true, .. }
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

/// A frame and the member key that its sender proved.
#[derive(Clone, Copy)]
struct Inbound<'caller> {
    message: &'caller Authored,
    member: Option<AuthorKey>,
}

/// Route a content frame — chat, or one of the three task shapes — to its
/// lifecycle handler. `loggable` is false for a directed frame addressed
/// elsewhere or a liveness beat. `fresh_for_us` is true for a directed msg or
/// task leg that reached us for the first time, inside our join horizon: the
/// only frames that earn a delivery receipt. A frame from before the horizon is
/// never surfaced, so a receipt for it would claim a delivery nobody sees.
fn route_content(
    inbound: Inbound<'_>,
    surfaceable: bool,
    app: &mut A2aApp,
    context: &HandlerCtx<'_>,
) -> Routed {
    let message = inbound.message;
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
                    out.print_message(
                        InMesh {
                            mesh: context.mesh,
                            message,
                        },
                        false,
                        None,
                    );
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
                handle_msg(out, message, surface, context)
            });
            Routed {
                loggable,
                fresh_for_us,
            }
        }
        (wire::STATUS | wire::ARTIFACT, Some(_)) => {
            handle_task_leg(inbound, surfaceable, app, context)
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
        app.confirm_cancel_receipt(&receipt.ref_id, message.key());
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

/// Do what the beat of the frame just handled calls for. A beat of a worker that shows a leg that
/// never arrived makes this node ask the worker for its task, and a beat of a peer that is still at
/// work on a task that this node ended makes it send the end again. Everything else is plumbing.
async fn answer_beats(app: &mut A2aApp, state: &mut EventLoopState, context: &HandlerCtx<'_>) {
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
    if app.owes_ends() {
        task_record::send_owed_ends(state, app, context).await;
    }
}

/// Process an inbound task leg (a task-related `a2a_status` or `a2a_artifact`)
/// addressed to us: advance the coarse state machine, then surface it via the
/// lifecycle layer. The caller checks the addressee — a third-party relay
/// tracks nothing.
fn handle_task_leg(
    inbound: Inbound<'_>,
    surfaceable: bool,
    app: &mut A2aApp,
    context: &HandlerCtx<'_>,
) -> Routed {
    let message = inbound.message;
    #[cfg(feature = "adversarial")]
    if app.legs_to_drop > 0 && !is_beat_frame(message) {
        app.legs_to_drop -= 1;
        return Routed::default();
    }
    let mut surface = surfaceable;
    let mut replay = false;
    let mut quarter_moved = false;
    // The receiver's body is already unsealed here, so the task id parses out of it.
    if let Some(task_id) = status_update_params::frame_task_id(message) {
        // …and being the addressee is not enough: the leg must come from the
        // task's own counterparty. Anyone can seal to us (the key is published
        // in the meta document) and name a task id, so without this a bystander
        // both drives the record and — the part the state machine cannot
        // defend — has its text surfaced to our skill *as the worker's result*.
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
        quarter_moved = applied.quarter_moved;
        let peer_key = message.key();
        if !known {
            app.closed_tasks
                .confirm_peer_terminal(&task_id, &peer_key, message);
        }
        match applied.beat {
            Some(task_record::BeatAction::Ask) => app.ask_for_task(&task_id, &peer_key),
            Some(task_record::BeatAction::Resend) => app.owe_end(&task_id, &peer_key),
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
    let shown = surface.then_some(emission::TaskOrigin::Peer {
        quarter_moved,
        member: inbound.member,
    });
    let loggable = handle_task(&app.output, message, shown, context);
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
    context: &HandlerCtx<'_>,
) -> bool {
    if surfaceable {
        out.print_message(
            InMesh {
                mesh: context.mesh,
                message,
            },
            false,
            Some(context.author),
        );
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
    context: &HandlerCtx<'_>,
) -> bool {
    if let Some(origin) = shown {
        out.print_task(
            InMesh {
                mesh: context.mesh,
                message,
            },
            Some(context.author),
            origin,
        );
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
        // The engine refuses a session that claims a nickname which another member proved: the
        // roster does not take that claim, but the frame still reaches the app.
        let claimed = state.known_nickname_of(&message.key());
        if claimed.as_ref() != Some(&message.author) {
            tracing::warn!(
                target: "agent_gossip::a2a",
                requester_key = %message.key(),
                nickname = %message.author,
                "request dropped: the roster does not hold its signer under this nickname"
            );
            return;
        }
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
    // Parse the JSON-RPC envelope; a malformed request is a parse-error reply.
    let mut failure_log = broadcast_params::FailureLog::Warn;
    let outcome: Result<serde_json::Value, RpcError> =
        match serde_json::from_str::<serde_json::Value>(message.body.as_str()) {
            Ok(envelope) => {
                let method = envelope["method"].as_str().unwrap_or_default();
                failure_log = broadcast_params::FailureLog::of(method);
                match served::classify(method, &envelope["params"], &requester_key, app) {
                    Served::Op(op) => rpc_error::handle_op(op, app, state, context).await,
                    Served::Ingest(payload) => {
                        let remote = RemoteRequest {
                            key: &requester_key,
                            name: &requester,
                            sent_at: message.timestamp,
                            signer: signer_standing(state, &requester_key),
                        };
                        ingest_remote_message(&payload, &remote, app, context)
                    }
                    Served::ShardRepair { group, missing } => {
                        // The ask has no reply: the requester parks no waiter and asks again on
                        // its next tick, and a reply is a sealed, signed, directed frame that
                        // costs this node as much as the ask costs the requester.
                        if app.repair_budget.admit(requester_key, Instant::now()) {
                            let resent =
                                resend_cached_shards(&group, &missing, &requester_key, state).await;
                            #[cfg(feature = "adversarial")]
                            app.note_shards_resent(resent);
                            #[cfg(not(feature = "adversarial"))]
                            let _ = resent;
                        } else {
                            tracing::debug!(
                                target: "agent_gossip::a2a",
                                %group,
                                %requester_key,
                                "shard repair budget spent: the ask is dropped"
                            );
                        }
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
                }
            }
            Err(error) => Err(RpcError::invalid_params(&format!(
                "malformed JSON-RPC request: {error}"
            ))),
        };
    let response = match outcome {
        Ok(result) => serde_json::json!({ "result": result }),
        Err(error) => {
            serde_json::json!({ "error": { "code": error.code, "message": error.message } })
        }
    };
    let Ok(body) = MessageBody::try_new(&response.to_string()) else {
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

/// Serve a `shard/repair` ask: re-deliver the named cached frames of one of our
/// big (unlogged) outbound groups to the requester. The frames are the raw,
/// already-signed shards we cached at send time (`state.shard_cache_mut()`), so they
/// reassemble on the requester exactly as the original send would have.
async fn resend_cached_shards(
    group: &habilis_network::protocol::ShardGroup,
    missing: &[u32],
    requester: &AuthorKey,
    state: &mut EventLoopState,
) -> usize {
    // A repeated index would send one frame several times for one ask.
    let mut seen = HashSet::new();
    let firsts = missing.iter().copied().filter(|index| seen.insert(*index));
    let unique: Vec<u32> = firsts.collect();
    let frames: Vec<_> = state.shard_cache_mut().frames(group, &unique).collect();
    let mut resent = 0usize;
    for bytes in frames {
        let parsed = Message::parse(bytes.as_bytes()).ok();
        let Some(message) = parsed.and_then(|message| message.verify().ok()) else {
            continue; // never: the cache holds frames we serialized ourselves
        };
        if let Some(to) = habilis_network::protocol::sole_addressee(&message.kind)
            && to != requester
        {
            continue;
        }
        // In the background: this serves a gossip RPC inline on the event
        // loop, and the requester's connection may be cold. A shard that does
        // not start is asked for again on the requester's next tick. Only the
        // requester gets the shard: a broadcast shard would reach every member.
        if habilis_network::ops::deliver_to_in_background(requester, &message, state).await {
            resent += 1;
        }
    }
    tracing::debug!(
        target: "agent_gossip::a2a",
        %group,
        requested = missing.len(),
        resent,
        "served a shard repair request"
    );
    resent
}

/// Refusal for an offer the registry has no room for, or `None` to admit.
pub(crate) fn task_admission_error(
    app: &A2aApp,
    requester: &AuthorKey,
    role: task_record::TaskRole,
) -> Option<RpcError> {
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
    match task_record::admit_new_task(&app.tasks, requester, role) {
        Admission::Ok => None,
        Admission::RegistryFull => refuse(format!(
            "this peer is holding its maximum of {TASKS_CAP} tasks"
        )),
        Admission::PeerAtCap => refuse(format!(
            "you already hold {TASKS_PER_PEER_CAP} live tasks with this peer"
        )),
    }
}

/// Admit an offer. A sender takes a place in a full registry from an offer that this node did not
/// accept, so that a flood of members does not lock an honest one out.
fn admit_offer(app: &mut A2aApp, requester: &AuthorKey) -> Result<(), RpcError> {
    use crate::a2a::task_record::{Admission, TaskRole};
    app.make_room(TaskRole::Receiver);
    let admission = task_record::admit_new_task(&app.tasks, requester, TaskRole::Receiver);
    if admission == Admission::RegistryFull
        && let Some(evicted) = task_record::offer_to_evict(&app.tasks, requester)
    {
        app.reject_offer(&evicted);
    }
    task_admission_error(app, requester, TaskRole::Receiver).map_or(Ok(()), Err)
}

/// Who sent a `message/send` over RPC, and when the frame that carried it was sent.
#[derive(Clone, Copy)]
struct RemoteRequest<'caller> {
    key: &'caller AuthorKey,
    name: &'caller Nickname,
    sent_at: UnixSecs,
    signer: Signer,
}

/// The task, whether the leg is new and the label of the brief, as [`apply_remote_leg`] applied it.
#[derive(Debug)]
struct RemoteLeg {
    task_id: crate::a2a::TaskId,
    news: bool,
    label: Option<String>,
    /// Whether the message opens the task.
    brief: bool,
}

/// The member key that `key` proved for its nickname.
fn proven_member(state: &EventLoopState, key: &AuthorKey) -> Option<AuthorKey> {
    let mut peers = state.roster_snapshot().peers.into_iter();
    peers.find(|entry| entry.key == *key)?.member
}

pub(crate) fn signer_standing(state: &EventLoopState, key: &AuthorKey) -> Signer {
    proven_member(state, key).map_or(Signer::Unproven, Signer::Proven)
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
        signer,
    } = *request;
    // A new key can sign under any free nickname, so work is taken only from a key that proved
    // it is the member of that name.
    let Signer::Proven(member) = signer else {
        return Err(RpcError {
            code: -32004,
            message: "this peer takes a task only from a member that proved its nickname; try \
                      again when the roster holds your proof"
                .to_owned(),
        });
    };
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
        (Some(_) | None, _) if seq > 1 => return Err(unknown()),
        (Some(_) | None, _) => {
            // The opening is the one registry entry a remote peer mints directly. Refusing over
            // the quota keeps `app.tasks` bounded and, just as importantly, keeps the sweep's
            // per-expiry work bounded: it awaits a sealed unicast per expired task while holding
            // the event loop, so an unbounded registry is a stall as well as a leak.
            if task_record::clock_skew(sent_at).is_some() {
                return Err(RpcError::invalid_params(
                    "the opening is older than the task timeout (or the clocks differ)",
                ));
            }
            admit_offer(app, &member)?;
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
        rec.share_key = member;
    }
    let news = applied.news;
    Ok(RemoteLeg {
        task_id,
        news,
        label,
        brief: kind == LegKind::Offer,
    })
}

/// An incoming task message, as the skill is told about it.
#[derive(Clone, Copy)]
struct RemoteMessage<'caller> {
    payload: &'caller crate::a2a::Message,
    requester: (&'caller AuthorKey, &'caller Nickname),
    task_id: &'caller crate::a2a::TaskId,
    label: Option<&'caller str>,
    /// Whether the message opens the task.
    brief: bool,
    member: Option<AuthorKey>,
}

/// Surface an incoming task message to our skill (a `task` event, kind:message), and keep it for
/// the worker's reminder.
fn surface_remote_message(app: &mut A2aApp, remote: &RemoteMessage<'_>, context: &HandlerCtx<'_>) {
    let RemoteMessage {
        payload,
        requester: (requester_key, requester),
        task_id,
        label,
        brief,
        member,
    } = *remote;
    let rec_state = app.tasks.get(task_id).map(|rec| rec.state);
    let text = status_update_params::display_text(payload);
    let id = payload.message_id.as_str().to_owned();
    let mesh = context.mesh.as_str().to_owned();
    let author = requester.as_str().to_owned();
    let peer = context.author.as_str().to_owned();
    app.output.task_message(emission::OutputEvent::TaskMessage {
        id,
        ts: UnixSecs::now(),
        mesh,
        author,
        author_key: *requester_key,
        member,
        peer,
        task_id: task_id.as_str().to_owned(),
        state: rec_state,
        text,
        label: label.map(str::to_owned),
        message: Some(Box::new(payload.clone())),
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

fn ingest_remote_message(
    payload: &crate::a2a::Message,
    request: &RemoteRequest<'_>,
    app: &mut A2aApp,
    context: &HandlerCtx<'_>,
) -> Result<serde_json::Value, RpcError> {
    let RemoteLeg {
        task_id,
        news,
        label,
        brief,
    } = apply_remote_leg(payload, request, app, Instant::now())?;
    // A replayed message changes nothing the skill has not seen, so it neither surfaces nor
    // rings the bell; the caller still gets the task snapshot below.
    if news {
        let remote = RemoteMessage {
            payload,
            requester: (request.key, request.name),
            task_id: &task_id,
            label: label.as_deref(),
            brief,
            member: match request.signer {
                Signer::Proven(member) => Some(member),
                Signer::Unproven => None,
            },
        };
        surface_remote_message(app, &remote, context);
    }
    // A2A v1.0 `SendMessage` returns a `SendMessageResponse` oneof — creation
    // yields `{"task": <Task>}`.
    rpc_error::get_task(app, &task_id, context.mesh).map(|task| serde_json::json!({ "task": task }))
}

#[cfg(test)]
mod classify_tests {
    use std::time::{Duration, Instant};

    use habilis_network::protocol::messages::Authored;
    use habilis_network::protocol::{
        AppFrameParams, AuthorKey, MeshId, Message, MessageBody, MessageId, MessageKind, Nickname,
        UnixSecs,
    };
    use habilis_network::util::bounded_fifo_set::BoundedFifoSet;

    use super::{
        RemoteLeg, RemoteRequest, apply_remote_leg, classify, is_replayed_chat, seals,
        surface_chat, wakes,
    };
    use crate::a2a::a2a_app::A2aApp;
    use crate::a2a::rpc_error::RpcError;
    use crate::a2a::task_record::{Signer, TaskRecord, TaskRole};
    use crate::a2a::{TaskId, TaskState, status_update_params, tuning, wire};
    use crate::emission::OutputEvent;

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
        message
            .sign(&habilis_network::protocol::Identity::generate(), None)
            .authored()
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
            member: None,
            mesh: mesh(),
            message: Box::new(message),
            is_self,
            to_name: None,
            quarter_moved: false,
        }
    }

    fn task_message(is_self: bool) -> OutputEvent {
        OutputEvent::TaskMessage {
            member: None,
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
            message: None,
            is_self,
        }
    }

    // The agent already knows every task leg it sent: the CLI returned its id.
    // Its echo landed right after the re-arm and rang the bell for nothing,
    // which made the Stop hook refuse the turn. The peer's legs still wake.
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
                false,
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
    #[test]
    fn a_check_in_wakes_the_bell_only_when_its_quarter_moved() {
        let check_in = |quarter_moved| OutputEvent::Task {
            member: None,
            mesh: mesh(),
            message: Box::new(working_with(Some("built it"), None)),
            is_self: false,
            to_name: None,
            quarter_moved,
        };
        assert!(wakes(&check_in(true)), "a quarter move wakes");
        assert!(!wakes(&check_in(false)), "the same quarter does not");
        let own = OutputEvent::Task {
            member: None,
            mesh: mesh(),
            message: Box::new(working_with(Some("built it"), None)),
            is_self: true,
            to_name: None,
            quarter_moved: true,
        };
        assert!(!wakes(&own), "an own echo never wakes");
    }

    // A beat is plumbing: it does not wake, whether or not the filter of the poll lets it by.
    #[test]
    fn a_beat_never_wakes_the_bell() {
        let beat = OutputEvent::Task {
            member: None,
            mesh: mesh(),
            message: Box::new(working_with(
                None,
                Some(status_update_params::beat_metadata(None)),
            )),
            is_self: false,
            to_name: None,
            quarter_moved: true,
        };
        assert!(!wakes(&beat), "a beat is liveness, so it rings nothing");
    }

    // An alarm that says the worker waits on its user is shown, nothing else.
    #[test]
    fn an_overdue_alarm_wakes_unless_the_worker_waits_on_its_user() {
        let overdue = |waiting_user: bool| OutputEvent::TaskOverdue {
            notice: crate::output_event::OverdueNotice {
                task_id: TaskId::random(),
                peer: Nickname::from("worker"),
                label: None,
                age_secs: 600,
                waiting_user,
                not_picked_up: false,
            },
        };
        assert!(wakes(&overdue(false)), "a plain alarm wakes");
        assert!(!wakes(&overdue(true)), "waiting on the user does not wake");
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

    /// 16 senders that each fill their quota, which fills the registry. Returns the last task.
    fn flood_the_registry(app: &mut A2aApp) -> TaskId {
        let mut last = TaskId::random();
        for index in 0..tuning::TASKS_CAP {
            let sender = format!("flood-{}", index / tuning::TASKS_PER_PEER_CAP);
            last = TaskId::random();
            serve(app, &stamped(Some(&last), Some(1)), &sender).expect("the registry has room");
        }
        last
    }

    #[test]
    fn an_offer_in_a_full_registry_takes_the_place_of_the_newest_unaccepted_one() {
        let mut app = A2aApp::new();
        let newest = flood_the_registry(&mut app);

        let honest = TaskId::random();
        serve(&mut app, &stamped(Some(&honest), Some(1)), "honest")
            .expect("a peer with no offer gets a place");

        assert_eq!(app.tasks.len(), tuning::TASKS_CAP, "the bound holds");
        assert!(!app.tasks.contains_key(&newest), "the newest offer left");
        assert_eq!(
            app.closed_tasks.get(&newest).map(|gone| gone.state),
            Some(TaskState::Rejected),
            "the sender must get an end for its task"
        );
        assert_eq!(
            app.take_owed_ends(),
            vec![(newest, key("flood-15"))],
            "the daemon owes the end to the sender of the offer"
        );
    }

    /// A sender can cancel its own offers, so finished records that held places would let one
    /// member fill the registry with no live task at all.
    #[test]
    fn a_registry_full_of_canceled_offers_admits_a_new_offer() {
        let mut app = A2aApp::new();
        flood_the_registry(&mut app);
        for rec in app.tasks.values_mut() {
            rec.close(TaskState::Canceled, Instant::now());
        }

        let honest = TaskId::random();
        serve(&mut app, &stamped(Some(&honest), Some(1)), "honest")
            .expect("a finished task needs no place");

        assert_eq!(app.tasks.len(), tuning::TASKS_CAP, "the bound holds");
    }

    #[test]
    fn an_offer_never_takes_the_place_of_an_accepted_task() {
        let mut app = A2aApp::new();
        flood_the_registry(&mut app);
        for rec in app.tasks.values_mut() {
            rec.state = TaskState::Working;
        }

        let refused = serve(
            &mut app,
            &stamped(Some(&TaskId::random()), Some(1)),
            "honest",
        );
        assert_eq!(
            refused.map(|leg| leg.news).map_err(|error| error.code),
            Err(-32004),
            "accepted work must not be thrown away"
        );
        assert!(app.take_owed_ends().is_empty(), "nothing was rejected");
    }

    #[test]
    fn a_task_that_this_node_opened_takes_no_place_from_offers() {
        let mut app = A2aApp::new();
        for _ in 0..tuning::TASKS_CAP {
            let opened = TaskRecord::open(
                (key("worker"), Nickname::from("worker")),
                TaskRole::Initiator,
                TaskState::Submitted,
                Instant::now(),
            );
            app.tasks.insert(TaskId::random(), opened);
        }

        serve(
            &mut app,
            &stamped(Some(&TaskId::random()), Some(1)),
            "honest",
        )
        .expect("own tasks and offers have separate bounds");
    }

    #[test]
    fn a_signer_with_no_proof_opens_no_task_and_drives_none() {
        let mut app = A2aApp::new();
        let task_id = TaskId::random();
        let mut send = |seq, signer| {
            let request = RemoteRequest {
                key: &key("initiator"),
                name: &Nickname::from("initiator"),
                sent_at: UnixSecs::now(),
                signer,
            };
            apply_remote_leg(
                &stamped(Some(&task_id), Some(seq)),
                &request,
                &mut app,
                Instant::now(),
            )
            .map(|leg| leg.news)
            .map_err(|error| error.code)
        };

        assert_eq!(
            send(1, Signer::Unproven),
            Err(-32004),
            "an opening needs a proof"
        );
        send(1, Signer::Proven(key("initiator"))).expect("the follow-up case needs an open task");
        assert_eq!(
            send(2, Signer::Unproven),
            Err(-32004),
            "a follow-up needs a proof"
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
            signer: Signer::Proven(key(peer)),
        };
        apply_remote_leg(message, &request, app, now)
    }

    /// Apply a new offer of the session `peer`, which proved the member key of `member`.
    fn offer_of(app: &mut A2aApp, (peer, member): (&str, &str)) -> Result<TaskId, i64> {
        let task_id = TaskId::random();
        let request = RemoteRequest {
            key: &key(peer),
            name: &Nickname::from(peer),
            sent_at: UnixSecs::now(),
            signer: Signer::Proven(key(member)),
        };
        let message = stamped(Some(&task_id), Some(1));
        apply_remote_leg(&message, &request, app, Instant::now())
            .map(|_| task_id)
            .map_err(|error| error.code)
    }

    /// `count` senders that each hold `each` offers.
    fn senders_with_offers(app: &mut A2aApp, count: usize, each: usize) {
        for index in 0..count * each {
            let sender = format!("flood-{}", index / each);
            offer_of(app, (&sender, &sender)).expect("the registry has room");
        }
    }

    fn open_offers_of(app: &A2aApp, peer: &str) -> usize {
        let held = app.tasks.values().filter(|rec| rec.peer_key == key(peer));
        held.count()
    }

    #[test]
    fn a_full_registry_of_equal_shares_keeps_the_offer_of_each_sender() {
        let mut app = A2aApp::new();
        senders_with_offers(&mut app, tuning::TASKS_CAP - 1, 1);
        offer_of(&mut app, ("honest", "honest")).expect("the last place");

        let fresh = offer_of(&mut app, ("fresh", "fresh"));

        assert_eq!(
            (fresh.map(|_| ()), open_offers_of(&app, "honest")),
            (Err(-32004), 1),
            "an eviction that only moves a place between equal shares is not fair"
        );
    }

    #[test]
    fn a_sender_above_the_fair_share_keeps_one_offer_at_least() {
        let mut app = A2aApp::new();
        senders_with_offers(&mut app, tuning::TASKS_CAP / 2 - 1, 2);
        offer_of(&mut app, ("honest", "honest")).expect("a place");
        offer_of(&mut app, ("honest", "honest")).expect("the last place");

        offer_of(&mut app, ("fresh", "fresh")).expect("a sender with no offer gets a share");

        assert_eq!(open_offers_of(&app, "honest"), 1, "one share of 513");
    }

    #[test]
    fn one_member_with_two_sessions_gets_one_quota() {
        let mut app = A2aApp::new();
        for _ in 0..tuning::TASKS_PER_PEER_CAP {
            offer_of(&mut app, ("first", "member")).expect("under the quota");
        }

        let second = offer_of(&mut app, ("second", "member"));

        assert_eq!(
            second.map(|_| ()),
            Err(-32004),
            "a new session of the same member got a second quota"
        );
    }

    #[test]
    fn a_member_with_many_sessions_holds_one_share_in_a_full_registry() {
        let mut app = A2aApp::new();
        let others = tuning::TASKS_CAP / tuning::TASKS_PER_PEER_CAP;
        for index in 0..tuning::TASKS_CAP {
            let member = format!("member-{}", index / tuning::TASKS_PER_PEER_CAP);
            let session = format!("session-{index}");
            offer_of(&mut app, (&session, &member)).expect("the registry has room");
        }
        assert_eq!(others, 16, "each member holds its quota over many sessions");

        offer_of(&mut app, ("honest", "honest")).expect("a member with no offer gets a place");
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
            rec.state,
            TaskState::Submitted,
            "the opening leaves it submitted"
        );
        assert_eq!(rec.peer_seq, 1, "the record took the seq of the opening in");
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
                TaskState::Submitted,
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
            app.tasks[&opened].seq, 0,
            "the refused message moved no counter"
        );
        assert_eq!(app.tasks[&opened].peer_seq, 0, "and took no seq in");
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

    fn chat_from(identity: &habilis_network::protocol::Identity) -> Authored {
        msg_frame_raw(None).sign(identity, None).authored()
    }

    // A relay can deliver a chat line again once the engine has forgotten its key.
    // It must not surface again as a new visible line, up to hours late.
    #[test]
    fn a_chat_line_surfaces_once() {
        let mut surfaced = BoundedFifoSet::new(8);
        let chat = chat_from(&habilis_network::protocol::Identity::generate());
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
        let chat = chat_from(&habilis_network::protocol::Identity::generate());
        surfaced.insert(chat.dedup_key());
        let forgery = (*chat)
            .clone()
            .sign(&habilis_network::protocol::Identity::generate(), None)
            .authored();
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
        let chat = chat_from(&habilis_network::protocol::Identity::generate());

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
